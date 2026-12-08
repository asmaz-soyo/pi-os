//! システムコール(Linux AArch64 互換)。
//!
//! ユーザーは `svc #0` で番号を x8、引数を x0〜x5 に入れて呼ぶ。戻り値は x0(エラーは負の errno)。
//! 番号ごとのハンドラは `fs.rs`(ファイル)、`proc.rs`(プロセス)などに分けて置く。
//! 未実装の番号は `ENOSYS` を返し、最初の1回だけログに出す(次に何を作るべきかが分かる)。

mod cred;
mod fs;
mod futex;
mod misc;
/// カーネルの中で使う乱数(/dev/urandom、AT_RANDOM)
pub use misc::fill_random;
mod mm;
mod net;
mod poll;
mod proc;
mod signal;
pub mod stats;
mod time;

use crate::process::Process;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// システムコールの番号(Linux AArch64、`include/uapi/asm-generic/unistd.h`)。
pub mod nr {
    pub const GETCWD: u64 = 17;
    pub const EPOLL_CREATE1: u64 = 20;
    pub const EPOLL_CTL: u64 = 21;
    pub const EPOLL_PWAIT: u64 = 22;
    pub const DUP: u64 = 23;
    pub const FLOCK: u64 = 32;
    pub const DUP3: u64 = 24;
    pub const EVENTFD2: u64 = 19;
    pub const INOTIFY_INIT1: u64 = 26;
    pub const INOTIFY_ADD_WATCH: u64 = 27;
    pub const INOTIFY_RM_WATCH: u64 = 28;
    pub const PIPE2: u64 = 59;
    pub const FCNTL: u64 = 25;
    pub const IOCTL: u64 = 29;
    pub const MKNODAT: u64 = 33;
    pub const MKDIRAT: u64 = 34;
    pub const UNLINKAT: u64 = 35;
    pub const SYMLINKAT: u64 = 36;
    pub const LINKAT: u64 = 37;
    pub const RENAMEAT: u64 = 38;
    pub const UMOUNT2: u64 = 39;
    pub const MOUNT: u64 = 40;
    pub const STATFS: u64 = 43;
    pub const FSTATFS: u64 = 44;
    pub const FTRUNCATE: u64 = 46;
    pub const FACCESSAT: u64 = 48;
    pub const CHDIR: u64 = 49;
    pub const FCHDIR: u64 = 50;
    pub const FCHMOD: u64 = 52;
    pub const FCHMODAT: u64 = 53;
    pub const FCHOWNAT: u64 = 54;
    pub const FCHOWN: u64 = 55;
    pub const OPENAT: u64 = 56;
    pub const CLOSE: u64 = 57;
    pub const GETDENTS64: u64 = 61;
    pub const LSEEK: u64 = 62;
    pub const READ: u64 = 63;
    pub const WRITE: u64 = 64;
    pub const READV: u64 = 65;
    pub const WRITEV: u64 = 66;
    pub const PREAD64: u64 = 67;
    pub const PWRITE64: u64 = 68;
    pub const SENDFILE: u64 = 71;
    pub const PSELECT6: u64 = 72;
    pub const PPOLL: u64 = 73;
    pub const READLINKAT: u64 = 78;
    pub const NEWFSTATAT: u64 = 79;
    pub const SYNC: u64 = 81;
    pub const FSYNC: u64 = 82;
    pub const FDATASYNC: u64 = 83;
    pub const FSTAT: u64 = 80;
    pub const TIMERFD_CREATE: u64 = 85;
    pub const TIMERFD_SETTIME: u64 = 86;
    pub const TIMERFD_GETTIME: u64 = 87;
    pub const UTIMENSAT: u64 = 88;
    pub const CAPGET: u64 = 90;
    pub const EXIT: u64 = 93;
    pub const EXIT_GROUP: u64 = 94;
    pub const SET_TID_ADDRESS: u64 = 96;
    pub const FUTEX: u64 = 98;
    pub const NANOSLEEP: u64 = 101;
    pub const GETITIMER: u64 = 102;
    pub const SETITIMER: u64 = 103;
    pub const TIMER_CREATE: u64 = 107;
    pub const TIMER_GETTIME: u64 = 108;
    pub const TIMER_GETOVERRUN: u64 = 109;
    pub const TIMER_SETTIME: u64 = 110;
    pub const TIMER_DELETE: u64 = 111;
    pub const CLOCK_SETTIME: u64 = 112;
    pub const CLOCK_GETTIME: u64 = 113;
    pub const CLOCK_GETRES: u64 = 114;
    pub const CLOCK_NANOSLEEP: u64 = 115;
    pub const PTRACE: u64 = 117;
    pub const SCHED_SETPARAM: u64 = 118;
    pub const SCHED_GETPARAM: u64 = 121;
    pub const SIGALTSTACK: u64 = 132;
    pub const SCHED_SETSCHEDULER: u64 = 119;
    pub const SCHED_GETSCHEDULER: u64 = 120;
    pub const SCHED_SETAFFINITY: u64 = 122;
    pub const SCHED_GETAFFINITY: u64 = 123;
    pub const SCHED_YIELD: u64 = 124;
    pub const KILL: u64 = 129;
    pub const TKILL: u64 = 130;
    pub const TGKILL: u64 = 131;
    pub const RT_SIGSUSPEND: u64 = 133;
    pub const RT_SIGACTION: u64 = 134;
    pub const RT_SIGPROCMASK: u64 = 135;
    pub const RT_SIGPENDING: u64 = 136;
    pub const RT_SIGTIMEDWAIT: u64 = 137;
    pub const RT_SIGRETURN: u64 = 139;
    pub const REBOOT: u64 = 142;
    pub const SETREGID: u64 = 143;
    pub const SETGID: u64 = 144;
    pub const SETREUID: u64 = 145;
    pub const SETUID: u64 = 146;
    pub const SETRESUID: u64 = 147;
    pub const GETRESUID: u64 = 148;
    pub const SETRESGID: u64 = 149;
    pub const GETRESGID: u64 = 150;
    pub const SETFSUID: u64 = 151;
    pub const SETFSGID: u64 = 152;
    pub const GETGROUPS: u64 = 158;
    pub const SETGROUPS: u64 = 159;
    pub const UNAME: u64 = 160;
    pub const SETPGID: u64 = 154;
    pub const GETPGID: u64 = 155;
    pub const GETSID: u64 = 156;
    pub const SETSID: u64 = 157;
    pub const GETRLIMIT: u64 = 163;
    pub const SETRLIMIT: u64 = 164;
    pub const GETRUSAGE: u64 = 165;
    pub const UMASK: u64 = 166;
    pub const PRCTL: u64 = 167;
    pub const GETCPU: u64 = 168;
    pub const SETTIMEOFDAY: u64 = 170;
    pub const GETPID: u64 = 172;
    pub const SYSINFO: u64 = 179;
    pub const GETUID: u64 = 174;
    pub const GETEUID: u64 = 175;
    pub const GETGID: u64 = 176;
    pub const GETEGID: u64 = 177;
    pub const GETPPID: u64 = 173;
    pub const GETTID: u64 = 178;
    pub const SOCKET: u64 = 198;
    pub const SOCKETPAIR: u64 = 199;
    pub const BIND: u64 = 200;
    pub const LISTEN: u64 = 201;
    pub const ACCEPT: u64 = 202;
    pub const CONNECT: u64 = 203;
    pub const GETSOCKNAME: u64 = 204;
    pub const GETPEERNAME: u64 = 205;
    pub const SENDTO: u64 = 206;
    pub const RECVFROM: u64 = 207;
    pub const SENDMSG: u64 = 211;
    pub const RECVMSG: u64 = 212;
    pub const SETSOCKOPT: u64 = 208;
    pub const GETSOCKOPT: u64 = 209;
    pub const SHUTDOWN: u64 = 210;
    pub const ACCEPT4: u64 = 242;
    pub const BRK: u64 = 214;
    pub const MUNMAP: u64 = 215;
    pub const MREMAP: u64 = 216;
    pub const CLONE: u64 = 220;
    pub const EXECVE: u64 = 221;
    pub const MMAP: u64 = 222;
    pub const MPROTECT: u64 = 226;
    pub const MADVISE: u64 = 233;
    pub const MSYNC: u64 = 227;
    pub const WAIT4: u64 = 260;
    pub const PRLIMIT64: u64 = 261;
    pub const RENAMEAT2: u64 = 276;
    pub const GETRANDOM: u64 = 278;
    pub const MEMFD_CREATE: u64 = 279;
    pub const COPY_FILE_RANGE: u64 = 285;
    pub const STATX: u64 = 291;
    pub const IO_URING_SETUP: u64 = 425;
    pub const PIDFD_OPEN: u64 = 434;
    pub const OPENAT2: u64 = 437;
}

