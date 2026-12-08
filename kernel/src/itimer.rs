//! タイマ:区間タイマ(setitimer の ITIMER_REAL、alarm)と POSIX タイマ(timer_create)。
//! 期限が来たら、プロセスかスレッドにシグナルを送る。
//!
//! 区間タイマはプロセス(スレッドのグループ)ごとに 1 つで、期限に SIGALRM。POSIX タイマは
//! プロセスがいくつでも作れ、送るシグナルと相手(プロセスか、そのスレッドの 1 つ)を選べる。
//! どちらも fork した子は受け継がない(Linux と同じ)。
//! 期限を見てシグナルを送るのは、カーネルのスレッド([`run`])。割り込みの中でシグナルを送ると、
//! プロセスの表のロックを割り込みの中で取ることになるので(ADR-0010)、いちばん早い期限まで眠る
//! スレッドに任せる。もっと早い期限が入ったら、そのスレッドを起こす。

use crate::Errno;
use crate::process::Pid;
use crate::sync::SpinLock;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

/// プロセスの中のタイマの名前
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Id {
    /// 区間タイマ(ITIMER_REAL)
    Real,
    /// POSIX タイマ(timer_create が返す番号)
    Posix(u32),
}

/// 期限が来たときに知らせる先
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notify {
    /// 知らせない(SIGEV_NONE。timer_gettime で見るだけ)
    None,
    /// プロセスにシグナル(SIGEV_SIGNAL)
    Group(u32),
    /// スレッドにシグナル(SIGEV_THREAD_ID。musl の SIGEV_THREAD はこれを使う)
    Thread(Pid, u32),
}

/// タイマ。期限と間隔はナノ秒(間隔 0 は 1 回だけ)。期限が None なら止まっている
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timer {
    pub deadline: Option<u64>,
    pub interval: u64,
    pub notify: Notify,
    /// シグナルに添える値(sigev_value)
    pub value: u64,
    /// 最後に知らせたときに、取りこぼしていた回数(timer_getoverrun)
    pub overrun: u32,
    /// 実時間の時計(CLOCK_REALTIME)のタイマ(TIMER_ABSTIME の時刻を直すのに使う)
    pub realtime: bool,
}

/// 期限が来たタイマ
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fired {
    pub pid: Pid,
    pub id: Id,
    pub notify: Notify,
    pub value: u64,
    /// 遅れて見たので、まとめて 1 回にした回数
    pub missed: u32,
}

/// 1 つのプロセスが作れる POSIX タイマの数
pub const MAX_TIMERS: usize = 256;

/// タイマの表(時刻は引数でもらう:ホストでテストできるように)
#[derive(Default)]
pub struct Timers {
    timers: BTreeMap<(Pid, Id), Timer>,
}

impl Timers {
    pub const fn new() -> Self {
        Self {
            timers: BTreeMap::new(),
        }
    }

    /// 区間タイマを、時刻 `now` に `value` ナノ秒後(0 なら止める)、間隔 `interval` で動かす。
    /// 前の (残り, 間隔) を返す
    pub fn set(&mut self, pid: Pid, now: u64, value: u64, interval: u64) -> (u64, u64) {
        let old = self.get(pid, now);
        if value == 0 {
            self.timers.remove(&(pid, Id::Real));
        } else {
            self.timers.insert(
                (pid, Id::Real),
                Timer {
                    deadline: Some(now + value),
                    interval,
                    notify: Notify::Group(crate::signal::SIGALRM),
                    value: 0,
                    overrun: 0,
                    realtime: false,
                },
            );
        }
        old
    }

    /// 区間タイマの、時刻 `now` での (残り, 間隔)。動いていなければ (0, 0)
    pub fn get(&self, pid: Pid, now: u64) -> (u64, u64) {
        self.query(pid, Id::Real, now).unwrap_or((0, 0))
    }

    /// POSIX タイマを作る(止まった状態で)。番号を返す。作りすぎなら EAGAIN。
    /// `value` が None なら、番号をシグナルに添える(sigevent を渡さなかったとき。Linux と同じ)
    pub fn create(&mut self, pid: Pid, notify: Notify, value: Option<u64>) -> Result<u32, Errno> {
        let mut id = 0;
        let mut count = 0;
        for &(owner, t) in self.timers.keys() {
            if let (true, Id::Posix(n)) = (owner == pid, t) {
                count += 1;
                id = id.max(n + 1);
            }
        }
        if count >= MAX_TIMERS {
            return Err(Errno::EAGAIN);
        }
        self.timers.insert(
            (pid, Id::Posix(id)),
            Timer {
                deadline: None,
                interval: 0,
                notify,
                value: value.unwrap_or(id as u64),
                overrun: 0,
                realtime: false,
            },
        );
        Ok(id)
    }

