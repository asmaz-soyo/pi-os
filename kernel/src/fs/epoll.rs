//! epoll:登録した fd のうち、準備ができたものを教えるファイル。

use crate::fs::vfs::{File, FileKind, Stat};
use crate::sync::SpinLock;
use alloc::collections::BTreeMap;

pub const EPOLLIN: u32 = 0x1;
pub const EPOLLOUT: u32 = 0x4;
/// エッジトリガ:状態が変わったときだけ知らせる(読み切るまで、何度も知らせない)
pub const EPOLLET: u32 = 1 << 31;
/// 一度知らせたら、EPOLL_CTL_MOD されるまで知らせない
pub const EPOLLONESHOT: u32 = 1 << 30;

/// 関心のある fd 1 つ
#[derive(Clone, Copy)]
pub struct Interest {
    /// 待つ出来事(EPOLLIN、EPOLLOUT、EPOLLET…)
    pub events: u32,
    /// 返すときに添える値
    pub data: u64,
    /// エッジトリガ:最後に知らせたときに準備ができていた出来事と、そのときの
    /// `wait::poll_events()`。そのあと何も起きていなければ、同じ準備は知らせない
    pub reported: u32,
    pub seen: u64,
    /// EPOLLONESHOT で知らせたあと(MOD で戻す)
    pub disarmed: bool,
}

impl Interest {
    pub fn new(events: u32, data: u64) -> Self {
        Self {
            events,
            data,
            reported: 0,
            seen: 0,
            disarmed: false,
        }
    }

    /// 今の準備 `ready` と出来事の回数 `now` から、知らせる出来事を決める(知らせないなら 0)。
    /// 次に見るときのために、自分の状態を変える
    pub fn report(&mut self, ready: u32, now: u64) -> u32 {
        if self.disarmed || ready == 0 {
            self.reported &= ready;
            return 0;
        }
        if self.events & EPOLLET != 0 {
            let changed = ready & !self.reported != 0 || now != self.seen;
            if !changed {
                return 0;
            }
            self.reported = ready;
            self.seen = now;
        }
        if self.events & EPOLLONESHOT != 0 {
            self.disarmed = true;
        }
        ready
    }
}

/// 関心のある fd → 関心
#[derive(Default)]
pub struct Epoll {
    pub interest: SpinLock<BTreeMap<u64, Interest>>,
}

impl Epoll {
    pub fn new() -> Self {
        Self::default()
    }
}

impl File for Epoll {
    fn stat(&self) -> Stat {
        Stat {
            kind: FileKind::CharDevice,
            mode: 0o600,
            size: 0,
            ino: 0x3_0000,
            uid: 0,
            gid: 0,
            ..Default::default()
        }
    }

    fn poll_readable(&self) -> bool {
        false // epoll の入れ子はまだ扱わない
    }

    fn as_any(&self) -> Option<&dyn core::any::Any> {
        Some(self)
    }
}