/// ioctl:端末の大きさを問い合わせる
pub const TIOCGWINSZ: u64 = 0x5413;

/// システムコールのあとにすること。
pub enum Action {
    /// x0 にこの値を入れてユーザーに戻る
    Return(u64),
    /// プロセスを終了する(終了ステータス)
    Exit(i32),
    /// 子プロセスを動かし始める(fork)。親には子の番号、子には 0 を返す。
    /// `sp` があれば、子はそのスタックで動き出す(clone の newsp)
    Fork {
        child: alloc::boxed::Box<Process>,
        sp: Option<u64>,
        /// 子の TLS(TPIDR_EL0。clone の CLONE_SETTLS)
        tls: Option<u64>,
        /// 子の番号が決まったら、子のメモリのここに書く(CLONE_PARENT_SETTID / CLONE_CHILD_SETTID)
        set_tid: Option<u64>,
        /// vfork:子を動かし始めたら、子が execve するか終わるまで親を待たせる(CLONE_VFORK)
        vfork: Option<alloc::sync::Arc<crate::process::Vfork>>,
    },
    /// スレッドのグループ全体を終える(exit_group)
    ExitGroup(i32),
    /// シグナルのハンドラから戻る(rt_sigreturn)。スタックのシグナルフレームから、レジスタと
    /// マスクを戻す(レジスタの並びはアーキテクチャのものなので、戻すのは boot)
    SigReturn,
    /// 新しいプログラムの入口から始める(execve)。ユーザー空間は差し替え済み
    Exec { entry: u64, sp: u64 },
}

impl core::fmt::Debug for Action {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Return(v) => write!(f, "Return({v:#x})"),
            Self::Exit(s) => write!(f, "Exit({s})"),
            Self::ExitGroup(s) => write!(f, "ExitGroup({s})"),
            Self::SigReturn => write!(f, "SigReturn"),
            Self::Fork { sp, .. } => write!(f, "Fork {{ sp: {sp:x?} }}"),
            Self::Exec { entry, sp } => write!(f, "Exec {{ entry: {entry:#x}, sp: {sp:#x} }}"),
        }
    }
}

impl PartialEq for Action {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Return(a), Self::Return(b)) => a == b,
            (Self::Exit(a), Self::Exit(b)) => a == b,
            (Self::ExitGroup(a), Self::ExitGroup(b)) => a == b,
            (Self::SigReturn, Self::SigReturn) => true,
            (Self::Exec { entry: a, sp: b }, Self::Exec { entry: c, sp: d }) => a == c && b == d,
            _ => false,
        }
    }
}

/// `struct rusage`(144 バイト):先頭の ru_utime と ru_stime(timeval:秒とマイクロ秒)だけを入れる
pub fn rusage_bytes(user_ns: u64, sys_ns: u64) -> [u8; 144] {
    let mut b = [0u8; 144];
    for (i, ns) in [user_ns, sys_ns].into_iter().enumerate() {
        b[i * 16..i * 16 + 8].copy_from_slice(&(ns / 1_000_000_000).to_le_bytes());
        b[i * 16 + 8..i * 16 + 16].copy_from_slice(&(ns % 1_000_000_000 / 1_000).to_le_bytes());
    }
    b
}

/// 番号ごとの「未実装で呼ばれた回数」
const TRACKED: usize = 512;
static UNIMPLEMENTED: [AtomicU32; TRACKED] = [const { AtomicU32::new(0) }; TRACKED];

/// 呼ばれたのに未実装だったシステムコール:(番号, 回数)
pub fn unimplemented_list() -> alloc::vec::Vec<(u64, u32)> {
    UNIMPLEMENTED
        .iter()
        .enumerate()
        .map(|(nr, c)| (nr as u64, c.load(Ordering::Relaxed)))
        .filter(|&(_, c)| c > 0)
        .collect()
}

pub fn unimplemented_count(nr: u64) -> u32 {
    UNIMPLEMENTED
        .get(nr as usize)
        .map_or(0, |c| c.load(Ordering::Relaxed))
}

fn result(r: Result<u64, crate::Errno>) -> Action {
    Action::Return(match r {
        Ok(v) => v,
        Err(e) => e.as_syscall_return(),
    })
}

/// システムコール表の1行。
pub struct Syscall {
    pub nr: u64,
    pub name: &'static str,
    /// 引数の数(トレースの表示用)
    pub args: usize,
    pub handler: fn(&mut Process, [u64; 6]) -> Action,
}

/// 表を作るマクロ:`番号, "名前", 引数の数 => |プロセス, 引数| 本体;`
macro_rules! table {
    ($($nr:expr, $name:literal, $args:literal => |$p:ident, $a:ident| $body:expr;)*) => {
        /// 実装済みのシステムコールの表(番号の順)。`docs/generated/syscalls.md` はここから作る。
        pub static TABLE: &[Syscall] = &[$(Syscall {
            nr: $nr,
            name: $name,
            args: $args,
            handler: {
                #[allow(unused_variables)]
                fn handler($p: &mut Process, $a: [u64; 6]) -> Action {
                    $body
                }
                handler
            },
        }),*];
    };
}

