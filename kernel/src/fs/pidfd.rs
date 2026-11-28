//! pidfd:プロセスを指す fd(`pidfd_open`)。
//!
//! プロセスが終わると「読める」(POLLIN)になる。poll や epoll で、子が終わるのを待てる
//! (シグナルの SIGCHLD を使わずに)。中身を read することはできない(EINVAL)。

use crate::fs::vfs::{File, FileKind, Stat};
use crate::process::{PROCESSES, Pid};

pub struct PidFd {
    pid: Pid,
}

impl PidFd {
    pub fn new(pid: Pid) -> Self {
        Self { pid }
    }
}

impl File for PidFd {
    fn stat(&self) -> Stat {
        Stat {
            kind: FileKind::CharDevice,
            mode: 0o600,
            ino: 0x7_0000,
            ..Default::default()
        }
    }

    /// プロセス(スレッドのグループ)のスレッドが 1 つも残っていなければ、終わった
    fn poll_readable(&self) -> bool {
        PROCESSES.threads_of(self.pid).is_empty()
    }
}
