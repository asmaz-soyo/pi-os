//! デバイスファイル(`/dev/console`、`/dev/null`)。

use crate::Errno;
use crate::fs::vfs::{DirEntry, File, FileKind, FileSystem, Stat};
use crate::sync::SpinLock;
use crate::tty::{JobControl, Termios, Tty};
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use hal::console::Console;

/// 端末の入力を確かめ直す間隔(UART の受信割り込みがない BSP)
const INPUT_CHECK_NS: u64 = 10_000_000;

/// 端末の入力を待つタスクの待ち行列(UART の受信割り込みで起こす)
pub static TTY_WQ: crate::wait::WaitQueue = crate::wait::WaitQueue::new();
/// 行規律に読めるものが入った(入力のスレッドが入れたとき、読み手を起こす)
static TTY_READ_WQ: crate::wait::WaitQueue = crate::wait::WaitQueue::new();

/// UART の受信割り込みを戻す関数(BSP が登録する。登録がなければ 10ms ごとに確かめる)
static INPUT_IRQ: spin::Once<fn()> = spin::Once::new();

/// UART の受信割り込みを使う。`rearm` は止めておいた受信割り込みを戻す関数
pub fn use_input_irq(rearm: fn()) {
    INPUT_IRQ.call_once(|| rearm);
}

/// UART の受信割り込みのハンドラから呼ぶ(ハンドラは受信割り込みを止めてから呼ぶ。読む側が
/// UART を空にしてから戻す。データが残っているあいだ割り込みが立ち続けるので)
pub fn input_arrived() {
    TTY_WQ.wake_all();
}

/// 端末(UART + 行規律)。
pub struct ConsoleFile {
    dev: SpinLock<Box<dyn Console + Send>>,
    tty: SpinLock<Tty>,
    jobs: SpinLock<JobControl>,
}

impl ConsoleFile {
    pub fn new(dev: Box<dyn Console + Send>) -> Self {
        Self {
            dev: SpinLock::new(dev),
            tty: SpinLock::new(Tty::new()),
            jobs: SpinLock::new(JobControl::default()),
        }
    }

    /// UART に届いているバイトを行規律に渡す(エコーは UART に書く)。割り込みの文字
    /// (^C など)は、前面のグループにシグナルを送る
    pub fn poll_input(&self) {
        let mut signals = Vec::new();
        let mut got = false;
        {
            let mut dev = self.dev.lock();
            let mut tty = self.tty.lock();
            let mut echo = Vec::new();
            while let Some(byte) = dev.read_byte() {
                got = true;
                if let Some(sig) = tty.input(byte, &mut |out| echo.extend_from_slice(out)) {
                    signals.push(sig);
                }
            }
            if !echo.is_empty() {
                dev.write_bytes(&echo);
            }
        }
        if got {
            TTY_READ_WQ.wake_all();
            crate::wait::POLL_WQ.wake_all();
        }
        if signals.is_empty() {
            return;
        }
        let jobs = *self.jobs.lock();
        let Some(fg) = jobs.session().and_then(|s| jobs.foreground(s).ok()) else {
            return;
        };
        for sig in signals {
            for member in crate::process::PROCESSES.members_of(fg) {
                let _ = crate::process::PROCESSES.send_group(member, sig);
            }
        }
    }
}

/// 入力を処理するスレッドが見る端末
static INPUT_CONSOLE: spin::Once<Arc<ConsoleFile>> = spin::Once::new();

/// 端末の入力を、読む人がいなくても処理するスレッドを動かす。^C で前面のジョブを止めるには、
/// ジョブが端末を読んでいなくても(sleep など)入力を見る必要がある
pub fn start_input_thread(console: Arc<ConsoleFile>) {
    INPUT_CONSOLE.call_once(|| console);
    crate::sched::spawn(input_thread, 0).expect("start the tty input thread");
}

fn input_thread(_: usize) {
    let console = INPUT_CONSOLE.get().expect("set before the thread starts");
    let queues = [&TTY_WQ];
    loop {
        // 先に登録してから UART を空にし、受信割り込みを戻して眠る(取りこぼさないように)
        let reg = crate::wait::register(&queues);
        console.poll_input();
        let deadline = match INPUT_IRQ.get() {
            Some(rearm) => {
                rearm();
                None
            }
            None => Some(crate::time::now_ns() + INPUT_CHECK_NS),
        };
        reg.sleep(deadline);
    }
}