table! {
    nr::GETCWD, "getcwd", 2 => |p, a| result(fs::getcwd(p, a[0], a[1]));
    nr::EVENTFD2, "eventfd2", 2 => |p, a| result(fs::eventfd2(p, a[0], a[1]));
    nr::EPOLL_CREATE1, "epoll_create1", 1 => |p, a| result(time::epoll_create1(p));
    nr::EPOLL_CTL, "epoll_ctl", 4 => |p, a| result(time::epoll_ctl(p, a[0], a[1], a[2], a[3]));
    nr::EPOLL_PWAIT, "epoll_pwait", 4
        => |p, a| result(time::epoll_pwait(p, a[0], a[1], a[2], a[3] as i32));
    nr::DUP, "dup", 1 => |p, a| result(fs::dup(p, a[0]));
    nr::DUP3, "dup3", 3 => |p, a| result(fs::dup3(p, a[0], a[1], a[2]));
    nr::FCNTL, "fcntl", 3 => |p, a| result(fs::fcntl(p, a[0], a[1], a[2]));
    nr::INOTIFY_INIT1, "inotify_init1", 1 => |p, a| result(fs::inotify_init1(p, a[0]));
    nr::INOTIFY_ADD_WATCH, "inotify_add_watch", 3
        => |p, a| result(fs::inotify_add_watch(p, a[0], a[1], a[2]));
    nr::INOTIFY_RM_WATCH, "inotify_rm_watch", 2 => |p, a| result(fs::inotify_rm_watch(p, a[0], a[1]));
    nr::IOCTL, "ioctl", 3 => |p, a| result(fs::ioctl(p, a[0], a[1], a[2]));
    nr::FLOCK, "flock", 2 => |p, a| result(fs::flock(p, a[0], a[1]));
    nr::MKNODAT, "mknodat", 4 => |p, a| result(fs::mknodat(p, a[0], a[1], a[2]));
    nr::MKDIRAT, "mkdirat", 3 => |p, a| result(fs::mkdirat(p, a[0], a[1], a[2]));
    nr::UNLINKAT, "unlinkat", 3 => |p, a| result(fs::unlinkat(p, a[0], a[1], a[2]));
    nr::SYMLINKAT, "symlinkat", 3 => |p, a| result(fs::symlinkat(p, a[0], a[1], a[2]));
    nr::LINKAT, "linkat", 5 => |p, a| result(fs::linkat(p, a[0], a[1], a[2], a[3], a[4]));
    nr::RENAMEAT, "renameat", 4 => |p, a| result(fs::renameat2(p, a[0], a[1], a[2], a[3], 0));
    nr::UMOUNT2, "umount2", 2 => |p, a| result(fs::umount2(p, a[0], a[1]));
    nr::MOUNT, "mount", 5 => |p, a| result(fs::mount(p, a[0], a[1], a[2], a[3]));
    nr::STATFS, "statfs", 2 => |p, a| result(fs::statfs(p, a[0], a[1]));
    nr::FSTATFS, "fstatfs", 2 => |p, a| result(fs::fstatfs(p, a[0], a[1]));
    nr::FTRUNCATE, "ftruncate", 2 => |p, a| result(fs::ftruncate(p, a[0], a[1]));
    nr::FACCESSAT, "faccessat", 3 => |p, a| result(fs::faccessat(p, a[0], a[1], a[2]));
    nr::CHDIR, "chdir", 1 => |p, a| result(fs::chdir(p, a[0]));
    nr::FCHDIR, "fchdir", 1 => |p, a| result(fs::fchdir(p, a[0]));
    nr::FCHMOD, "fchmod", 2 => |p, a| result(fs::fchmod(p, a[0], a[1]));
    nr::FCHMODAT, "fchmodat", 3 => |p, a| result(fs::fchmodat(p, a[0], a[1], a[2]));
    nr::FCHOWNAT, "fchownat", 5 => |p, a| result(fs::fchownat(p, a[0], a[1], a[2], a[3], a[4]));
    nr::FCHOWN, "fchown", 3 => |p, a| result(fs::fchown(p, a[0], a[1], a[2]));
    nr::OPENAT, "openat", 4 => |p, a| result(fs::openat(p, a[0], a[1], a[2], a[3]));
    nr::CLOSE, "close", 1 => |p, a| result(p.fds.close(a[0]).map(|_| 0));
    nr::PIPE2, "pipe2", 2 => |p, a| result(fs::pipe2(p, a[0], a[1]));
    nr::GETDENTS64, "getdents64", 3 => |p, a| result(fs::getdents64(p, a[0], a[1], a[2]));
    nr::LSEEK, "lseek", 3 => |p, a| result(fs::lseek(p, a[0], a[1] as i64, a[2]));
    nr::READ, "read", 3 => |p, a| result(fs::read(p, a[0], a[1], a[2]));
    nr::WRITE, "write", 3 => |p, a| result(fs::write(p, a[0], a[1], a[2]));
    nr::READV, "readv", 3 => |p, a| result(fs::readv(p, a[0], a[1], a[2]));
    nr::WRITEV, "writev", 3 => |p, a| result(fs::writev(p, a[0], a[1], a[2]));
    nr::PREAD64, "pread64", 4 => |p, a| result(fs::pread64(p, a[0], a[1], a[2], a[3]));
    nr::PWRITE64, "pwrite64", 4 => |p, a| result(fs::pwrite64(p, a[0], a[1], a[2], a[3]));
    nr::SENDFILE, "sendfile", 4 => |p, a| result(fs::sendfile(p, a[0], a[1], a[2], a[3]));
    nr::PSELECT6, "pselect6", 6 => |p, a| result(poll::pselect6(p, a[0], a[1], a[2], a[3], a[4]));
    nr::PPOLL, "ppoll", 5 => |p, a| result(poll::ppoll(p, a[0], a[1], a[2]));
    nr::READLINKAT, "readlinkat", 4 => |p, a| result(fs::readlinkat(p, a[0], a[1], a[2], a[3]));
    nr::NEWFSTATAT, "newfstatat", 4 => |p, a| result(fs::newfstatat(p, a[0], a[1], a[2], a[3]));
    nr::FSTAT, "fstat", 2 => |p, a| result(fs::fstat(p, a[0], a[1]));
    // sync:キャッシュに残っている書き込みを、すべてのディスクに書く
    nr::SYNC, "sync", 0 => |p, a| result(p.vfs.sync().and_then(|_| crate::block::sync_all()).map(|_| 0));
    // fsync / fdatasync:今はファイルごとではなく、すべてのディスクを書く
    nr::FSYNC, "fsync", 1 => |p, a| result(p.fds.get(a[0]).and_then(|_| p.vfs.sync()).and_then(|_| crate::block::sync_all()).map(|_| 0));
    nr::FDATASYNC, "fdatasync", 1
        => |p, a| result(p.fds.get(a[0]).and_then(|_| p.vfs.sync()).and_then(|_| crate::block::sync_all()).map(|_| 0));
    nr::TIMERFD_CREATE, "timerfd_create", 2 => |p, a| result(time::timerfd_create(p));
    nr::TIMERFD_SETTIME, "timerfd_settime", 4
        => |p, a| result(time::timerfd_settime(p, a[0], a[1], a[2], a[3]));
    nr::TIMERFD_GETTIME, "timerfd_gettime", 2 => |p, a| result(time::timerfd_gettime(p, a[0], a[1]));
    nr::UTIMENSAT, "utimensat", 4 => |p, a| result(fs::utimensat(p, a[0], a[1], a[2], a[3]));
    nr::CAPGET, "capget", 2 => |p, a| result(misc::capget(p, a[0], a[1]));
    nr::EXIT, "exit", 1 => |p, a| Action::Exit(proc::exit_status(a[0]));
    nr::EXIT_GROUP, "exit_group", 1 => |p, a| Action::ExitGroup(proc::exit_status(a[0]));
    // フェーズ1はプロセスもスレッドも1つ
    nr::SET_TID_ADDRESS, "set_tid_address", 1 => |p, a| {
        // スレッドが終わるときに 0 を書いて futex で起こす場所(pthread_join が待つ)
        p.clear_child_tid = a[0];
        Action::Return(p.pid as u64)
    };
    nr::FUTEX, "futex", 6 => |p, a| result(futex::futex(p, a[0], a[1], a[2], a[3], a[4], a[5]));
    nr::NANOSLEEP, "nanosleep", 2 => |p, a| result(time::nanosleep(p, a[0]));
    nr::GETITIMER, "getitimer", 2 => |p, a| result(misc::getitimer(p, a[0], a[1]));
    nr::SETITIMER, "setitimer", 3 => |p, a| result(misc::setitimer(p, a[0], a[1], a[2]));
    nr::TIMER_CREATE, "timer_create", 3 => |p, a| result(time::timer_create(p, a[0], a[1], a[2]));
    nr::TIMER_GETTIME, "timer_gettime", 2 => |p, a| result(time::timer_gettime(p, a[0], a[1]));
    nr::TIMER_GETOVERRUN, "timer_getoverrun", 1 => |p, a| result(time::timer_getoverrun(p, a[0]));
    nr::TIMER_SETTIME, "timer_settime", 4
        => |p, a| result(time::timer_settime(p, a[0], a[1], a[2], a[3]));
    nr::TIMER_DELETE, "timer_delete", 1 => |p, a| result(time::timer_delete(p, a[0]));
    nr::CLOCK_SETTIME, "clock_settime", 2 => |p, a| result(misc::clock_settime(p, a[0], a[1]));
    nr::CLOCK_GETTIME, "clock_gettime", 2 => |p, a| result(misc::clock_gettime(p, a[0], a[1]));
    nr::CLOCK_GETRES, "clock_getres", 2 => |p, a| result(misc::clock_getres(p, a[0], a[1]));
    nr::CLOCK_NANOSLEEP, "clock_nanosleep", 4
        => |p, a| result(time::clock_nanosleep(p, a[0], a[1], a[2]));
    nr::PTRACE, "ptrace", 4 => |p, a| result(proc::ptrace(p, a[0], a[1], a[2], a[3]));
    nr::SCHED_SETPARAM, "sched_setparam", 2 => |p, a| result(misc::sched_setparam(p, a[0], a[1]));
    nr::SCHED_SETSCHEDULER, "sched_setscheduler", 3
        => |p, a| result(misc::sched_setscheduler(p, a[0], a[1], a[2]));
    nr::SCHED_GETSCHEDULER, "sched_getscheduler", 1
        => |p, a| result(misc::sched_getscheduler(p, a[0]));
    nr::SCHED_GETPARAM, "sched_getparam", 2 => |p, a| result(misc::sched_getparam(p, a[0], a[1]));
    nr::SCHED_SETAFFINITY, "sched_setaffinity", 3
        => |p, a| result(misc::sched_setaffinity(p, a[0], a[1], a[2]));
    nr::SCHED_GETAFFINITY, "sched_getaffinity", 3
        => |p, a| result(misc::sched_getaffinity(p, a[0], a[1], a[2]));
    nr::SCHED_YIELD, "sched_yield", 0 => |p, a| {
        crate::sched::relax();
        Action::Return(0)
    };
    nr::KILL, "kill", 2 => |p, a| result(signal::kill(p, a[0] as i64, a[1]));
    nr::TKILL, "tkill", 2 => |p, a| result(signal::tgkill(p, None, a[0], a[1]));
    nr::TGKILL, "tgkill", 3 => |p, a| result(signal::tgkill(p, Some(a[0]), a[1], a[2]));
    nr::SIGALTSTACK, "sigaltstack", 2 => |p, a| result(misc::sigaltstack(p, a[0], a[1]));
    // シグナルはまだ配送しないので、設定は受け付けるだけ
    nr::RT_SIGSUSPEND, "rt_sigsuspend", 2 => |p, a| result(signal::rt_sigsuspend(p, a[0], a[1]));
    nr::RT_SIGACTION, "rt_sigaction", 4 => |p, a| result(signal::rt_sigaction(p, a[0], a[1], a[2], a[3]));
    nr::RT_SIGPROCMASK, "rt_sigprocmask", 4
        => |p, a| result(signal::rt_sigprocmask(p, a[0], a[1], a[2], a[3]));
    nr::RT_SIGPENDING, "rt_sigpending", 2 => |p, a| result(signal::rt_sigpending(p, a[0], a[1]));
    nr::RT_SIGTIMEDWAIT, "rt_sigtimedwait", 4
        => |p, a| result(signal::rt_sigtimedwait(p, a[0], a[1], a[2], a[3]));
    nr::RT_SIGRETURN, "rt_sigreturn", 0 => |p, a| Action::SigReturn;
    nr::REBOOT, "reboot", 4 => |p, a| result(misc::reboot(p, a[0], a[1], a[2]));
    nr::SETREGID, "setregid", 2 => |p, a| result(cred::setregid(p, a[0], a[1]));
    nr::SETGID, "setgid", 1 => |p, a| result(cred::setgid(p, a[0]));
    nr::SETREUID, "setreuid", 2 => |p, a| result(cred::setreuid(p, a[0], a[1]));
    nr::SETUID, "setuid", 1 => |p, a| result(cred::setuid(p, a[0]));
    nr::SETRESUID, "setresuid", 3 => |p, a| result(cred::setresuid(p, a[0], a[1], a[2]));
    nr::GETRESUID, "getresuid", 3 => |p, a| result(cred::getresuid(p, a[0], a[1], a[2]));
    nr::SETRESGID, "setresgid", 3 => |p, a| result(cred::setresgid(p, a[0], a[1], a[2]));
    nr::GETRESGID, "getresgid", 3 => |p, a| result(cred::getresgid(p, a[0], a[1], a[2]));
    nr::SETFSUID, "setfsuid", 1 => |p, a| Action::Return(p.cred.euid as u64);
    nr::SETFSGID, "setfsgid", 1 => |p, a| Action::Return(p.cred.egid as u64);
    nr::SETPGID, "setpgid", 2 => |p, a| result(proc::setpgid(p, a[0], a[1]));
    nr::GETPGID, "getpgid", 1 => |p, a| result(proc::getpgid(p, a[0]));
    nr::GETSID, "getsid", 1 => |p, a| result(proc::getsid(p, a[0]));
    nr::SETSID, "setsid", 0 => |p, _a| result(proc::setsid(p));
    nr::GETGROUPS, "getgroups", 2 => |p, a| result(misc::getgroups(p, a[0], a[1]));
    nr::SETGROUPS, "setgroups", 2 => |p, a| result(cred::setgroups(p, a[0], a[1]));
    nr::UNAME, "uname", 1 => |p, a| result(misc::uname(p, a[0]));
    nr::GETRLIMIT, "getrlimit", 2 => |p, a| result(misc::prlimit64(p, 0, a[0], 0, a[1]));
    nr::SETRLIMIT, "setrlimit", 2 => |p, a| result(misc::prlimit64(p, 0, a[0], a[1], 0));
    nr::GETRUSAGE, "getrusage", 2 => |p, a| result(misc::getrusage(p, a[0], a[1]));
    nr::UMASK, "umask", 1 => |p, a| {
        let old = p.umask();
        p.set_umask(a[0] as u32 & 0o777);
        Action::Return(old as u64)
    };
    nr::PRCTL, "prctl", 5 => |p, a| result(misc::prctl(p, a[0], a[1]));
    nr::GETCPU, "getcpu", 3 => |p, a| result(misc::getcpu(p, a[0], a[1]));
    nr::SETTIMEOFDAY, "settimeofday", 2 => |p, a| result(misc::settimeofday(p, a[0], a[1]));
    nr::GETPID, "getpid", 0 => |p, a| Action::Return(p.tgid as u64); // スレッドのグループの番号
    // 資格情報(ADR-0005)
    nr::GETPPID, "getppid", 0 => |p, a| Action::Return(p.ppid as u64);
    nr::GETUID, "getuid", 0 => |p, a| Action::Return(p.cred.uid as u64);
    nr::GETEUID, "geteuid", 0 => |p, a| Action::Return(p.cred.euid as u64);
    nr::GETGID, "getgid", 0 => |p, a| Action::Return(p.cred.gid as u64);
    nr::GETEGID, "getegid", 0 => |p, a| Action::Return(p.cred.egid as u64);
    nr::GETTID, "gettid", 0 => |p, a| Action::Return(p.pid as u64);
    nr::SYSINFO, "sysinfo", 1 => |p, a| result(misc::sysinfo(p, a[0]));
    nr::SOCKET, "socket", 3 => |p, a| result(net::socket(p, a[0], a[1], a[2]));
    nr::SOCKETPAIR, "socketpair", 4 => |p, a| result(net::socketpair(p, a[0], a[1], a[2], a[3]));
    nr::BIND, "bind", 3 => |p, a| result(net::bind(p, a[0], a[1], a[2]));
    nr::LISTEN, "listen", 2 => |p, a| result(net::listen(p, a[0], a[1]));
    nr::ACCEPT, "accept", 3 => |p, a| result(net::accept4(p, a[0], a[1], a[2], 0));
    nr::CONNECT, "connect", 3 => |p, a| result(net::connect(p, a[0], a[1], a[2]));
    nr::GETSOCKNAME, "getsockname", 3 => |p, a| result(net::getsockname(p, a[0], a[1], a[2]));
    nr::GETPEERNAME, "getpeername", 3 => |p, a| result(net::getpeername(p, a[0], a[1], a[2]));
    nr::SENDTO, "sendto", 6 => |p, a| result(net::sendto(p, a[0], a[1], a[2], a[3], a[4], a[5]));
    nr::RECVFROM, "recvfrom", 6 => |p, a| result(net::recvfrom(p, a[0], a[1], a[2], a[3], a[4], a[5]));
    nr::SETSOCKOPT, "setsockopt", 5 => |p, a| result(net::setsockopt(p, a[0], a[1], a[2], a[3], a[4]));
    nr::GETSOCKOPT, "getsockopt", 5 => |p, a| result(net::getsockopt(p, a[0], a[1], a[2], a[3], a[4]));
    nr::SHUTDOWN, "shutdown", 2 => |p, a| result(net::shutdown(p, a[0], a[1]));
    nr::SENDMSG, "sendmsg", 3 => |p, a| result(net::sendmsg(p, a[0], a[1], a[2]));
    nr::RECVMSG, "recvmsg", 3 => |p, a| result(net::recvmsg(p, a[0], a[1], a[2]));
    nr::BRK, "brk", 1 => |p, a| Action::Return(mm::brk(p, a[0]));
    nr::MUNMAP, "munmap", 2 => |p, a| result(mm::munmap(p, a[0], a[1]));
    // 断ると、libc は「新しく確保してコピー」に切り替える
    nr::MREMAP, "mremap", 5 => |p, a| result(mm::mremap(p, a[0], a[1], a[2], a[3]));
    nr::CLONE, "clone", 5 => |p, a| proc::clone(p, a[0], a[1], a[2], a[3], a[4]);
    nr::EXECVE, "execve", 3 => |p, a| proc::execve(p, a[0], a[1], a[2]);
    nr::MMAP, "mmap", 6 => |p, a| result(mm::mmap(p, a[0], a[1], a[2], a[3], a[4], a[5]));
    nr::MPROTECT, "mprotect", 3 => |p, a| result(mm::mprotect(p, a[0], a[1], a[2]));
    nr::MSYNC, "msync", 3 => |p, a| result(mm::msync(p, a[0], a[1], a[2]));
    // 助言は無視してよい
    nr::MADVISE, "madvise", 3 => |p, a| result(mm::madvise(p, a[0], a[1], a[2]));
    nr::ACCEPT4, "accept4", 4 => |p, a| result(net::accept4(p, a[0], a[1], a[2], a[3]));
    nr::WAIT4, "wait4", 4 => |p, a| result(proc::wait4(p, a[0] as i64, a[1], a[2], a[3]));
    nr::PRLIMIT64, "prlimit64", 4 => |p, a| result(misc::prlimit64(p, a[0], a[1], a[2], a[3]));
    nr::RENAMEAT2, "renameat2", 5
        => |p, a| result(fs::renameat2(p, a[0], a[1], a[2], a[3], a[4]));
    nr::GETRANDOM, "getrandom", 3 => |p, a| result(misc::getrandom(p, a[0], a[1]));
    nr::MEMFD_CREATE, "memfd_create", 2 => |p, a| result(fs::memfd_create(p, a[0], a[1]));
    nr::COPY_FILE_RANGE, "copy_file_range", 6 => |p, a| result(fs::copy_file_range(p, a));
    nr::STATX, "statx", 5 => |p, a| result(fs::statx(p, a[0], a[1], a[2], a[3], a[4]));
    // io_uring は作らない(Linux で入れずにビルドしたカーネルと同じ ENOSYS。libuv は epoll に戻る)
    nr::IO_URING_SETUP, "io_uring_setup", 2 => |p, a| Action::Return(crate::Errno::ENOSYS.as_syscall_return());
    nr::PIDFD_OPEN, "pidfd_open", 2 => |p, a| result(proc::pidfd_open(p, a[0], a[1]));
    nr::OPENAT2, "openat2", 4 => |p, a| result(fs::openat2(p, a[0], a[1], a[2], a[3]));
}

