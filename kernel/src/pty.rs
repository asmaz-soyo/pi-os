//! 疑似端末(pty)。
//!
//! 端末の「向こう側」をプログラムにしたもの。ssh、tmux、expect、端末エミュレータが使う。
//!
//! ```text
//!   マスター(/dev/ptmx を開いたプログラム)          スレーブ(/dev/pts/N。シェルなどの端末)
//!   write ──── キーボードの入力 ────▶ 行規律(Tty)──▶ read
//!   read  ◀─── 画面への出力(\n → \r\n)◀──────────── write
//!                        ▲ エコーもマスターへ
//! ```
//!
//! 行規律(エコー、行の編集、^C などの割り込みの文字)は、シリアルの端末と同じ `tty::Tty` を
//! スレーブ側に置く。ジョブ制御(制御端末、前面のグループ)もスレーブのもの。

use crate::Errno;
use crate::fs::vfs::{DirEntry, File, FileKind, Stat};
use crate::sync::SpinLock;
use crate::tty::{JobControl, ONLCR, OPOST, Termios, Tty};
use crate::wait::WaitQueue;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

/// 番号 → pty(マスターが開いている間だけ生きている)
static PTYS: SpinLock<BTreeMap<u32, Weak<Pty>>> = SpinLock::new(BTreeMap::new());

/// 1 つの pty
pub struct Pty {
    index: u32,
    inner: SpinLock<Inner>,
    jobs: SpinLock<JobControl>,
    /// 読み手(両方向)を起こす
    wq: WaitQueue,
}

struct Inner {
    /// スレーブの行規律
    tty: Tty,
    /// スレーブからマスターへの出力(と、エコー)
    output: VecDeque<u8>,
    /// unlockpt するまで、スレーブは開けない
    locked: bool,
    master_open: bool,
    /// 開いているスレーブの数
    slaves: usize,
    /// 一度でもスレーブが開かれたか(開かれる前のマスターの read は、待つ)
    slave_opened: bool,
    /// struct winsize { rows, cols, xpixel, ypixel }
    winsize: [u16; 4],
}

impl Pty {
    pub fn index(&self) -> u32 {
        self.index
    }

    pub fn set_locked(&self, locked: bool) {
        self.inner.lock().locked = locked;
    }

    pub fn winsize(&self) -> [u16; 4] {
        self.inner.lock().winsize
    }

    /// 窓の大きさを変える(TIOCSWINSZ)。前面のグループに SIGWINCH を送る
    pub fn set_winsize(&self, ws: [u16; 4]) {
        let changed = {
            let mut inner = self.inner.lock();
            core::mem::replace(&mut inner.winsize, ws) != ws
        };
        if changed {
            self.signal_foreground(crate::signal::SIGWINCH);
        }
    }

    fn signal_foreground(&self, sig: u32) {
        let jobs = *self.jobs.lock();
        let Some(fg) = jobs.session().and_then(|s| jobs.foreground(s).ok()) else {
            return;
        };
        for member in crate::process::PROCESSES.members_of(fg) {
            let _ = crate::process::PROCESSES.send_group(member, sig);
        }
    }

    fn wake(&self) {
        self.wq.wake_all();
        crate::wait::POLL_WQ.wake_all();
    }
}

/// 出力の処理(OPOST、ONLCR:\n を \r\n にする)をして、マスターへの出力に足す
fn post_process(t: &Termios, bytes: &[u8], out: &mut VecDeque<u8>) {
    let onlcr = t.oflag & OPOST != 0 && t.oflag & ONLCR != 0;
    for &b in bytes {
        if onlcr && b == b'\n' {
            out.push_back(b'\r');
        }
        out.push_back(b);
    }
}

/// 新しい pty を作り、マスターを返す(/dev/ptmx を開いたとき)。番号は空いている一番小さいもの
pub fn open_master() -> Result<Arc<dyn File>, Errno> {
    let mut ptys = PTYS.lock();
    let index = (0..)
        .find(|i| ptys.get(i).is_none_or(|w| w.strong_count() == 0))
        .expect("an unused number");
    let pty = Arc::new(Pty {
        index,
        inner: SpinLock::new(Inner {
            tty: Tty::new(),
            output: VecDeque::new(),
            locked: true,
            master_open: true,
            slaves: 0,
            slave_opened: false,
            winsize: [24, 80, 0, 0],
        }),
        jobs: SpinLock::new(JobControl::default()),
        wq: WaitQueue::new(),
    });
    ptys.insert(index, Arc::downgrade(&pty));
    Ok(Arc::new(Master(pty)))
}