impl File for ConsoleFile {
    fn stat(&self) -> Stat {
        Stat {
            kind: FileKind::CharDevice,
            mode: 0o620,
            size: 0,
            ino: 0x1_0001,
            uid: 0,
            gid: 0,
            ..Default::default()
        }
    }

    /// 1 行(raw モードなら届いた分)が読めるまで待つ。
    ///
    /// UART の受信割り込みがあれば、それで起こしてもらう。なければ(raspi3 はまだ)10ms ずつ
    /// 眠っては UART を確かめる。
    fn read(&self, _offset: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        if let Some(rearm) = INPUT_IRQ.get() {
            // 受信割り込みで起こしてもらう。登録してから UART を空にし、それでも読めるものが
            // なければ割り込みを戻して眠る(戻したときにデータが残っていれば、すぐ割り込みが来る)
            let n = crate::wait::wait_event_intr(&[&TTY_WQ, &TTY_READ_WQ], || {
                self.poll_input();
                let n = self.tty.lock().read(buf);
                if n.is_none() {
                    rearm();
                }
                n
            });
            return n;
        }
        loop {
            self.poll_input();
            if let Some(n) = self.tty.lock().read(buf) {
                return Ok(n);
            }
            if crate::wait::interrupted() {
                return Err(Errno::EINTR);
            }
            crate::sched::sleep_until(crate::time::now_ns() + INPUT_CHECK_NS);
        }
    }

    /// 受信割り込みがなければ、poll / select も 10ms ごとに UART を確かめ直す
    /// (あれば、割り込みで TTY_WQ が起こされ、POLL_WQ も起こされる)
    fn next_event_at(&self) -> Option<u64> {
        if let Some(rearm) = INPUT_IRQ.get() {
            rearm();
            return None;
        }
        Some(crate::time::now_ns() + INPUT_CHECK_NS)
    }

    fn write(&self, _offset: u64, buf: &[u8]) -> Result<usize, Errno> {
        self.dev.lock().write_bytes(buf);
        Ok(buf.len())
    }

    fn is_tty(&self) -> bool {
        true
    }

    fn poll_readable(&self) -> bool {
        self.poll_input();
        self.tty.lock().readable()
    }

    fn termios(&self) -> Option<Termios> {
        Some(self.tty.lock().termios())
    }

    fn set_termios(&self, t: Termios) -> Result<(), Errno> {
        self.tty.lock().set_termios(t);
        Ok(())
    }

    fn job_control(&self) -> Option<&SpinLock<JobControl>> {
        Some(&self.jobs)
    }
}

/// 書いたものを捨て、読むと常に終わり。
pub struct NullFile;

impl File for NullFile {
    fn stat(&self) -> Stat {
        Stat {
            kind: FileKind::CharDevice,
            mode: 0o666,
            size: 0,
            ino: 0x1_0002,
            uid: 0,
            gid: 0,
            ..Default::default()
        }
    }

    fn read(&self, _offset: u64, _buf: &mut [u8]) -> Result<usize, Errno> {
        Ok(0)
    }

    fn write(&self, _offset: u64, buf: &[u8]) -> Result<usize, Errno> {
        Ok(buf.len())
    }
}

/// 読むと乱数(`/dev/urandom`、`/dev/random`)か 0(`/dev/zero`)がいくらでも出る。書いたものは捨てる
/// (Linux の /dev/urandom への書き込みは乱数の種に混ぜるだけで、読み出しは変わらない)
pub struct StreamFile {
    zero: bool,
    ino: u64,
}

impl File for StreamFile {
    fn stat(&self) -> Stat {
        Stat {
            kind: FileKind::CharDevice,
            mode: 0o666,
            ino: self.ino,
            ..Default::default()
        }
    }

    fn read(&self, _offset: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        if self.zero {
            buf.fill(0);
        } else {
            // getrandom と同じ乱数(ハードウェアの乱数源を種にした ChaCha20)
            crate::random::fill(buf);
        }
        Ok(buf.len())
    }

    fn write(&self, _offset: u64, buf: &[u8]) -> Result<usize, Errno> {
        Ok(buf.len())
    }
}

/// `/dev/hwrng`:ハードウェアの乱数源の生のバイト(Linux と同じ名前)。乱数源が無いボードには無い
struct HwRng;

impl File for HwRng {
    fn stat(&self) -> Stat {
        Stat {
            kind: FileKind::CharDevice,
            mode: 0o600,
            ino: 0x1_0005,
            ..Default::default()
        }
    }