/// 番号から表の行を探す。
pub fn lookup(nr: u64) -> Option<&'static Syscall> {
    TABLE.iter().find(|s| s.nr == nr)
}

/// トレースを表示するか(`trace-syscalls` feature でビルドしたとき BSP が有効にする)
pub static TRACE: AtomicBool = AtomicBool::new(false);

/// トレースの1行:`[trace] openat(0xffffffffffffff9c, 0x403000, 0x0) = 3`
pub fn trace_line(s: &Syscall, a: &[u64; 6], ret: u64) -> alloc::string::String {
    use core::fmt::Write;
    let mut line = alloc::format!("[trace] {}(", s.name);
    for (i, v) in a.iter().take(s.args.min(3)).enumerate() {
        let sep = if i == 0 { "" } else { ", " };
        let _ = write!(line, "{sep}{v:#x}");
    }
    let signed = ret as i64;
    let _ = if (-4095..0).contains(&signed) {
        let name = crate::errno::name(-signed as i32).unwrap_or("?");
        write!(line, ") = {signed} ({name})")
    } else if ret < 0x1000 {
        write!(line, ") = {ret}") // 小さな値(fd、バイト数)は 10 進数
    } else {
        write!(line, ") = {ret:#x}") // アドレスは 16 進数
    };
    line
}

