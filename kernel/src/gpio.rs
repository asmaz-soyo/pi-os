//! GPIO の割り込みを、ファイル(`/dev/gpio/N`)として見せる。
//!
//! 割り込みハンドラが線ごとに出来事を数え、`read` は「前回から何回あったか」(8 バイト)を返す。
//! まだなければ待つ。epoll とも組み合わせられる(計画書の「割り込み駆動」トリガー)。
//! `rising` / `falling` / `both` を書くと、どのエッジで割り込むかを変える。

use crate::Errno;
use crate::fs::vfs::{File, FileKind, Stat};
use core::sync::atomic::{AtomicU64, Ordering};
use hal::gpio::Edge;

pub const LINES: usize = 32;

/// 線ごとの、まだ読まれていない出来事の数
pub struct GpioEvents {
    pending: [AtomicU64; LINES],
    /// 読むのを待っているタスク(割り込みのハンドラが起こす)
    wq: crate::wait::WaitQueue,
    /// 線のエッジを決める関数(BSP が渡す)。決められなければ false を返す
    edge_setter: crate::sync::SpinLock<Option<EdgeSetter>>,
}

/// 線のエッジを決める関数
pub type EdgeSetter = fn(usize, Edge) -> bool;

impl GpioEvents {
    pub const fn new() -> Self {
        Self {
            pending: [const { AtomicU64::new(0) }; LINES],
            wq: crate::wait::WaitQueue::new(),
            edge_setter: crate::sync::SpinLock::new(None),
        }
    }

    /// 線のエッジを決める関数を登録する(起動時に BSP の配線から)
    pub fn use_edge_setter(&self, f: EdgeSetter) {
        *self.edge_setter.lock() = Some(f);
    }

    /// 割り込みハンドラから呼ぶ:`mask` のビットの線に出来事が 1 回あった
    pub fn record(&self, mask: u32) {
        for (line, count) in self.pending.iter().enumerate() {
            if mask & (1 << line) != 0 {
                count.fetch_add(1, Ordering::Relaxed);
            }
        }
        self.wq.wake_all();
    }
}

impl Default for GpioEvents {
    fn default() -> Self {
        Self::new()
    }
}

/// カーネル全体の GPIO の出来事
pub static GPIO: GpioEvents = GpioEvents::new();

/// `/dev/gpio/N`
pub struct GpioFile {
    events: &'static GpioEvents,
    line: usize,
}

impl GpioFile {
    pub fn new(events: &'static GpioEvents, line: usize) -> Self {
        Self { events, line }
    }
}

impl File for GpioFile {
    fn stat(&self) -> Stat {
        Stat {
            kind: FileKind::CharDevice,
            mode: 0o660,
            size: 0,
            ino: 0x6_0000 + self.line as u64,
            uid: 0,
            gid: 0,
            ..Default::default()
        }
    }

    fn read(&self, _offset: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        if buf.len() < 8 {
            return Err(Errno::EINVAL);
        }
        // 出来事があるまで眠って待つ(割り込みのハンドラが起こす)
        let pending = &self.events.pending[self.line];
        let n = crate::wait::wait_event_intr(&[&self.events.wq], || {
            let n = pending.swap(0, Ordering::Relaxed);
            (n > 0).then_some(n)
        });
        buf[..8].copy_from_slice(&n?.to_le_bytes());
        Ok(8)
    }

    /// エッジの名前(`rising` / `falling` / `both`)を書くと、その線の割り込みのきっかけが変わる
    /// (Linux の `/sys/class/gpio/gpioN/edge` と同じ)。決められない線やボードは EIO
    fn write(&self, _offset: u64, buf: &[u8]) -> Result<usize, Errno> {
        let edge = Edge::parse(buf).ok_or(Errno::EINVAL)?;
        let setter = *self.events.edge_setter.lock();
        match setter {
            Some(set) if set(self.line, edge) => Ok(buf.len()),
            _ => Err(Errno::EIO),
        }
    }

    fn poll_readable(&self) -> bool {
        self.events.pending[self.line].load(Ordering::Relaxed) > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::vfs::File;

    #[test]
    fn events_are_counted_per_line_and_read_resets_them() {
        let lines: &'static GpioEvents =
            std::boxed::Box::leak(std::boxed::Box::new(GpioEvents::new()));
        let f = GpioFile::new(lines, 5);
        assert!(!f.poll_readable());
        lines.record(1 << 5);
        lines.record(1 << 5 | 1 << 2);
        assert!(f.poll_readable());
        let mut buf = [0u8; 8];
        assert_eq!(f.read(0, &mut buf), Ok(8));
        assert_eq!(u64::from_le_bytes(buf), 2);
        assert!(!f.poll_readable(), "read resets the count");
        assert!(GpioFile::new(lines, 2).poll_readable());
    }

    #[test]
    fn writing_an_edge_name_sets_the_edge_of_the_line() {
        use hal::gpio::Edge;
        use std::sync::Mutex;
        static SET: Mutex<std::vec::Vec<(usize, Edge)>> = Mutex::new(std::vec::Vec::new());
        fn setter(line: usize, edge: Edge) -> bool {
            SET.lock().unwrap().push((line, edge));
            line != 9 // 9 番は割り込めない線
        }
        let lines: &'static GpioEvents =
            std::boxed::Box::leak(std::boxed::Box::new(GpioEvents::new()));
        // 決め方を知らないボードでは書けない
        assert_eq!(
            GpioFile::new(lines, 5).write(0, b"falling"),
            Err(crate::Errno::EIO)
        );
        lines.use_edge_setter(setter);
        assert_eq!(GpioFile::new(lines, 5).write(0, b"falling\n"), Ok(8));
        assert_eq!(GpioFile::new(lines, 2).write(0, b"both"), Ok(4));
        assert_eq!(*SET.lock().unwrap(), [(5, Edge::Falling), (2, Edge::Both)]);
        assert_eq!(
            GpioFile::new(lines, 5).write(0, b"sideways"),
            Err(crate::Errno::EINVAL)
        );
        assert_eq!(
            GpioFile::new(lines, 9).write(0, b"rising"),
            Err(crate::Errno::EIO)
        );
    }

    #[test]
    fn reading_needs_an_8_byte_buffer() {
        let lines: &'static GpioEvents =
            std::boxed::Box::leak(std::boxed::Box::new(GpioEvents::new()));
        let f = GpioFile::new(lines, 0);
        let mut small = [0u8; 4];
        assert_eq!(f.read(0, &mut small), Err(crate::Errno::EINVAL));
    }
}
