//! システムコールごとの「呼ばれた回数」と「かかった時間」(`/proc/pios/syscalls`)。
//!
//! Linux の `strace -c` と同じ表を、カーネルの中で数えて作る。数えるのは `dispatch` の 1 か所。
//! 眠って待つシステムコール(read、epoll_wait など)は、待った時間も含む。

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use core::sync::atomic::{AtomicU64, Ordering};

/// 数えるシステムコールの番号の範囲(Linux AArch64 は 0〜460 ほど)
const SLOTS: usize = 512;

/// 番号ごとの回数と合計時間(ナノ秒)。どのコアからも同時に足せるよう、原子的な数で持つ
pub struct Stats {
    calls: [AtomicU64; SLOTS],
    ns: [AtomicU64; SLOTS],
}

impl Default for Stats {
    fn default() -> Self {
        Self::new()
    }
}

/// カーネル全体の統計(dispatch が足す)
pub static STATS: Stats = Stats::new();

impl Stats {
    pub const fn new() -> Self {
        Self {
            calls: [const { AtomicU64::new(0) }; SLOTS],
            ns: [const { AtomicU64::new(0) }; SLOTS],
        }
    }

    /// 番号 `nr` を 1 回、`ns` ナノ秒かかったと記録する
    pub fn record(&self, nr: u64, ns: u64) {
        if let (Some(c), Some(t)) = (self.calls.get(nr as usize), self.ns.get(nr as usize)) {
            c.fetch_add(1, Ordering::Relaxed);
            t.fetch_add(ns, Ordering::Relaxed);
        }
    }

    pub fn calls(&self, nr: u64) -> u64 {
        self.calls
            .get(nr as usize)
            .map_or(0, |c| c.load(Ordering::Relaxed))
    }

    /// 0 から数え直す
    pub fn reset(&self) {
        for (c, t) in self.calls.iter().zip(&self.ns) {
            c.store(0, Ordering::Relaxed);
            t.store(0, Ordering::Relaxed);
        }
    }

    /// 呼ばれたものの (番号, 回数, 合計ナノ秒) を、合計時間の長い順に
    pub fn list(&self) -> Vec<(u64, u64, u64)> {
        let mut v: Vec<_> = (0..SLOTS)
            .map(|nr| {
                let calls = self.calls[nr].load(Ordering::Relaxed);
                (nr as u64, calls, self.ns[nr].load(Ordering::Relaxed))
            })
            .filter(|&(_, calls, _)| calls > 0)
            .collect();
        v.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(&b.0)));
        v
    }

    /// `/proc/pios/syscalls` の中身:名前、回数、合計と平均(マイクロ秒)
    pub fn render(&self) -> String {
        let mut out = String::from("# name calls total_us avg_us\n");
        for (nr, calls, ns) in self.list() {
            let total = ns / 1_000;
            match super::lookup(nr) {
                Some(s) => write!(out, "{}", s.name),
                None => write!(out, "{nr}"),
            }
            .expect("write to String");
            writeln!(out, " {calls} {total} {}", total / calls).expect("write to String");
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_and_time_are_summed_per_syscall() {
        let s = Stats::new();
        s.record(172, 1_500); // getpid
        s.record(172, 2_500);
        s.record(63, 10_000); // read
        let list = s.list();
        // 合計時間の長い順
        assert_eq!(list, [(63, 1, 10_000), (172, 2, 4_000)]);
    }

    #[test]
    fn reset_starts_counting_again() {
        let s = Stats::new();
        s.record(172, 1_000);
        s.reset();
        assert!(s.list().is_empty());
        s.record(63, 2_000);
        assert_eq!(s.list(), [(63, 1, 2_000)]);
    }

    #[test]
    fn the_table_shows_names_calls_and_microseconds() {
        let s = Stats::new();
        s.record(63, 10_000_000);
        s.record(63, 2_000_000);
        s.record(172, 3_000);
        s.record(511, 1_000); // 表にない番号は番号で
        let text = s.render();
        assert_eq!(
            text,
            "# name calls total_us avg_us\n\
             read 2 12000 6000\n\
             getpid 1 3 3\n\
             511 1 1 1\n"
        );
    }
}