/// 番号 `index` の pty
pub fn find(index: u32) -> Option<Arc<Pty>> {
    PTYS.lock().get(&index).and_then(Weak::upgrade)
}

/// 開いている pty の番号
pub fn indices() -> Vec<u32> {
    PTYS.lock()
        .iter()
        .filter(|(_, w)| w.strong_count() > 0)
        .map(|(i, _)| *i)
        .collect()
}

/// ファイルが pty のマスターかスレーブなら、その pty
pub fn pty_of(file: &dyn File) -> Option<&Arc<Pty>> {
    let any = file.as_any()?;
    any.downcast_ref::<Master>()
        .map(|m| &m.0)
        .or_else(|| any.downcast_ref::<Slave>().map(|s| &s.0))
}

/// マスターか(TIOCGPTN、TIOCSPTLCK はマスターだけ)
pub fn is_master(file: &dyn File) -> bool {
    file.as_any().is_some_and(|a| a.is::<Master>())
}

/// セッション `sid` の制御端末になっている pty のスレーブを開く(/dev/tty)
pub fn controlling(sid: crate::process::Pid) -> Option<Result<Arc<dyn File>, Errno>> {
    let pty = indices()
        .into_iter()
        .filter_map(find)
        .find(|p| p.jobs.lock().session() == Some(sid))?;
    Some(PtsNode(pty).open().expect("PtsNode always opens"))
}

fn char_device(mode: u32, ino: u64) -> Stat {
    Stat {
        kind: FileKind::CharDevice,
        mode,
        ino,
        ..Default::default()
    }
}

/// `/dev/ptmx`:開くと新しい pty のマスターになる
pub struct PtmxNode;

impl File for PtmxNode {
    fn stat(&self) -> Stat {
        char_device(0o666, 0x6_0000)
    }

    fn open(&self) -> Option<Result<Arc<dyn File>, Errno>> {
        Some(open_master())
    }
}

/// `/dev/pts/N`:開くとスレーブになる(ロックされていれば EIO)
pub struct PtsNode(pub Arc<Pty>);

impl File for PtsNode {
    fn stat(&self) -> Stat {
        char_device(0o620, 0x6_1000 + self.0.index as u64)
    }

    fn open(&self) -> Option<Result<Arc<dyn File>, Errno>> {
        let mut inner = self.0.inner.lock();
        if inner.locked || !inner.master_open {
            return Some(Err(Errno::EIO));
        }
        inner.slaves += 1;
        inner.slave_opened = true;
        Some(Ok(Arc::new(Slave(self.0.clone()))))
    }
}

/// `/dev/pts`
pub struct PtsDir;

impl File for PtsDir {
    fn stat(&self) -> Stat {
        Stat {
            kind: FileKind::Directory,
            mode: 0o755,
            ino: 0x6_0001,
            ..Default::default()
        }
    }
}

/// `/dev/pts` の中身
pub fn pts_entries() -> Vec<DirEntry> {
    indices()
        .into_iter()
        .map(|i| DirEntry {
            name: alloc::format!("{i}"),
            kind: FileKind::CharDevice,
            ino: 0x6_1000 + i as u64,
        })
        .collect()
}

/// マスター
pub struct Master(Arc<Pty>);

impl File for Master {
    fn stat(&self) -> Stat {
        char_device(0o666, 0x6_0000)
    }

    fn read(&self, offset: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        self.read_with(offset, buf, false)
    }

    /// スレーブの出力を読む。スレーブがみな閉じていれば EIO
    fn read_with(&self, _offset: u64, buf: &mut [u8], nonblock: bool) -> Result<usize, Errno> {
        let pty = &self.0;
        let mut try_read = || {
            let mut inner = pty.inner.lock();
            if !inner.output.is_empty() {
                let n = buf.len().min(inner.output.len());
                for (b, x) in buf.iter_mut().zip(inner.output.drain(..n)) {
                    *b = x;
                }
                return Some(Ok(n));
            }
            if inner.slave_opened && inner.slaves == 0 {
                return Some(Err(Errno::EIO));
            }
            None
        };
        if nonblock {
            return try_read().unwrap_or(Err(Errno::EAGAIN));
        }
        crate::wait::wait_event_intr(&[&pty.wq], try_read)?
    }

