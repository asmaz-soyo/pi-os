//! 割り込みの振り分け。割り込み番号ごとにハンドラを登録しておき、届いたら呼ぶ。

use crate::Errno;
use crate::percpu::MAX_CPUS;
use crate::sync::SpinLock;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};
use hal::irq::IrqController;

/// 登録できる割り込み番号の上限。
pub const MAX_IRQS: usize = 128;

/// 割り込みハンドラ。割り込みが禁止された状態で呼ばれるので、短く済ませること。
pub type Handler = fn();

pub struct IrqTable {
    /// 番号ごとのハンドラと名前(`/proc/interrupts` に出す)
    handlers: SpinLock<[Option<(Handler, &'static str)>; MAX_IRQS]>,
    /// 番号ごと、コアごとの、届いた回数
    counts: [[AtomicUsize; MAX_CPUS]; MAX_IRQS],
    unhandled: AtomicUsize,
}

impl IrqTable {
    pub const fn new() -> Self {
        Self {
            handlers: SpinLock::new([None; MAX_IRQS]),
            counts: [const { [const { AtomicUsize::new(0) }; MAX_CPUS] }; MAX_IRQS],
            unhandled: AtomicUsize::new(0),
        }
    }

    // 表のロックは dispatch(割り込みの中)も取るので、ほかの使い手は割り込みを止めて取る

    pub fn register(&self, irq: u32, name: &'static str, handler: Handler) -> Result<(), Errno> {
        let mut handlers = self.handlers.lock_irqsave();
        let slot = handlers.get_mut(irq as usize).ok_or(Errno::EINVAL)?;
        *slot = Some((handler, name));
        Ok(())
    }

    /// 登録した割り込みの(番号, 名前, コアごとの届いた回数)。番号の順
    pub fn counts(&self) -> Vec<(u32, &'static str, [usize; MAX_CPUS])> {
        let handlers = self.handlers.lock_irqsave();
        handlers
            .iter()
            .enumerate()
            .filter_map(|(irq, h)| {
                let (_, name) = (*h)?;
                let per_cpu =
                    core::array::from_fn(|cpu| self.counts[irq][cpu].load(Ordering::Relaxed));
                Some((irq as u32, name, per_cpu))
            })
            .collect()
    }

    /// 保留中の割り込みがなくなるまで、ハンドラを呼んで終了を伝える。
    pub fn dispatch(&self, intc: &mut impl IrqController) {
        crate::sync::irq_enter();
        self.dispatch_pending(intc);
        crate::sync::irq_exit();
    }

    fn dispatch_pending(&self, intc: &mut impl IrqController) {
        let cpu = crate::percpu::cpu_id();
        while let Some(irq) = intc.pending_for_cpu(cpu) {
            // ハンドラを呼ぶ前にロックを離す(ハンドラが登録を変えても固まらない)
            let handler = self.handlers.lock().get(irq as usize).copied().flatten();
            match handler {
                Some((handler, _)) => {
                    self.counts[irq as usize][cpu].fetch_add(1, Ordering::Relaxed);
                    crate::trace::record(crate::trace::Kind::Irq, irq as u64, 0, 0);
                    handler()
                }
                None => {
                    self.unhandled.fetch_add(1, Ordering::Relaxed);
                }
            }
            intc.end_of_interrupt_for_cpu(irq, cpu);
        }
    }

    /// ハンドラが登録されていなかった割り込みの数。
    pub fn unhandled(&self) -> usize {
        self.unhandled.load(Ordering::Relaxed)
    }
}

impl Default for IrqTable {
    fn default() -> Self {
        Self::new()
    }
}

/// カーネル全体の割り込み表。
pub static IRQS: IrqTable = IrqTable::new();

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::{AtomicUsize, Ordering};
    use hal::irq::IrqController;
    use std::vec::Vec;

    #[derive(Default)]
    struct FakeIntc {
        queue: Vec<u32>,
        eoi: Vec<u32>,
        /// pending_for_cpu で聞かれたコア
        asked_for: Vec<usize>,
    }

    impl IrqController for FakeIntc {
        fn enable(&mut self, _irq: u32) {}
        fn pending(&mut self) -> Option<u32> {
            if self.queue.is_empty() {
                None
            } else {
                Some(self.queue.remove(0))
            }
        }
        fn end_of_interrupt(&mut self, irq: u32) {
            self.eoi.push(irq);
        }
        fn pending_for_cpu(&mut self, cpu: usize) -> Option<u32> {
            self.asked_for.push(cpu);
            self.pending()
        }
    }

    static A: AtomicUsize = AtomicUsize::new(0);
    static B: AtomicUsize = AtomicUsize::new(0);
    fn handler_a() {
        A.fetch_add(1, Ordering::SeqCst);
    }
    fn handler_b() {
        B.fetch_add(1, Ordering::SeqCst);
    }

    #[test]
    fn dispatch_calls_handlers_for_all_pending_irqs_and_acknowledges_them() {
        let table = IrqTable::new();
        table.register(30, "a", handler_a).unwrap();
        table.register(31, "b", handler_b).unwrap();
        let mut intc = FakeIntc {
            queue: std::vec![30, 31, 30],
            ..Default::default()
        };
        let (a0, b0) = (A.load(Ordering::SeqCst), B.load(Ordering::SeqCst));
        table.dispatch(&mut intc);
        assert_eq!(A.load(Ordering::SeqCst) - a0, 2);
        assert_eq!(B.load(Ordering::SeqCst) - b0, 1);
        assert_eq!(intc.eoi, [30, 31, 30]);
    }

    #[test]
    fn unregistered_irq_is_counted_and_acknowledged() {
        let table = IrqTable::new();
        let mut intc = FakeIntc {
            queue: std::vec![7],
            ..Default::default()
        };
        table.dispatch(&mut intc);
        assert_eq!(table.unhandled(), 1);
        assert_eq!(intc.eoi, [7]);
    }

    #[test]
    fn register_rejects_out_of_range_irq() {
        let table = IrqTable::new();
        assert_eq!(
            table.register(MAX_IRQS as u32, "a", handler_a),
            Err(crate::Errno::EINVAL)
        );
    }

    #[test]
    fn each_irq_counts_how_often_it_came_and_keeps_its_name() {
        let table = IrqTable::new();
        // A と B を数えるテストと並んで動くので、ここでは何もしないハンドラを使う
        fn nothing() {}
        table.register(3, "timer", nothing).unwrap();
        table.register(5, "virtio-net", nothing).unwrap();
        let mut intc = FakeIntc {
            queue: std::vec![5, 3, 5],
            ..Default::default()
        };
        table.dispatch(&mut intc);
        // 登録したものだけ、番号の順に(番号, 名前, 回数)
        assert_eq!(
            table.counts(),
            [(3, "timer", [1, 0, 0, 0]), (5, "virtio-net", [2, 0, 0, 0])]
        );
    }

    #[test]
    fn interrupts_are_counted_per_cpu() {
        // タイマのようにコアごとに来る割り込みは、受けたコアの列に数える。
        // 保留中の割り込みも、受けたコアの分を聞く
        fn nothing() {}
        let table = IrqTable::new();
        table.register(30, "timer", nothing).unwrap();
        let mut intc = FakeIntc {
            queue: std::vec![30],
            ..Default::default()
        };
        crate::percpu::set_test_cpu(2);
        table.dispatch(&mut intc);
        crate::percpu::set_test_cpu(0);
        assert_eq!(table.counts(), [(30, "timer", [0, 0, 1, 0])]);
        assert_eq!(intc.asked_for, [2, 2], "2 回目で、もうないと分かる");
    }

    std::thread_local! {
        static SAW_IN_IRQ: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
    }

    #[test]
    fn handlers_run_inside_interrupt_context() {
        fn record() {
            SAW_IN_IRQ.with(|c| c.set(crate::sync::in_irq()));
        }
        let table = IrqTable::new();
        table.register(9, "rec", record).unwrap();
        let mut intc = FakeIntc {
            queue: std::vec![9],
            ..Default::default()
        };
        table.dispatch(&mut intc);
        assert!(SAW_IN_IRQ.with(|c| c.get()));
        assert!(!crate::sync::in_irq());
    }

    #[test]
    fn the_table_can_be_read_and_changed_with_interrupts_enabled() {
        // dispatch は割り込みの中で動く。ほかの使い手(/proc/interrupts、登録)が割り込みを
        // 許したまま表のロックを取ると、そこへ来た割り込みの dispatch が待ち続けて固まる
        fn nothing() {}
        let table = IrqTable::new();
        table.register(4, "x", nothing).unwrap();
        let mut intc = FakeIntc {
            queue: std::vec![4],
            ..Default::default()
        };
        table.dispatch(&mut intc);
        crate::sync::test_irq::set_enabled(true);
        assert_eq!(table.counts(), [(4, "x", [1, 0, 0, 0])]);
        table.register(6, "y", nothing).unwrap();
        crate::sync::test_irq::set_enabled(false);
    }
}