/// システムコールを1つ処理する。
pub fn dispatch(p: &mut Process, nr: u64, a: [u64; 6]) -> Action {
    let Some(syscall) = lookup(nr) else {
        if let Some(count) = UNIMPLEMENTED.get(nr as usize)
            && count.fetch_add(1, Ordering::Relaxed) == 0
        {
            crate::println!("[pi-os] unimplemented syscall {nr}");
        }
        return Action::Return(crate::Errno::ENOSYS.as_syscall_return());
    };
    let start = crate::time::now_ns();
    let action = (syscall.handler)(p, a);
    let took = crate::time::now_ns().saturating_sub(start);
    stats::STATS.record(nr, took);
    let ret = match action {
        Action::Return(ret) => ret,
        _ => 0,
    };
    crate::trace::record_syscall(p.pid, nr, a[0], ret, took);
    // 読む人のいないパイプやソケットに書いた:SIGPIPE も送る(send の MSG_NOSIGNAL を除く)
    const MSG_NOSIGNAL: u64 = 0x4000;
    if action == Action::Return(crate::Errno::EPIPE.as_syscall_return()) {
        let flags = match nr {
            nr::SENDTO => a[3],
            nr::SENDMSG => a[2],
            _ => 0,
        };
        let writes = matches!(
            nr,
            nr::WRITE | nr::WRITEV | nr::PWRITE64 | nr::SENDTO | nr::SENDMSG
        );
        // 番号 0 は本物のスレッドではない(カーネルが直接作ったプロセス、ホストのテスト)
        if writes && flags & MSG_NOSIGNAL == 0 && p.pid != 0 {
            crate::process::PROCESSES.send(p.pid, crate::signal::SIGPIPE);
        }
    }
    if TRACE.load(Ordering::Relaxed) {
        match &action {
            &Action::Return(ret) => crate::println!("{}", trace_line(syscall, &a, ret)),
            Action::Exit(status) | Action::ExitGroup(status) => {
                crate::println!("[trace] {}({status}) = ?", syscall.name)
            }
            Action::Fork { .. } => crate::println!("[trace] {}(…) = (child)", syscall.name),
            Action::SigReturn => {
                crate::println!("[trace] {}() = (back from handler)", syscall.name)
            }
            Action::Exec { .. } => crate::println!("[trace] {}(…) = (new program)", syscall.name),
        }
    }
    action
}