    /// キーボードからの入力として、スレーブの行規律に渡す。エコーはマスターへ。割り込みの文字は
    /// スレーブの前面のグループにシグナル
    fn write(&self, _offset: u64, buf: &[u8]) -> Result<usize, Errno> {
        let mut signals = Vec::new();
        {
            let mut inner = self.0.inner.lock();
            let mut echo = Vec::new();
            for &b in buf {
                if let Some(sig) = inner.tty.input(b, &mut |e| echo.extend_from_slice(e)) {
                    signals.push(sig);
                }
            }
            let t = inner.tty.termios();
            post_process(&t, &echo, &mut inner.output);
        }
        self.0.wake();
        for sig in signals {
            self.0.signal_foreground(sig);
        }
        Ok(buf.len())
    }

    fn is_tty(&self) -> bool {
        true
    }

    fn poll_readable(&self) -> bool {
        let inner = self.0.inner.lock();
        !inner.output.is_empty() || (inner.slave_opened && inner.slaves == 0)
    }

    fn poll_writable(&self) -> bool {
        true
    }

    fn termios(&self) -> Option<Termios> {
        Some(self.0.inner.lock().tty.termios())
    }

    fn set_termios(&self, t: Termios) -> Result<(), Errno> {
        self.0.inner.lock().tty.set_termios(t);
        Ok(())
    }

    fn job_control(&self) -> Option<&SpinLock<JobControl>> {
        Some(&self.0.jobs)
    }

    fn as_any(&self) -> Option<&dyn core::any::Any> {
        Some(self)
    }
}

/// マスターを閉じた:スレーブは EOF になり、前面のグループに SIGHUP
impl Drop for Master {
    fn drop(&mut self) {
        self.0.inner.lock().master_open = false;
        self.0.wake();
        self.0.signal_foreground(crate::signal::SIGHUP);
        PTYS.lock().remove(&self.0.index);
    }
}

/// スレーブ
pub struct Slave(Arc<Pty>);

impl File for Slave {
    fn stat(&self) -> Stat {
        char_device(0o620, 0x6_1000 + self.0.index as u64)
    }

    fn read(&self, offset: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        self.read_with(offset, buf, false)
    }

    /// 行規律から読む。マスターが閉じていれば EOF
    fn read_with(&self, _offset: u64, buf: &mut [u8], nonblock: bool) -> Result<usize, Errno> {
        let pty = &self.0;
        let mut try_read = || {
            let mut inner = pty.inner.lock();
            match inner.tty.read(buf) {
                Some(n) => Some(Ok(n)),
                None if !inner.master_open => Some(Ok(0)),
                None => None,
            }
        };
        if nonblock {
            return try_read().unwrap_or(Err(Errno::EAGAIN));
        }
        crate::wait::wait_event_intr(&[&pty.wq], try_read)?
    }

    /// 画面への出力:出力の処理をしてマスターへ。マスターが閉じていれば EIO
    fn write(&self, _offset: u64, buf: &[u8]) -> Result<usize, Errno> {
        {
            let mut inner = self.0.inner.lock();
            if !inner.master_open {
                return Err(Errno::EIO);
            }
            let t = inner.tty.termios();
            post_process(&t, buf, &mut inner.output);
        }
        self.0.wake();
        Ok(buf.len())
    }

    fn is_tty(&self) -> bool {
        true
    }

    fn poll_readable(&self) -> bool {
        let inner = self.0.inner.lock();
        inner.tty.readable() || !inner.master_open
    }

    fn poll_writable(&self) -> bool {
        true
    }

    fn termios(&self) -> Option<Termios> {
        Some(self.0.inner.lock().tty.termios())
    }

    fn set_termios(&self, t: Termios) -> Result<(), Errno> {
        self.0.inner.lock().tty.set_termios(t);
        Ok(())
    }

    fn job_control(&self) -> Option<&SpinLock<JobControl>> {
        Some(&self.0.jobs)
    }

    fn as_any(&self) -> Option<&dyn core::any::Any> {
        Some(self)
    }
}

