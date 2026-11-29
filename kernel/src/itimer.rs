//! 区間タイマ(setitimer の ITIMER_REAL、alarm):期限が来たら、プロセスに SIGALRM を送る。
//!
//! タイマはプロセス(スレッドのグループ)ごとに 1 つ。fork した子は受け継がない(Linux と同じ)。
//! 期限を見て SIGALRM を送るのは、カーネルのスレッド([`run`])。割り込みの中でシグナルを送ると、
//! プロセスの表のロックを割り込みの中で取ることになるので(ADR-0010)、いちばん早い期限まで眠る
//! スレッドに任せる。もっと早い期限が入ったら、そのスレッドを起こす。

use crate::process::Pid;
use crate::sync::SpinLock;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

/// プロセスのタイマ:(期限の時刻、繰り返しの間隔。どちらもナノ秒。間隔 0 は 1 回だけ)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timer {
    pub deadline: u64,
    pub interval: u64,
}

/// タイマの表(時刻は引数でもらう:ホストでテストできるように)
#[derive(Default)]
pub struct Timers {
    timers: BTreeMap<Pid, Timer>,
}

impl Timers {
    pub const fn new() -> Self {
        Self {
            timers: BTreeMap::new(),
        }
    }

    /// 時刻 `now` に、`value` ナノ秒後(0 なら止める)、間隔 `interval` で動かす。
    /// 前の (残り, 間隔) を返す
    pub fn set(&mut self, pid: Pid, now: u64, value: u64, interval: u64) -> (u64, u64) {
        let old = self.get(pid, now);
        if value == 0 {
            self.timers.remove(&pid);
        } else {
            self.timers.insert(
                pid,
                Timer {
                    deadline: now + value,
                    interval,
                },
            );
        }
        old
    }

    /// 時刻 `now` での (残り, 間隔)。動いていなければ (0, 0)
    pub fn get(&self, pid: Pid, now: u64) -> (u64, u64) {
        self.timers.get(&pid).map_or((0, 0), |t| {
            // 期限が来たのにまだ送っていないものは、残りを最小の 1 にする(0 は「止まっている」)
            (t.deadline.saturating_sub(now).max(1), t.interval)
        })
    }

    /// 時刻 `now` までに期限が来たプロセス。繰り返すものは次の期限に進め、1 回だけのものは外す
    pub fn take_due(&mut self, now: u64) -> Vec<Pid> {
        let mut due = Vec::new();
        self.timers.retain(|&pid, t| {
            if t.deadline > now {
                return true;
            }
            due.push(pid);
            if t.interval == 0 {
                return false;
            }
            // 遅れていたら、今より後の最初の期限に合わせる(取りこぼした分はまとめて 1 回)
            let behind = (now - t.deadline) / t.interval;
            t.deadline += (behind + 1) * t.interval;
            true
        });
        due
    }

    /// いちばん早い期限(なければ None)
    pub fn next_deadline(&self) -> Option<u64> {
        self.timers.values().map(|t| t.deadline).min()
    }

    /// プロセスが終わった
    pub fn forget(&mut self, pid: Pid) {
        self.timers.remove(&pid);
    }
}

static TIMERS: SpinLock<Timers> = SpinLock::new(Timers::new());
/// 期限を見るスレッド(0 = まだいない)
static THREAD: AtomicU32 = AtomicU32::new(0);

/// setitimer(ITIMER_REAL) の中身。前の (残り, 間隔) を返す
pub fn set(pid: Pid, value: u64, interval: u64) -> (u64, u64) {
    let old = TIMERS
        .lock()
        .set(pid, crate::time::now_ns(), value, interval);
    // 期限が変わった:眠っているスレッドに、期限を見直させる
    let tid = THREAD.load(Ordering::Relaxed);
    if tid != 0 {
        crate::sched::wake(tid);
    }
    old
}

/// getitimer(ITIMER_REAL)
pub fn get(pid: Pid) -> (u64, u64) {
    TIMERS.lock().get(pid, crate::time::now_ns())
}

/// プロセスが終わったら、タイマも捨てる
pub fn forget(pid: Pid) {
    TIMERS.lock().forget(pid);
}

/// 期限を見るカーネルのスレッド。いちばん早い期限まで眠り、来たら SIGALRM を送る
pub fn run(_: usize) {
    THREAD.store(crate::sched::current(), Ordering::Relaxed);
    loop {
        let due = TIMERS.lock().take_due(crate::time::now_ns());
        for pid in due {
            let _ = crate::process::PROCESSES.send_group(pid, crate::signal::SIGALRM);
        }
        let next = TIMERS.lock().next_deadline().unwrap_or(u64::MAX);
        crate::sched::sleep_until(next);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    #[test]
    fn a_one_shot_timer_fires_once() {
        let mut t = Timers::new();
        assert_eq!(t.set(1, 0, 100 * MS, 0), (0, 0));
        assert_eq!(t.get(1, 30 * MS), (70 * MS, 0));
        assert!(t.take_due(99 * MS).is_empty());
        assert_eq!(t.take_due(100 * MS), [1]);
        assert_eq!(t.get(1, 101 * MS), (0, 0), "止まった");
        assert!(t.take_due(1000 * MS).is_empty());
    }

    #[test]
    fn an_interval_timer_repeats_and_catches_up_once() {
        let mut t = Timers::new();
        t.set(2, 0, 50 * MS, 50 * MS);
        assert_eq!(t.take_due(50 * MS), [2]);
        assert_eq!(t.next_deadline(), Some(100 * MS));
        // 遅れて見たら、取りこぼした分はまとめて 1 回。次は今より後の最初の期限
        assert_eq!(t.take_due(260 * MS), [2]);
        assert_eq!(t.next_deadline(), Some(300 * MS));
    }

    #[test]
    fn setting_returns_the_old_timer_and_zero_stops_it() {
        let mut t = Timers::new();
        t.set(3, 0, 5000 * MS, 0);
        assert_eq!(t.set(3, 1000 * MS, 0, 0), (4000 * MS, 0));
        assert_eq!(t.next_deadline(), None);
        t.set(4, 0, 10 * MS, 0);
        t.forget(4);
        assert_eq!(t.get(4, 0), (0, 0));
    }

    #[test]
    fn processes_have_their_own_timers() {
        let mut t = Timers::new();
        t.set(5, 0, 10 * MS, 0);
        t.set(6, 0, 20 * MS, 0);
        assert_eq!(t.take_due(15 * MS), [5]);
        assert_eq!(t.next_deadline(), Some(20 * MS));
    }
}