#[cfg(test)]
mod tests_chmod;
#[cfg(test)]
mod tests_cred;
#[cfg(all(test, feature = "net"))]
mod tests_eth;
#[cfg(test)]
mod tests_eventfd;
#[cfg(test)]
mod tests_fifo;
#[cfg(test)]
mod tests_flock;
#[cfg(test)]
mod tests_futex;
#[cfg(all(test, feature = "net"))]
mod tests_inet;
#[cfg(all(test, feature = "net"))]
mod tests_inet6;
#[cfg(test)]
mod tests_inotify;
#[cfg(test)]
mod tests_link;
#[cfg(test)]
mod tests_mm;
#[cfg(test)]
mod tests_mount;
#[cfg(test)]
mod tests_pipe;
#[cfg(test)]
mod tests_proc;
#[cfg(test)]
mod tests_rename;
#[cfg(test)]
mod tests_rlimit;
#[cfg(test)]
mod tests_signal;
#[cfg(test)]
mod tests_socket;
#[cfg(test)]
mod tests_symlink;
#[cfg(test)]
mod tests_time;
#[cfg(test)]
mod tests_timer;
#[cfg(test)]
mod tests_times;
#[cfg(test)]
mod tests_tmp;
#[cfg(test)]
mod tests_tty;
#[cfg(all(test, feature = "net"))]
mod tests_udp;
#[cfg(test)]
mod tests_umask;
#[cfg(test)]
mod tests_unix;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::Errno;
    use crate::exec::Loaded;
    use crate::fs::devfs::{ConsoleFile, Devfs};
    use crate::fs::initramfs::Initramfs;
    use crate::fs::tar::tests::build;
    use crate::fs::vfs::Vfs;
    use crate::mm::user::tests::memory;
    use crate::process::Process;
    use crate::sync::SpinLock;
    use alloc::sync::Arc;
    use hal::addr::VirtAddr;
    use hal::console::Console;
    use hal::mmu::MapFlags;
    use std::boxed::Box;
    use std::vec::Vec;

    /// 書かれた内容を共有のバッファに残す出力先
    #[derive(Clone, Default)]
    pub struct Capture(
        pub Arc<SpinLock<Vec<u8>>>,
        pub Arc<SpinLock<std::collections::VecDeque<u8>>>,
    );

    impl Capture {
        /// 端末から入力が届いたことにする
        pub fn type_in(&self, bytes: &[u8]) {
            self.1.lock().extend(bytes);
        }
    }

    impl Console for Capture {
        fn write_bytes(&mut self, buf: &[u8]) {
            self.0.lock().extend_from_slice(buf);
        }

        fn read_byte(&mut self) -> Option<u8> {
            self.1.lock().pop_front()
        }
    }

    /// ユーザーの作業領域(読み書き可)
    pub const SCRATCH: u64 = 0x40_0000;

    /// ホストの時計をカウンタにする(ナノ秒単位)。カーネルでは ARM Generic Timer が入る
    fn host_counter() -> u64 {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        START
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_nanos() as u64
    }

    fn fake_space() -> Result<Box<dyn hal::mmu::AddressSpace>, crate::Errno> {
        Ok(Box::new(crate::mm::user::tests::FakeSpace::default()))
    }

    pub fn process() -> (Process, Capture) {
        crate::time::set_counter(host_counter, 1_000_000_000);
        let (mut mem, _) = memory();
        mem.map_zeroed(VirtAddr(SCRATCH), 0x4000, MapFlags::USER_RW)
            .unwrap();
        let out = Capture::default();
        let mut tar = build(&[
            ("etc/motd", b'0', b"Welcome to Pi-OS!\n"),
            ("bin/x", b'0', b"ELF"),
            ("etc/secret", b'0', b"s3cret"),
        ]);
        crate::fs::tar::tests::set_mode(&mut tar, "etc/motd", 0o644);
        crate::fs::tar::tests::set_mode(&mut tar, "etc/secret", 0o600);
        // execve のテスト用:小さな ELF と、それを使うシバンのスクリプト
        let tiny = crate::exec::test_elf::build(
            crate::exec::elf::EM_AARCH64,
            &[(crate::exec::elf::PT_LOAD, 5, 0x40_0000, b"CODE", 4)],
        );
        let extra = build(&[
            ("bin/tiny", b'0', &tiny),
            ("bin/script", b'0', b"#!/bin/tiny -x\n"),
        ]);
        tar.truncate(tar.len() - 1024); // 終わりの印を外して足す
        tar.extend_from_slice(&extra);
        crate::fs::tar::tests::set_mode(&mut tar, "bin/tiny", 0o755);
        crate::fs::tar::tests::set_mode(&mut tar, "bin/script", 0o755);
        let root = Initramfs::new(Box::leak(tar.into_boxed_slice())).unwrap();
        let console = Arc::new(ConsoleFile::new(Box::new(out.clone())));
        let vfs = Vfs::new(Arc::new(root));
        vfs.mount("/dev", Arc::new(Devfs::new(console.clone())));
        vfs.mount("/tmp", Arc::new(crate::fs::tmpfs::Tmpfs::new()));
        let loaded = Loaded {
            entry: SCRATCH,
            sp: SCRATCH + 0x1000,
            brk: 0x50_0000,
        };
        let mut p = Process::new(mem, loaded, Arc::new(vfs), console);
        p.new_space = fake_space;
        (p, out)
    }

    pub(crate) fn put(p: &mut Process, va: u64, bytes: &[u8]) {
        p.mem.copy_to_user(VirtAddr(va), bytes).unwrap();
    }

    pub(crate) fn get(p: &mut Process, va: u64, len: usize) -> Vec<u8> {
        let mut v = std::vec![0u8; len];
        p.mem.copy_from_user(VirtAddr(va), &mut v).unwrap();
        v
    }

    pub(crate) fn call(p: &mut Process, nr: u64, a: [u64; 6]) -> u64 {
        match dispatch(p, nr, a) {
            Action::Return(v) => v,
            other => panic!("unexpected {other:?}"),
        }
    }

    pub(crate) fn err(e: Errno) -> u64 {
        e.as_syscall_return()
    }

    pub(crate) const AT_FDCWD: u64 = -100i64 as u64;

    pub(crate) fn open(p: &mut Process, path: &[u8], flags: u64) -> u64 {
        put(p, SCRATCH + 0x3000, path);
        put(p, SCRATCH + 0x3000 + path.len() as u64, b"\0");
        call(p, nr::OPENAT, [AT_FDCWD, SCRATCH + 0x3000, flags, 0, 0, 0])
    }

    #[test]
    fn write_to_stdout_copies_user_bytes_to_the_console() {
        let (mut p, out) = process();
        put(&mut p, SCRATCH, b"hello\n");
        assert_eq!(call(&mut p, nr::WRITE, [1, SCRATCH, 6, 0, 0, 0]), 6);
        assert_eq!(&out.0.lock()[..], b"hello\n");
    }

    #[test]
    fn write_with_a_bad_pointer_is_efault() {
        let (mut p, out) = process();
        assert_eq!(
            call(&mut p, nr::WRITE, [1, 0xdead_0000, 4, 0, 0, 0]),
            err(Errno::EFAULT)
        );
        assert!(out.0.lock().is_empty());
    }

    #[test]
    fn unknown_fd_is_ebadf() {
        let (mut p, _) = process();
        assert_eq!(
            call(&mut p, nr::WRITE, [7, SCRATCH, 1, 0, 0, 0]),
            err(Errno::EBADF)
        );
        assert_eq!(
            call(&mut p, nr::CLOSE, [7, 0, 0, 0, 0, 0]),
            err(Errno::EBADF)
        );
    }

    #[test]
    fn exit_and_exit_group_end_the_process_with_the_low_byte_of_the_status() {
        let (mut p, _) = process();
        assert_eq!(
            dispatch(&mut p, nr::EXIT_GROUP, [3, 0, 0, 0, 0, 0]),
            Action::ExitGroup(3)
        );
        assert_eq!(
            dispatch(&mut p, nr::EXIT, [0x1ff, 0, 0, 0, 0, 0]),
            Action::Exit(0xff)
        );
    }

    #[test]
    fn unknown_syscall_is_enosys_and_recorded() {
        let (mut p, _) = process();
        let before = unimplemented_count(511);
        assert_eq!(call(&mut p, 511, [0; 6]), err(Errno::ENOSYS));
        assert_eq!(unimplemented_count(511), before + 1);
    }

    #[test]
    fn open_read_and_close_a_file() {
        let (mut p, _) = process();
        let fd = open(&mut p, b"/etc/motd", 0);
        assert_eq!(fd, 3, "0, 1, 2 are stdio");
        assert_eq!(call(&mut p, nr::READ, [fd, SCRATCH, 7, 0, 0, 0]), 7);
        assert_eq!(get(&mut p, SCRATCH, 7), b"Welcome");
        assert_eq!(call(&mut p, nr::READ, [fd, SCRATCH, 100, 0, 0, 0]), 11);
        assert_eq!(
            call(&mut p, nr::READ, [fd, SCRATCH, 100, 0, 0, 0]),
            0,
            "end of file"
        );
        assert_eq!(call(&mut p, nr::CLOSE, [fd, 0, 0, 0, 0, 0]), 0);
        assert_eq!(
            call(&mut p, nr::READ, [fd, SCRATCH, 1, 0, 0, 0]),
            err(Errno::EBADF)
        );
    }

    #[test]
    fn relative_paths_use_the_working_directory() {
        let (mut p, _) = process();
        assert_eq!(open(&mut p, b"etc/../etc//motd", 0), 3);
    }

    #[test]
    fn open_errors() {
        let (mut p, _) = process();
        assert_eq!(open(&mut p, b"/nope", 0), err(Errno::ENOENT));
        assert_eq!(
            open(&mut p, b"/etc/motd", 0o1),
            err(Errno::EROFS),
            "O_WRONLY"
        );
        assert_eq!(open(&mut p, b"/new", 0o101), err(Errno::EROFS), "O_CREAT");
        assert_eq!(open(&mut p, b"/etc/motd", 0o40000), err(Errno::ENOTDIR));
    }

    #[test]
    fn lseek_moves_the_file_position() {
        let (mut p, _) = process();
        let fd = open(&mut p, b"/etc/motd", 0);
        assert_eq!(call(&mut p, nr::LSEEK, [fd, 11, 0, 0, 0, 0]), 11);
        assert_eq!(call(&mut p, nr::LSEEK, [fd, -7i64 as u64, 2, 0, 0, 0]), 11);
        assert_eq!(call(&mut p, nr::READ, [fd, SCRATCH, 5, 0, 0, 0]), 5);
        assert_eq!(get(&mut p, SCRATCH, 5), b"Pi-OS");
        assert_eq!(call(&mut p, nr::LSEEK, [fd, 0, 1, 0, 0, 0]), 16);
        assert_eq!(
            call(&mut p, nr::LSEEK, [fd, -100i64 as u64, 1, 0, 0, 0]),
            err(Errno::EINVAL)
        );
        assert_eq!(
            call(&mut p, nr::LSEEK, [1, 0, 0, 0, 0, 0]),
            err(Errno::ESPIPE)
        );
    }

    #[test]
    fn fstat_and_newfstatat_report_type_and_size() {
        let (mut p, _) = process();
        let fd = open(&mut p, b"/etc/motd", 0);
        assert_eq!(call(&mut p, nr::FSTAT, [fd, SCRATCH, 0, 0, 0, 0]), 0);
        let st = get(&mut p, SCRATCH, 128);
        let mode = u32::from_le_bytes(st[16..20].try_into().unwrap());
        let size = u64::from_le_bytes(st[48..56].try_into().unwrap());
        assert_eq!(mode & 0o170000, 0o100000, "S_IFREG");
        assert_eq!(size, 18);
        put(&mut p, SCRATCH + 0x200, b"/etc\0");
        assert_eq!(
            call(
                &mut p,
                nr::NEWFSTATAT,
                [AT_FDCWD, SCRATCH + 0x200, SCRATCH, 0, 0, 0]
            ),
            0
        );
        let mode = u32::from_le_bytes(get(&mut p, SCRATCH + 16, 4).try_into().unwrap());
        assert_eq!(mode & 0o170000, 0o040000, "S_IFDIR");
        assert_eq!(call(&mut p, nr::FSTAT, [1, SCRATCH, 0, 0, 0, 0]), 0);
        let mode = u32::from_le_bytes(get(&mut p, SCRATCH + 16, 4).try_into().unwrap());
        assert_eq!(mode & 0o170000, 0o020000, "S_IFCHR");
    }

    #[test]
    fn statx_reports_the_basic_stats_and_which_ones_it_filled() {
        let (mut p, _) = process();
        put(&mut p, SCRATCH + 0x200, b"/etc/motd\0");
        // statx(dirfd, path, flags, mask, buf)。STATX_BASIC_STATS = 0x7ff
        let args = [AT_FDCWD, SCRATCH + 0x200, 0, 0x7ff, SCRATCH, 0];
        assert_eq!(call(&mut p, nr::STATX, args), 0);
        let b = get(&mut p, SCRATCH, 256);
        let u32_at = |at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
        let u64_at = |at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
        assert_eq!(u32_at(0), 0x7ff, "stx_mask");
        assert_eq!(u32_at(4), 4096, "stx_blksize");
        let mode = u16::from_le_bytes(b[28..30].try_into().unwrap());
        assert_eq!(mode as u32 & 0o170000, 0o100000, "S_IFREG");
        assert_eq!(u64_at(40), 18, "stx_size");
        assert_eq!(u64_at(48), 1, "stx_blocks");
        assert!(u32_at(16) >= 1, "stx_nlink");
        // fstat と同じ inode と mtime
        let fd = open(&mut p, b"/etc/motd", 0);
        assert_eq!(
            call(&mut p, nr::FSTAT, [fd, SCRATCH + 0x400, 0, 0, 0, 0]),
            0
        );
        let st = get(&mut p, SCRATCH + 0x400, 128);
        assert_eq!(&b[32..40], &st[8..16], "ino");
        assert_eq!(&b[112..120], &st[88..96], "mtime の秒");
        // AT_EMPTY_PATH で fd を
        put(&mut p, SCRATCH + 0x300, b"\0");
        let args = [fd, SCRATCH + 0x300, 0x1000, 0x7ff, SCRATCH + 0x600, 0];
        assert_eq!(call(&mut p, nr::STATX, args), 0);
        assert_eq!(get(&mut p, SCRATCH + 0x600 + 40, 8), 18u64.to_le_bytes());
    }

    #[test]
    fn statx_checks_its_arguments_like_linux() {
        let (mut p, _) = process();
        let einval = Errno::EINVAL.as_syscall_return();
        put(&mut p, SCRATCH + 0x200, b"/etc/motd\0");
        // Rust の std の確かめ:NULL で EFAULT
        assert_eq!(
            call(&mut p, nr::STATX, [AT_FDCWD, 0, 0, 0, 0, 0]),
            Errno::EFAULT.as_syscall_return()
        );
        let path = SCRATCH + 0x200;
        // 知らないフラグ、予約の mask、同期の種類の両方
        assert_eq!(
            call(
                &mut p,
                nr::STATX,
                [AT_FDCWD, path, 0x8000_0000, 0x7ff, SCRATCH, 0]
            ),
            einval
        );
        assert_eq!(
            call(
                &mut p,
                nr::STATX,
                [AT_FDCWD, path, 0, 0x8000_0000, SCRATCH, 0]
            ),
            einval
        );
        assert_eq!(
            call(
                &mut p,
                nr::STATX,
                [AT_FDCWD, path, 0x6000, 0x7ff, SCRATCH, 0]
            ),
            einval
        );
        // 空のパス(AT_EMPTY_PATH なし)
        put(&mut p, SCRATCH + 0x300, b"\0");
        assert_eq!(
            call(
                &mut p,
                nr::STATX,
                [AT_FDCWD, SCRATCH + 0x300, 0, 0x7ff, SCRATCH, 0]
            ),
            Errno::ENOENT.as_syscall_return()
        );
    }

    #[test]
    fn writev_and_readv_handle_multiple_buffers() {
        let (mut p, out) = process();
        put(&mut p, SCRATCH, b"Hello, ");
        put(&mut p, SCRATCH + 0x100, b"world\n");
        let iov: Vec<u8> = [SCRATCH, 7, SCRATCH + 0x100, 6]
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .collect();
        put(&mut p, SCRATCH + 0x200, &iov);
        assert_eq!(
            call(&mut p, nr::WRITEV, [1, SCRATCH + 0x200, 2, 0, 0, 0]),
            13
        );
        assert_eq!(&out.0.lock()[..], b"Hello, world\n");

        let fd = open(&mut p, b"/etc/motd", 0);
        let iov: Vec<u8> = [SCRATCH + 0x400, 3, SCRATCH + 0x500, 4]
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .collect();
        put(&mut p, SCRATCH + 0x200, &iov);
        assert_eq!(
            call(&mut p, nr::READV, [fd, SCRATCH + 0x200, 2, 0, 0, 0]),
            7
        );
        assert_eq!(get(&mut p, SCRATCH + 0x400, 3), b"Wel");
        assert_eq!(get(&mut p, SCRATCH + 0x500, 4), b"come");
    }

    #[test]
    fn ioctl_winsize_answers_only_for_terminals() {
        let (mut p, _) = process();
        assert_eq!(
            call(&mut p, nr::IOCTL, [1, TIOCGWINSZ, SCRATCH, 0, 0, 0]),
            0
        );
        assert_eq!(get(&mut p, SCRATCH, 4), [24, 0, 80, 0]);
        let fd = open(&mut p, b"/etc/motd", 0);
        assert_eq!(
            call(&mut p, nr::IOCTL, [fd, TIOCGWINSZ, SCRATCH, 0, 0, 0]),
            err(Errno::ENOTTY)
        );
    }

    #[test]
    fn getcwd_returns_the_working_directory() {
        let (mut p, _) = process();
        assert_eq!(call(&mut p, nr::GETCWD, [SCRATCH, 64, 0, 0, 0, 0]), 2);
        assert_eq!(get(&mut p, SCRATCH, 2), b"/\0");
        assert_eq!(
            call(&mut p, nr::GETCWD, [SCRATCH, 1, 0, 0, 0, 0]),
            err(Errno::ERANGE)
        );
    }

    #[test]
    fn dev_null_discards_writes_and_reads_nothing() {
        let (mut p, _) = process();
        let fd = open(&mut p, b"/dev/null", 2);
        assert_eq!(call(&mut p, nr::WRITE, [fd, SCRATCH, 10, 0, 0, 0]), 10);
        assert_eq!(call(&mut p, nr::READ, [fd, SCRATCH, 10, 0, 0, 0]), 0);
    }
}
