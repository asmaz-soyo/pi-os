//! eventfd:64 ビットの数え 1 つだけを持つファイル。スレッドやプロセスのあいだで「起きて」を伝える。
//!
//! `write(n)` は数えに n を足し、`read` は数えを返して 0 に戻す(`EFD_SEMAPHORE` なら 1 を返して
//! 1 減らす)。数えが 0 でなければ poll / epoll で読める。tokio(uv が使う)は、epoll で待っている
//! スレッドを起こすのにこれを使う。

use crate::Errno;
use crate::fs::vfs::{File, FileKind, Stat};
use crate::sync::SpinLock;

/// 数えの最大(u64::MAX は書けない値として残しておく。Linux と同じ)
const MAX: u64 = u64::MAX - 1;

pub struct EventFd {
    count: SpinLock<u64>,
    /// 1 ずつ読む(EFD_SEMAPHORE)
    semaphore: bool,
    /// 待たずに EAGAIN を返す(EFD_NONBLOCK)
    nonblock: bool,
    /// 数えが変わるのを待つタスク(読む側は 0 でなくなるのを、書く側は空きができるのを待つ)
    wq: crate::wait::WaitQueue,
}

impl EventFd {
    pub fn new(init: u64, semaphore: bool, nonblock: bool) -> Self {
        Self {
            count: SpinLock::new(init),
            semaphore,
            nonblock,
            wq: crate::wait::WaitQueue::new(),
        }
    }

    /// 読めるなら読む(数えが 0 なら None)
    fn try_take(&self) -> Option<u64> {
        let mut count = self.count.lock();
        if *count == 0 {
            return None;
        }
        let n = if self.semaphore { 1 } else { *count };
        *count -= n;
        Some(n)
    }

    /// 足せるなら足す(あふれるなら None)
    fn try_add(&self, n: u64) -> Option<()> {
        let mut count = self.count.lock();
        if MAX - *count < n {
            return None;
        }
        *count += n;
        Some(())
    }
}

impl File for EventFd {
    fn stat(&self) -> Stat {
        Stat {
            kind: FileKind::Regular,
            mode: 0o600,
            size: 0,
            ino: 0x2_0001,
            uid: 0,
            gid: 0,
            ..Default::default()
        }
    }

    fn read(&self, offset: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        self.read_with(offset, buf, self.nonblock)
    }

    fn read_with(&self, _offset: u64, buf: &mut [u8], nonblock: bool) -> Result<usize, Errno> {
        if buf.len() < 8 {
            return Err(Errno::EINVAL);
        }
        let n = match self.try_take() {
            Some(n) => n,
            None if nonblock => return Err(Errno::EAGAIN),
            None => crate::wait::wait_event_intr(&[&self.wq], || self.try_take())?,
        };
        buf[..8].copy_from_slice(&n.to_le_bytes());
        // 空きができたので、あふれて待っていた書く側を起こす
        self.wq.wake_all();
        Ok(8)
    }

    fn write(&self, offset: u64, buf: &[u8]) -> Result<usize, Errno> {
        self.write_with(offset, buf, self.nonblock)
    }

    fn write_with(&self, _offset: u64, buf: &[u8], nonblock: bool) -> Result<usize, Errno> {
        let raw: [u8; 8] = buf
            .get(..8)
            .and_then(|b| b.try_into().ok())
            .ok_or(Errno::EINVAL)?;
        let n = u64::from_le_bytes(raw);
        if n == u64::MAX {
            return Err(Errno::EINVAL);
        }
        match self.try_add(n) {
            Some(()) => {}
            None if nonblock => return Err(Errno::EAGAIN),
            None => crate::wait::wait_event_intr(&[&self.wq], || self.try_add(n))?,
        }
        // 読む側(と poll / epoll)を起こす
        self.wq.wake_all();
        Ok(8)
    }

    fn poll_readable(&self) -> bool {
        *self.count.lock() > 0
    }

    /// 1 を足してもあふれない(上限は u64::MAX - 1)
    fn poll_writable(&self) -> bool {
        *self.count.lock() < u64::MAX - 1
    }

    fn is_read_only(&self) -> bool {
        false
    }
}
