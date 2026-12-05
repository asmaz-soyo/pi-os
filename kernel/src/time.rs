//! 時刻とタイマのティック。
//!
//! タイマ割り込みを一定間隔(`hz` 回/秒)で起こし、その回数(ティック)を数える。
//! スケジューラやスリープは、後でこのティックの上に作る。

use crate::percpu::{MAX_CPUS, PerCpu};
use core::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use hal::timer::Timer;

/// タイマはコアごとのレジスタなので、次のティックと目覚ましもコアごとに持つ。
/// ティックの数(時刻のもと)はコア 0 だけが数える
pub struct Clock {
    ticks: AtomicU64,
    interval: AtomicU64,
    hz: AtomicU64,
    /// コアごとの、次のティックの時刻(カウンタの値)
    next_tick: PerCpu<AtomicU64>,
    /// コアごとの、頼まれている一番早い目覚ましの時刻(カウンタの値)。なければ u64::MAX
    alarm: PerCpu<AtomicU64>,
}

impl Clock {
    pub const fn new() -> Self {
        Self {
            ticks: AtomicU64::new(0),
            interval: AtomicU64::new(0),
            hz: AtomicU64::new(0),
            next_tick: PerCpu::new([const { AtomicU64::new(0) }; MAX_CPUS]),
            alarm: PerCpu::new([const { AtomicU64::new(u64::MAX) }; MAX_CPUS]),
        }
    }

    /// 1 秒に `hz` 回のタイマ割り込みを始める(コア 0 で)。
    pub fn start(&self, timer: &mut impl Timer, hz: u64) {
        let interval = timer.frequency() / hz;
        self.interval.store(interval, Ordering::Relaxed);
        self.hz.store(hz, Ordering::Relaxed);
        self.start_this_cpu(timer);
    }

    /// このコアのタイマでも、同じ間隔のティックを始める(コア 1〜3 が `start` のあとで)
    pub fn start_this_cpu(&self, timer: &mut impl Timer) {
        let interval = self.interval.load(Ordering::Relaxed);
        self.next_tick
            .get()
            .store(timer.now() + interval, Ordering::Relaxed);
        self.arm(timer);
    }

    /// タイマ割り込みのたびに呼ぶ。ティックの時刻なら数えて true を返す
    /// (目覚ましのための割り込みなら false)。そして次の割り込みを予約する。
    pub fn tick(&self, timer: &mut impl Timer) -> bool {
        let now = timer.now();
        let interval = self.interval.load(Ordering::Relaxed).max(1);
        let next = self.next_tick.get().load(Ordering::Relaxed);
        let is_tick = now >= next;
        if is_tick {
            if crate::percpu::cpu_id() == 0 {
                self.ticks.fetch_add(1, Ordering::Relaxed);
            }
            // 遅れていたら、今より後の最初のティックに合わせる
            let behind = (now - next) / interval;
            self.next_tick
                .get()
                .store(next + (behind + 1) * interval, Ordering::Relaxed);
        }
        self.arm(timer);
        is_tick
    }

    /// 時刻 `ns`(起動からのナノ秒)に割り込みを起こしてもらう(ティックより早ければ)。
    /// 眠っているタスクを、次のティックを待たずに起こすため。
    pub fn request_wake_ns(&self, timer: &mut impl Timer, ns: u64) {
        let at = (ns as u128 * timer.frequency() as u128 / 1_000_000_000) as u64;
        self.alarm.get().fetch_min(at, Ordering::Relaxed);
        self.arm(timer);
    }

    /// 次のティックと目覚ましの早いほうで、タイマを予約する。
    fn arm(&self, timer: &mut impl Timer) {
        let now = timer.now();
        let mut alarm = self.alarm.get().load(Ordering::Relaxed);
        if alarm <= now {
            // もう過ぎた目覚まし(この割り込みがそれ)は消す
            self.alarm.get().store(u64::MAX, Ordering::Relaxed);
            alarm = u64::MAX;
        }
        let target = self.next_tick.get().load(Ordering::Relaxed).min(alarm);
        timer.set_timeout(target.saturating_sub(now).max(1));
    }

    pub fn ticks(&self) -> u64 {
        self.ticks.load(Ordering::Relaxed)
    }

    pub fn hz(&self) -> u64 {
        self.hz.load(Ordering::Relaxed)
    }
}

impl Default for Clock {
    fn default() -> Self {
        Self::new()
    }
}

/// カーネル全体の時計。
pub static CLOCK: Clock = Clock::new();