impl Drop for Slave {
    fn drop(&mut self) {
        self.0.inner.lock().slaves -= 1;
        self.0.wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::vfs::File;
    use std::vec::Vec;

    fn read_all(f: &dyn File) -> Vec<u8> {
        let mut out = Vec::new();
        let mut buf = [0u8; 64];
        while f.poll_readable() {
            let n = f.read_with(0, &mut buf, true).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        out
    }

    /// マスターと、ロックを外して開いたスレーブ
    fn pair() -> (Arc<dyn File>, Arc<dyn File>) {
        let master = open_master().unwrap();
        let pty = pty_of(&*master).unwrap().clone();
        pty.set_locked(false);
        let slave = PtsNode(pty).open().unwrap().unwrap();
        (master, slave)
    }

    #[test]
    fn typing_into_the_master_is_input_for_the_slave_with_echo() {
        // マスターに書く = キーボード。スレーブの行規律が 1 行にまとめ、エコーはマスターに返る
        let (master, slave) = pair();
        assert_eq!(master.write(0, b"hi\r").unwrap(), 3);
        let mut buf = [0u8; 16];
        assert_eq!(slave.read_with(0, &mut buf, true).unwrap(), 3);
        assert_eq!(&buf[..3], b"hi\n");
        assert_eq!(read_all(&*master), b"hi\r\n", "エコー(改行は \\r\\n)");
        assert!(slave.is_tty() && master.is_tty());
    }

    #[test]
    fn writing_to_the_slave_is_output_on_the_master() {
        // スレーブに書く = 画面。ONLCR で \n を \r\n にする
        let (master, slave) = pair();
        slave.write(0, b"a\nb").unwrap();
        assert_eq!(read_all(&*master), b"a\r\nb");
        // raw な出力(OPOST を外す)はそのまま
        let mut t = slave.termios().unwrap();
        t.oflag &= !crate::tty::OPOST;
        slave.set_termios(t).unwrap();
        slave.write(0, b"c\n").unwrap();
        assert_eq!(read_all(&*master), b"c\n");
    }

    #[test]
    fn the_slave_cannot_be_opened_while_locked() {
        // unlockpt(TIOCSPTLCK で 0)するまで、スレーブは開けない
        let master = open_master().unwrap();
        let pty = pty_of(&*master).unwrap().clone();
        assert_eq!(PtsNode(pty.clone()).open().unwrap().err(), Some(Errno::EIO));
        pty.set_locked(false);
        assert!(PtsNode(pty).open().unwrap().is_ok());
    }

    #[test]
    fn closing_one_side_hangs_up_the_other() {
        // スレーブを全部閉じると、マスターの read は EIO(Linux と同じ)
        let (master, slave) = pair();
        drop(slave);
        let mut buf = [0u8; 4];
        assert_eq!(master.read_with(0, &mut buf, true), Err(Errno::EIO));
        // マスターを閉じると、スレーブは EOF、書くと EIO
        let (master, slave) = pair();
        drop(master);
        assert_eq!(slave.read_with(0, &mut buf, true), Ok(0));
        assert_eq!(slave.write(0, b"x"), Err(Errno::EIO));
    }

    #[test]
    fn each_master_gets_the_lowest_free_number() {
        let a = open_master().unwrap();
        let b = open_master().unwrap();
        let (na, nb) = (pty_of(&*a).unwrap().index(), pty_of(&*b).unwrap().index());
        assert_ne!(na, nb);
        assert!(find(na).is_some() && find(nb).is_some());
        // マスターを閉じると、その pty は消えて番号が空く。ほかのテストと同時に動くので、空いた番号を
        // すぐ別の pty が使うことがある:「番号に何もない」ではなく「閉じた pty が残っていない」を見る
        let old = Arc::downgrade(&find(na).unwrap());
        drop(a);
        assert!(old.upgrade().is_none());
        assert!(find(na).is_none_or(|p| !core::ptr::eq(Arc::as_ptr(&p), old.as_ptr())));
        assert!(indices().contains(&nb));
    }

    #[test]
    fn the_window_size_is_shared_by_both_sides() {
        let (master, slave) = pair();
        let pty = pty_of(&*master).unwrap();
        pty.set_winsize([50, 132, 0, 0]);
        assert_eq!(pty_of(&*slave).unwrap().winsize(), [50, 132, 0, 0]);
    }
}