    fn read(&self, _offset: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        crate::random::SOURCE.read_raw(buf)
    }
}

struct DevDir;

impl File for DevDir {
    fn stat(&self) -> Stat {
        Stat {
            kind: FileKind::Directory,
            mode: 0o755,
            size: 0,
            ino: 0x1_0000,
            uid: 0,
            gid: 0,
            ..Default::default()
        }
    }
}

/// `/dev/tty`:開いたプロセスの制御端末。pty のスレーブが制御端末ならそれ、なければシリアルの端末
struct TtyNode(Arc<ConsoleFile>);

impl File for TtyNode {
    fn stat(&self) -> Stat {
        self.0.stat()
    }

    fn open(&self) -> Option<Result<Arc<dyn File>, Errno>> {
        let me = crate::sched::current();
        let sid = crate::process::PROCESSES.job_of(me).map(|(_, s)| s);
        Some(
            sid.and_then(crate::pty::controlling)
                .unwrap_or_else(|| Ok(self.0.clone())),
        )
    }
}

/// `/dev` に置くファイルシステム。
pub struct Devfs {
    console: Arc<ConsoleFile>,
}

impl Devfs {
    pub fn new(console: Arc<ConsoleFile>) -> Self {
        Self { console }
    }
}

impl FileSystem for Devfs {
    /// 種類:devtmpfs(tmpfs と同じ番号)
    fn statfs(&self) -> Result<crate::fs::vfs::StatFs, crate::Errno> {
        Ok(crate::fs::vfs::StatFs::of_kind(0x0102_1994))
    }

    fn lookup(&self, path: &str) -> Result<Arc<dyn File>, Errno> {
        match path {
            "/" => Ok(Arc::new(DevDir)),
            "/console" => Ok(self.console.clone()),
            // 開くと、制御端末(pty のスレーブか、シリアルの端末)になる
            "/tty" => Ok(Arc::new(TtyNode(self.console.clone()))),
            "/ptmx" => Ok(Arc::new(crate::pty::PtmxNode)),
            "/pts" => Ok(Arc::new(crate::pty::PtsDir)),
            other if other.starts_with("/pts/") => {
                let n: u32 = other[5..].parse().map_err(|_| Errno::ENOENT)?;
                let pty = crate::pty::find(n).ok_or(Errno::ENOENT)?;
                Ok(Arc::new(crate::pty::PtsNode(pty)))
            }
            "/null" => Ok(Arc::new(NullFile)),
            "/zero" => Ok(Arc::new(StreamFile {
                zero: true,
                ino: 0x1_0003,
            })),
            "/random" | "/urandom" => Ok(Arc::new(StreamFile {
                zero: false,
                ino: 0x1_0004,
            })),
            "/hwrng" if crate::random::SOURCE.name().is_some() => Ok(Arc::new(HwRng)),
            "/gpio" => Ok(Arc::new(DevDir)),
            other if other.starts_with("/gpio/") => {
                let line: usize = other[6..].parse().map_err(|_| Errno::ENOENT)?;
                if line >= crate::gpio::LINES {
                    return Err(Errno::ENOENT);
                }
                Ok(Arc::new(crate::gpio::GpioFile::new(
                    &crate::gpio::GPIO,
                    line,
                )))
            }
            other => {
                // 登録されたブロックデバイス(/dev/vda など)
                let disk =
                    crate::block::find(other.trim_start_matches('/')).ok_or(Errno::ENOENT)?;
                Ok(Arc::new(crate::block::BlockFile::new(disk)))
            }
        }
    }

    fn readdir(&self, path: &str) -> Result<Vec<DirEntry>, Errno> {
        if path == "/pts" {
            return Ok(crate::pty::pts_entries());
        }
        if path != "/" {
            return Err(Errno::ENOTDIR);
        }
        let mut entries: Vec<DirEntry> = [
            "console", "null", "ptmx", "random", "tty", "urandom", "zero",
        ]
        .iter()
        .map(|name| DirEntry {
            name: alloc::string::String::from(*name),
            kind: FileKind::CharDevice,
            ino: 0x1_0001,
        })
        .collect();
        if crate::random::SOURCE.name().is_some() {
            entries.push(DirEntry {
                name: alloc::string::String::from("hwrng"),
                kind: FileKind::CharDevice,
                ino: 0x1_0005,
            });
        }
        for name in crate::block::names() {
            entries.push(DirEntry {
                name,
                kind: FileKind::Regular,
                ino: 0x5_0000,
            });
        }
        Ok(entries)
    }
}