/// ティックが `n` 進むまで待つ(割り込みが有効になっていること)。
pub fn wait_ticks(n: u64) {
    let target = CLOCK.ticks() + n;
    while CLOCK.ticks() < target {
        core::hint::spin_loop();
    }
}

/// 起動時の CLOCK_REALTIME の初期値(秒)。RTC がないので、ビルドした時刻を使う。
/// 正しい時刻には clock_settime / settimeofday で合わせる(ntpd や `date -s`)
pub const BOOT_EPOCH: u64 = parse_u64(env!("PIOS_BUILD_EPOCH"));

/// 実時間の時計:実時間 = ずれ + 起動からの時間。合わせるとずれだけが変わり、起動からの時間
/// (CLOCK_MONOTONIC)は変わらない。起動より前の時刻にも合わせられるよう、ずれは符号付き
pub struct RealtimeClock {
    offset: AtomicI64,
}

impl RealtimeClock {
    pub const fn new(offset: u64) -> Self {
        Self {
            offset: AtomicI64::new(offset as i64),
        }
    }

    /// 起動から `boot` たったときの実時間
    pub fn at(&self, boot: u64) -> u64 {
        (self.offset.load(Ordering::Relaxed) + boot as i64).max(0) as u64
    }

    /// 起動から `boot` たった今を、実時間 `real` に合わせる
    pub fn set(&self, real: u64, boot: u64) {
        self.offset
            .store(real as i64 - boot as i64, Ordering::Relaxed);
    }

    /// 実時間 `real` を起動からの時間に直す(期限つきの待ちに使う)。起動より前なら None
    pub fn to_boot(&self, real: u64) -> Option<u64> {
        u64::try_from(real as i64 - self.offset.load(Ordering::Relaxed)).ok()
    }
}

/// CLOCK_REALTIME(ナノ秒)
pub static REALTIME: RealtimeClock = RealtimeClock::new(BOOT_EPOCH * 1_000_000_000);

/// 今の実時間(1970 年からのナノ秒)
pub fn realtime_ns() -> u64 {
    REALTIME.at(now_ns())
}

/// 実時間の期限を、起動からの時間に直す(もう過ぎていれば 0)
pub fn realtime_to_boot(real_ns: u64) -> u64 {
    REALTIME.to_boot(real_ns).unwrap_or(0)
}

/// 実時間を合わせる(clock_settime)
pub fn set_realtime(real_ns: u64) {
    REALTIME.set(real_ns, now_ns());
}

const fn parse_u64(s: &str) -> u64 {
    let b = s.as_bytes();
    let mut v = 0;
    let mut i = 0;
    while i < b.len() {
        v = v * 10 + (b[i] - b'0') as u64;
        i += 1;
    }
    v
}

/// 目覚ましを頼む関数(BSP が登録する。`Clock::request_wake_ns` を本物のタイマで呼ぶ)
static ALARM: spin::Once<fn(u64)> = spin::Once::new();

pub fn set_alarm(f: fn(u64)) {
    ALARM.call_once(|| f);
}

/// 時刻 `ns`(起動からのナノ秒)にタイマ割り込みを起こしてもらう。登録がなければ何もしない
/// (次のティックで気づく)。
pub fn wake_at(ns: u64) {
    if let Some(f) = ALARM.get() {
        f(ns);
    }
}

/// 高い分解能のカウンタ(BSP が登録する)。読む関数と周波数。
static COUNTER: spin::Once<(fn() -> u64, u64)> = spin::Once::new();

/// カウンタを登録する。
pub fn set_counter(read: fn() -> u64, frequency: u64) {
    COUNTER.call_once(|| (read, frequency));
}