    /// POSIX タイマを、時刻 `deadline`(None なら止める)、間隔 `interval` で動かす。
    /// 前の (残り, 間隔) を返す。タイマがなければ EINVAL
    pub fn arm(
        &mut self,
        pid: Pid,
        id: u32,
        now: u64,
        deadline: Option<u64>,
        interval: u64,
    ) -> Result<(u64, u64), Errno> {
        let old = self.query(pid, Id::Posix(id), now)?;
        let t = self
            .timers
            .get_mut(&(pid, Id::Posix(id)))
            .ok_or(Errno::EINVAL)?;
        t.deadline = deadline;
        t.interval = if deadline.is_some() { interval } else { 0 };
        // 設定し直すと、取りこぼしの数も 0 から(Linux と同じ)
        t.overrun = 0;
        Ok(old)
    }

    /// 時刻 `now` での (残り, 間隔)。止まっていれば (0, 間隔)。タイマがなければ EINVAL
    pub fn query(&self, pid: Pid, id: Id, now: u64) -> Result<(u64, u64), Errno> {
        let t = self.timers.get(&(pid, id)).ok_or(Errno::EINVAL)?;
        // 期限が来たのにまだ送っていないものは、残りを最小の 1 にする(0 は「止まっている」)
        let rest = t.deadline.map_or(0, |d| d.saturating_sub(now).max(1));
        Ok((rest, t.interval))
    }

    /// 最後に知らせたときの取りこぼしの回数(timer_getoverrun)
    pub fn overrun(&self, pid: Pid, id: u32) -> Result<u32, Errno> {
        self.timers
            .get(&(pid, Id::Posix(id)))
            .map(|t| t.overrun)
            .ok_or(Errno::EINVAL)
    }

    /// 取りこぼしの回数を残す(タイマのシグナルを受け取ったときに。Linux と同じく、
    /// timer_getoverrun が返すのは最後に受け取ったシグナルの数)
    pub fn set_overrun(&mut self, pid: Pid, id: u32, overrun: u32) {
        if let Some(t) = self.timers.get_mut(&(pid, Id::Posix(id))) {
            t.overrun = overrun;
        }
    }

    /// POSIX タイマを消す
    pub fn delete(&mut self, pid: Pid, id: u32) -> Result<(), Errno> {
        self.timers
            .remove(&(pid, Id::Posix(id)))
            .map(|_| ())
            .ok_or(Errno::EINVAL)
    }

    /// 時刻 `now` までに期限が来たタイマ。繰り返すものは次の期限に進め、1 回だけのものは
    /// 止める(区間タイマは外す)
    pub fn take_due(&mut self, now: u64) -> Vec<Fired> {
        let mut due = Vec::new();
        self.timers.retain(|&(pid, id), t| {
            let Some(deadline) = t.deadline.filter(|&d| d <= now) else {
                return true;
            };
            let mut missed = 0;
            // 間隔 0 は 1 回だけ:止める。繰り返すものは、遅れていたら今より後の最初の期限に
            // 合わせる(取りこぼした分はまとめて 1 回)
            t.deadline = (now - deadline).checked_div(t.interval).map(|behind| {
                missed = behind.min(i32::MAX as u64) as u32;
                deadline + (behind + 1) * t.interval
            });
            due.push(Fired {
                pid,
                id,
                notify: t.notify,
                value: t.value,
                missed,
            });
            t.deadline.is_some() || id != Id::Real
        });
        due
    }

    /// いちばん早い期限(なければ None)
    pub fn next_deadline(&self) -> Option<u64> {
        self.timers.values().filter_map(|t| t.deadline).min()
    }

    /// プロセスが終わった:全部のタイマを捨てる
    pub fn forget(&mut self, pid: Pid) {
        self.timers.retain(|&(owner, _), _| owner != pid);
    }

    /// execve:POSIX タイマだけを捨てる(区間タイマは残る。Linux と同じ)
    pub fn forget_posix(&mut self, pid: Pid) {
        self.timers
            .retain(|&(owner, id), _| owner != pid || id == Id::Real);
    }
}

