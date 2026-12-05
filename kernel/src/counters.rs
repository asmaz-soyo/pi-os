//! カーネルの中の出来事の回数と時間(ページフォールト、ディスクの読み書き)。
//!
//! /proc/pios/counters で見る。書くと 0 から数え直す。システムコールの表(p3-01)と同じく、
//! どのコアからでもロックなしで足せるよう、アトミックな数で持つ。

use alloc::format;
use alloc::string::String;
use core::sync::atomic::{AtomicU64, Ordering};

/// 数える出来事
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// 触ったら用意するページを用意した(amount はページ数)
    PageFault,
    /// コピーオンライトのページを写した
    CowFault,
    /// ディスクから読んだ(キャッシュの下、本当のデバイス。amount はセクタ数)
    DiskRead,
    /// ディスクに書いた(amount はセクタ数)
    DiskWrite,
}

impl Event {
    pub const ALL: [Event; 4] = [
        Event::PageFault,
        Event::CowFault,
        Event::DiskRead,
        Event::DiskWrite,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Event::PageFault => "page_fault",
            Event::CowFault => "cow_fault",
            Event::DiskRead => "disk_read",
            Event::DiskWrite => "disk_write",
        }
    }
}

const N: usize = Event::ALL.len();

/// 出来事ごとの (回数, 量, ナノ秒)
pub struct Counters {
    count: [AtomicU64; N],
    amount: [AtomicU64; N],
    ns: [AtomicU64; N],
}

/// カーネル全体の数
pub static COUNTERS: Counters = Counters::new();

impl Counters {
    pub const fn new() -> Self {
        Self {
            count: [const { AtomicU64::new(0) }; N],
            amount: [const { AtomicU64::new(0) }; N],
            ns: [const { AtomicU64::new(0) }; N],
        }
    }

    pub fn record(&self, e: Event, amount: u64, ns: u64) {
        let i = e as usize;
        self.count[i].fetch_add(1, Ordering::Relaxed);
        self.amount[i].fetch_add(amount, Ordering::Relaxed);
        self.ns[i].fetch_add(ns, Ordering::Relaxed);
    }

    pub fn get(&self, e: Event) -> (u64, u64, u64) {
        let i = e as usize;
        (
            self.count[i].load(Ordering::Relaxed),
            self.amount[i].load(Ordering::Relaxed),
            self.ns[i].load(Ordering::Relaxed),
        )
    }

    pub fn reset(&self) {
        for i in 0..N {
            self.count[i].store(0, Ordering::Relaxed);
            self.amount[i].store(0, Ordering::Relaxed);
            self.ns[i].store(0, Ordering::Relaxed);
        }
    }

    /// 1 行に 1 つの出来事:名前、回数、量、合計(マイクロ秒)、平均(マイクロ秒)
    pub fn render(&self) -> String {
        let mut out = String::from("# event count amount total_us avg_us\n");
        for e in Event::ALL {
            let (count, amount, ns) = self.get(e);
            let avg = ns.checked_div(count).unwrap_or(0) / 1_000;
            out += &format!("{} {count} {amount} {} {avg}\n", e.name(), ns / 1_000);
        }
        out
    }
}

impl Default for Counters {
    fn default() -> Self {
        Self::new()
    }
}

/// フォールトの処理 `f` を実行し、成功したら(true を返したら)かかった時間を `e` に足す。
/// トレースにも、アドレス `va` と一緒に残す
pub fn timed(e: Event, va: u64, f: impl FnOnce() -> bool) -> bool {
    let start = crate::time::now_ns();
    let ok = f();
    if ok {
        let ns = crate::time::now_ns().saturating_sub(start);
        COUNTERS.record(e, 1, ns);
        let kind = match e {
            Event::CowFault => crate::trace::Kind::CowFault,
            _ => crate::trace::Kind::PageFault,
        };
        crate::trace::record(kind, va, 0, ns);
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_count_times_amounts_and_reset() {
        let c = Counters::new();
        c.record(Event::DiskRead, 8, 3_000);
        c.record(Event::DiskRead, 1, 1_000);
        c.record(Event::PageFault, 1, 500);
        assert_eq!(c.get(Event::DiskRead), (2, 9, 4_000));
        let text = c.render();
        assert!(
            text.starts_with("# event count amount total_us avg_us\n"),
            "{text}"
        );
        assert!(text.contains("disk_read 2 9 4 2\n"), "{text}");
        assert!(text.contains("page_fault 1 1 0 0\n"), "{text}");
        assert!(
            text.contains("cow_fault 0 0 0 0\n"),
            "起きていなくても行はある:{text}"
        );
        c.reset();
        assert_eq!(c.get(Event::DiskRead), (0, 0, 0));
    }
}