/// 起動してからの時間(ナノ秒)。カウンタがなければティックから求める。
pub fn now_ns() -> u64 {
    match COUNTER.get() {
        Some(&(read, freq)) if freq > 0 => {
            let t = read() as u128;
            (t * 1_000_000_000 / freq as u128) as u64
        }
        _ => {
            let hz = CLOCK.hz().max(1);
            CLOCK.ticks() * (1_000_000_000 / hz)
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_realtime_clock_can_be_set_and_keeps_running() {
        // 実時間 = ずれ + 起動からの時間。合わせると、ずれが変わる(起動からの時間は変わらない)
        let clock = RealtimeClock::new(1_000);
        assert_eq!(clock.at(5), 1_005);
        clock.set(2_000_000, 5);
        assert_eq!(clock.at(5), 2_000_000);
        assert_eq!(clock.at(10), 2_000_005, "合わせたあとも進む");
        // 実時間の期限を、起動からの時間に直す(期限つきの待ち)
        assert_eq!(clock.to_boot(2_000_015), Some(20));
        assert_eq!(clock.to_boot(1_000), None, "起動より前");
        // 起動したときより前の時刻(1970 年の近く)にも合わせられる
        clock.set(3, 10);
        assert_eq!(clock.at(10), 3);
        assert_eq!(clock.at(13), 6);
    }

    use super::*;
    use hal::timer::Timer;
    use std::vec::Vec;

    #[derive(Default)]
    struct FakeTimer {
        timeouts: Vec<u64>,
        now: u64,
    }

    impl Timer for FakeTimer {
        fn frequency(&self) -> u64 {
            62_500_000
        }
        fn now(&self) -> u64 {
            self.now
        }
        fn set_timeout(&mut self, ticks: u64) {
            self.timeouts.push(ticks);
        }
    }

    #[test]
    fn start_arms_the_timer_for_one_tick_interval() {
        let clock = Clock::new();
        let mut timer = FakeTimer::default();
        clock.start(&mut timer, 100);
        assert_eq!(timer.timeouts, [625_000]);
        assert_eq!(clock.hz(), 100);
    }

    #[test]
    fn each_core_keeps_its_own_tick_and_alarm_but_only_core_0_counts_time() {
        // タイマはコアごとのレジスタ。コア 1 のティックや目覚ましはコア 1 のタイマに予約し、
        // 時刻(ティックの数)はコア 0 だけが進める
        let clock = Clock::new();
        let mut t0 = FakeTimer::default();
        let mut t1 = FakeTimer::default();
        clock.start(&mut t0, 100);
        crate::percpu::set_test_cpu(1);
        clock.start_this_cpu(&mut t1);
        assert_eq!(t1.timeouts, [625_000]);
        t1.now = 625_000;
        assert!(clock.tick(&mut t1), "コア 1 のティック");
        assert_eq!(clock.ticks(), 0, "でも時刻は進めない");
        t1.now = 700_000;
        clock.request_wake_ns(&mut t1, 12_000_000); // 750_000
        assert_eq!(t1.timeouts.last(), Some(&50_000));
        crate::percpu::set_test_cpu(0);
        t0.now = 625_000;
        assert!(clock.tick(&mut t0));
        assert_eq!(clock.ticks(), 1);
        assert_eq!(
            t0.timeouts.last(),
            Some(&625_000),
            "コア 1 の目覚ましはコア 0 に関係ない"
        );
    }

    #[test]
    fn tick_counts_and_rearms() {
        let clock = Clock::new();
        let mut timer = FakeTimer::default();
        clock.start(&mut timer, 100);
        timer.now = 625_000;
        assert!(clock.tick(&mut timer));
        timer.now = 1_250_000;
        assert!(clock.tick(&mut timer));
        assert_eq!(clock.ticks(), 2);
        assert_eq!(timer.timeouts, [625_000, 625_000, 625_000]);
    }

    #[test]
    fn an_alarm_before_the_next_tick_fires_early() {
        let clock = Clock::new();
        let mut timer = FakeTimer::default();
        clock.start(&mut timer, 100);
        // 1ms 後(62_500 カウント)に起こしてほしい
        clock.request_wake_ns(&mut timer, 1_000_000);
        assert_eq!(timer.timeouts.last(), Some(&62_500));
        // その割り込みはティックではない。次はふつうのティックまで
        timer.now = 62_500;
        assert!(!clock.tick(&mut timer));
        assert_eq!(clock.ticks(), 0);
        assert_eq!(timer.timeouts.last(), Some(&562_500));
    }

    #[test]
    fn an_alarm_after_the_next_tick_waits_for_the_tick() {
        let clock = Clock::new();
        let mut timer = FakeTimer::default();
        clock.start(&mut timer, 100);
        clock.request_wake_ns(&mut timer, 50_000_000);
        assert_eq!(timer.timeouts.last(), Some(&625_000));
        // ティックが来たあとに、残りの時間で起こす
        timer.now = 625_000;
        assert!(clock.tick(&mut timer));
        assert_eq!(timer.timeouts.last(), Some(&625_000));
        timer.now = 3_125_000 - 100;
        clock.tick(&mut timer);
        assert_eq!(timer.timeouts.last(), Some(&100));
    }
}