static TIMERS: SpinLock<Timers> = SpinLock::new(Timers::new());
/// 期限を見るスレッド(0 = まだいない)
static THREAD: AtomicU32 = AtomicU32::new(0);

/// 期限が変わった:眠っているスレッドに、期限を見直させる
fn kick() {
    let tid = THREAD.load(Ordering::Relaxed);
    if tid != 0 {
        crate::sched::wake(tid);
    }
}

/// setitimer(ITIMER_REAL) の中身。前の (残り, 間隔) を返す
pub fn set(pid: Pid, value: u64, interval: u64) -> (u64, u64) {
    let old = TIMERS
        .lock()
        .set(pid, crate::time::now_ns(), value, interval);
    kick();
    old
}

/// getitimer(ITIMER_REAL)
pub fn get(pid: Pid) -> (u64, u64) {
    TIMERS.lock().get(pid, crate::time::now_ns())
}

/// timer_create。`realtime` は CLOCK_REALTIME のタイマ
pub fn create(pid: Pid, notify: Notify, value: Option<u64>, realtime: bool) -> Result<u32, Errno> {
    let mut timers = TIMERS.lock();
    let id = timers.create(pid, notify, value)?;
    if let Some(t) = timers.timers.get_mut(&(pid, Id::Posix(id))) {
        t.realtime = realtime;
    }
    Ok(id)
}

/// CLOCK_REALTIME のタイマか
pub fn is_realtime(pid: Pid, id: u32) -> Result<bool, Errno> {
    TIMERS
        .lock()
        .timers
        .get(&(pid, Id::Posix(id)))
        .map(|t| t.realtime)
        .ok_or(Errno::EINVAL)
}

/// timer_settime。`deadline` は起動からの時刻(None なら止める)
pub fn arm(pid: Pid, id: u32, deadline: Option<u64>, interval: u64) -> Result<(u64, u64), Errno> {
    let old = TIMERS
        .lock()
        .arm(pid, id, crate::time::now_ns(), deadline, interval);
    kick();
    old
}

/// timer_gettime
pub fn query(pid: Pid, id: u32) -> Result<(u64, u64), Errno> {
    TIMERS
        .lock()
        .query(pid, Id::Posix(id), crate::time::now_ns())
}

/// タイマのシグナルを受け取った:そのときの取りこぼしの回数を残す
pub fn delivered(pid: Pid, id: u32, overrun: u32) {
    TIMERS.lock().set_overrun(pid, id, overrun);
}

/// timer_getoverrun
pub fn overrun(pid: Pid, id: u32) -> Result<u32, Errno> {
    TIMERS.lock().overrun(pid, id)
}

/// timer_delete
pub fn delete(pid: Pid, id: u32) -> Result<(), Errno> {
    TIMERS.lock().delete(pid, id)
}

/// プロセスが終わったら、タイマも捨てる
pub fn forget(pid: Pid) {
    TIMERS.lock().forget(pid);
}

/// execve したら、POSIX タイマを捨てる
pub fn forget_posix(pid: Pid) {
    TIMERS.lock().forget_posix(pid);
}

/// 期限が来たタイマのシグナルを送る(`run` のスレッドが呼ぶ。テストからも呼べる)
pub fn fire_due() {
    let due = TIMERS.lock().take_due(crate::time::now_ns());
    for f in due {
        let (target, sig) = match f.notify {
            Notify::None => continue,
            Notify::Group(sig) => (None, sig),
            Notify::Thread(tid, sig) => (Some(tid), sig),
        };
        let Id::Posix(id) = f.id else {
            // 区間タイマ:ふつうのシグナル
            let _ = crate::process::PROCESSES.send_group(f.pid, sig);
            continue;
        };
        let info = crate::signal::SigDetail {
            code: crate::signal::SI_TIMER,
            pid: id,
            uid: f.missed,
            value: f.value,
        };
        // まだ受け取られていない前のシグナルがあれば、その取りこぼしに数える(Linux と同じ:
        // 同じタイマのシグナルは 1 つしか保留にならない)
        let _ = crate::process::PROCESSES.send_timer(f.pid, target, sig, info);
    }
}

