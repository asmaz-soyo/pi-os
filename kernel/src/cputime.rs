//! タスクごとの CPU 時間:ユーザー空間(EL0)で動いた時間と、カーネルの中で動いた時間。
//!
//! 時計は 4 つの出来事で進む:EL0 から入った(`enter_kernel`)、EL0 へ戻る(`return_to_user`)、
//! CPU を離れた(`switch_out`)、CPU に戻った(`switch_in`)。CPU を離れている間(眠っている、
//! 順番を待っている)は、どちらにも数えない。

/// 1 つのタスクの CPU 時間(ナノ秒)
#[derive(Debug, Clone, Copy)]
pub struct CpuClock {
    user_ns: u64,
    sys_ns: u64,
    /// CPU の上にいるなら、最後に数えた時刻
    since: Option<u64>,
    /// 今ユーザー空間にいるか
    in_user: bool,
}

impl CpuClock {
    /// カーネルの中で、時刻 `now` に CPU の上で始まる
    pub const fn new(now: u64) -> Self {
        Self {
            user_ns: 0,
            sys_ns: 0,
            since: Some(now),
            in_user: false,
        }
    }

    /// まだ CPU の上にいない(作ったばかりで、選ばれるのを待つタスク)
    pub const fn stopped() -> Self {
        Self {
            user_ns: 0,
            sys_ns: 0,
            since: None,
            in_user: false,
        }
    }

    /// `since` から `now` までを、今のモードの時間に足す
    fn settle(&mut self, now: u64) {
        if let Some(since) = self.since {
            let d = now.saturating_sub(since);
            if self.in_user {
                self.user_ns += d;
            } else {
                self.sys_ns += d;
            }
            self.since = Some(now);
        }
    }

    pub fn enter_kernel(&mut self, now: u64) {
        self.settle(now);
        self.in_user = false;
    }

    pub fn return_to_user(&mut self, now: u64) {
        self.settle(now);
        self.in_user = true;
    }

    /// CPU を離れる(眠る、ほかのタスクに譲る)。2 度目は何もしない
    pub fn switch_out(&mut self, now: u64) {
        self.settle(now);
        self.since = None;
    }

    /// CPU に戻る。すでに CPU の上なら何もしない
    pub fn switch_in(&mut self, now: u64) {
        if self.since.is_none() {
            self.since = Some(now);
        }
    }

    /// 時刻 `now` までの (ユーザー, カーネル) のナノ秒
    pub fn times(&self, now: u64) -> (u64, u64) {
        let mut c = *self;
        c.settle(now);
        (c.user_ns, c.sys_ns)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_is_split_between_user_and_kernel() {
        let mut c = CpuClock::new(0); // カーネルの中で作られ、すぐ動く
        c.return_to_user(100); // カーネル 100
        c.enter_kernel(1_100); // ユーザー 1000
        c.return_to_user(1_150); // カーネル 50
        assert_eq!(
            c.times(1_400),
            (1_250, 150),
            "今ユーザーなら、今までの分も入れる"
        );
    }

    #[test]
    fn time_off_the_cpu_is_not_counted() {
        let mut c = CpuClock::new(0);
        c.return_to_user(10);
        c.enter_kernel(110); // read を呼んだ
        c.switch_out(120); // 眠る
        c.switch_in(5_120); // 5000 待って起こされた
        c.return_to_user(5_130);
        assert_eq!(c.times(5_130), (100, 30));
        // 止まっている間に読んでも増えない
        c.enter_kernel(5_200);
        c.switch_out(5_210);
        assert_eq!(c.times(9_000), (170, 40));
    }

    #[test]
    fn a_new_task_counts_from_when_it_first_runs() {
        let mut c = CpuClock::stopped();
        c.switch_in(1_000);
        assert_eq!(c.times(1_300), (0, 300));
    }

    #[test]
    fn switching_out_twice_or_in_twice_counts_once() {
        let mut c = CpuClock::new(0);
        c.switch_out(10);
        c.switch_out(20);
        c.switch_in(30);
        c.switch_in(40);
        assert_eq!(c.times(50), (0, 30));
    }
}