/// 期限を見るカーネルのスレッド。いちばん早い期限まで眠り、来たらシグナルを送る
pub fn run(_: usize) {
    THREAD.store(crate::sched::current(), Ordering::Relaxed);
    loop {
        fire_due();
        let next = TIMERS.lock().next_deadline().unwrap_or(u64::MAX);
        crate::sched::sleep_until(next);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    fn pids(f: Vec<Fired>) -> Vec<Pid> {
        f.iter().map(|f| f.pid).collect()
    }

    #[test]
    fn a_one_shot_timer_fires_once() {
        let mut t = Timers::new();
        assert_eq!(t.set(1, 0, 100 * MS, 0), (0, 0));
        assert_eq!(t.get(1, 30 * MS), (70 * MS, 0));
        assert!(t.take_due(99 * MS).is_empty());
        assert_eq!(pids(t.take_due(100 * MS)), [1]);
        assert_eq!(t.get(1, 101 * MS), (0, 0), "止まった");
        assert!(t.take_due(1000 * MS).is_empty());
    }

    #[test]
    fn an_interval_timer_repeats_and_catches_up_once() {
        let mut t = Timers::new();
        t.set(2, 0, 50 * MS, 50 * MS);
        assert_eq!(pids(t.take_due(50 * MS)), [2]);
        assert_eq!(t.next_deadline(), Some(100 * MS));
        // 遅れて見たら、取りこぼした分はまとめて 1 回。次は今より後の最初の期限
        assert_eq!(t.take_due(260 * MS)[0].missed, 3);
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
        assert_eq!(pids(t.take_due(15 * MS)), [5]);
        assert_eq!(t.next_deadline(), Some(20 * MS));
    }

    #[test]
    fn posix_timers_are_numbered_per_process_and_start_stopped() {
        let mut t = Timers::new();
        let n = Notify::Group(10);
        assert_eq!(t.create(7, n, None), Ok(0));
        assert_eq!(t.create(7, n, Some(0x77)), Ok(1));
        assert_eq!(t.create(8, n, None), Ok(0));
        assert_eq!(t.query(7, Id::Posix(1), 0), Ok((0, 0)));
        assert!(
            t.take_due(1000 * MS).is_empty(),
            "stopped timers never fire"
        );
        // 区間タイマとは別
        t.set(7, 0, 10 * MS, 0);
        assert_eq!(t.query(7, Id::Posix(0), 0), Ok((0, 0)));
        assert_eq!(t.delete(7, 0), Ok(()));
        assert_eq!(t.delete(7, 0), Err(Errno::EINVAL));
        assert_eq!(t.arm(7, 0, 0, Some(1), 0), Err(Errno::EINVAL));
    }

    #[test]
    fn an_armed_posix_timer_fires_with_its_value_and_stays_after_a_one_shot() {
        let mut t = Timers::new();
        let id = t.create(9, Notify::Thread(11, 34), Some(0x77)).unwrap();
        assert_eq!(t.arm(9, id, 0, Some(30 * MS), 10 * MS), Ok((0, 0)));
        assert_eq!(t.query(9, Id::Posix(id), 5 * MS), Ok((25 * MS, 10 * MS)));
        let fired = t.take_due(55 * MS);
        assert_eq!(
            fired,
            [Fired {
                pid: 9,
                id: Id::Posix(id),
                notify: Notify::Thread(11, 34),
                value: 0x77,
                missed: 2
            }]
        );
        assert_eq!(t.next_deadline(), Some(60 * MS));
        // 1 回だけにすると、期限のあとは止まって残る
        t.arm(9, id, 60 * MS, Some(70 * MS), 0).unwrap();
        assert_eq!(t.take_due(70 * MS).len(), 1);
        assert_eq!(t.query(9, Id::Posix(id), 80 * MS), Ok((0, 0)));
        t.set_overrun(9, id, 5);
        assert_eq!(t.overrun(9, id), Ok(5));
    }

    #[test]
    fn exec_drops_posix_timers_but_keeps_the_interval_timer() {
        let mut t = Timers::new();
        t.set(12, 0, 10 * MS, 0);
        t.create(12, Notify::None, None).unwrap();
        t.forget_posix(12);
        assert_eq!(t.query(12, Id::Posix(0), 0), Err(Errno::EINVAL));
        assert_eq!(t.get(12, 0), (10 * MS, 0));
        t.forget(12);
        assert_eq!(t.get(12, 0), (0, 0));
    }
}
