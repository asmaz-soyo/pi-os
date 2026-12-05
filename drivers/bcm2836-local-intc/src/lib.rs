//! BCM2836/2837 のコアローカル割り込みコントローラ(Raspberry Pi 2/3)。
//!
//! Pi 3 には GIC がない。ARM Generic Timer の割り込みは、`0x4000_0000` にある
//! 「ローカルペリフェラル」がコアごとに受けて CPU に IRQ として渡す。
//! 割り込み番号は、`CORE0_IRQ_SOURCE` のビット番号をそのまま使う。
#![no_std]

use hal::irq::IrqController;
use hal::mmio::Mmio;

/// コア0のタイマ割り込みの制御(どのタイマの割り込みを IRQ にするか)
pub const CORE0_TIMER_INT_CTRL: usize = 0x40;
/// コア0の IRQ の要因(読み出し専用)
pub const CORE0_IRQ_SOURCE: usize = 0x60;

/// 非セキュアの物理タイマ(CNTP、EL1 から使うタイマ)
pub const CNTPNSIRQ: u32 = 1;

/// コア0のメールボックスの割り込みの制御(ビット 0〜3 = メールボックス 0〜3)
pub const CORE0_MBOX_INT_CTRL: usize = 0x50;
/// コア0のメールボックス 0 を立てる(1 を書いたビットが立つ。コアごとに 0x10 ずつ)
pub const CORE0_MBOX0_SET: usize = 0x80;
/// コア0のメールボックス 0 を読む・消す(1 を書いたビットが消える。コアごとに 0x10 ずつ)
pub const CORE0_MBOX0_RDCLR: usize = 0xc0;
/// メールボックス 0 の割り込み(要因のビット 4)。コア間割り込みに使う
pub const MAILBOX0_IRQ: u32 = 4;

/// コア `cpu` のメールボックス 0 を立てる(コア間割り込み)。レジスタへの 1 回の書き込みなので、
/// 割り込みコントローラのロックの外から(割り込みのハンドラの中からも)呼べる
pub fn send_mailbox(regs: &mut impl Mmio, cpu: usize) {
    regs.write(CORE0_MBOX0_SET + 0x10 * cpu, 1);
}

pub struct LocalIntc<M: Mmio> {
    regs: M,
    enabled: u32,
}

impl<M: Mmio> LocalIntc<M> {
    pub const fn new(regs: M) -> Self {
        Self { regs, enabled: 0 }
    }

    pub fn regs(&self) -> &M {
        &self.regs
    }

    pub fn regs_mut(&mut self) -> &mut M {
        &mut self.regs
    }
}

impl<M: Mmio> IrqController for LocalIntc<M> {
    /// 今はタイマの割り込み(ビット 0〜3)だけに対応する。
    fn enable(&mut self, irq: u32) {
        self.enabled |= 1 << irq;
        self.regs.write(CORE0_TIMER_INT_CTRL, self.enabled & 0xf);
    }

    fn pending(&mut self) -> Option<u32> {
        let source = self.regs.read(CORE0_IRQ_SOURCE) & self.enabled;
        (source != 0).then(|| source.trailing_zeros())
    }

    /// タイマの割り込みは、タイマ側を再設定すると下がるので、ここでは何もしない。
    fn end_of_interrupt(&mut self, _irq: u32) {}

    /// コア `cpu` のタイマかメールボックス 0 の割り込みを IRQ にする
    /// (制御のレジスタはコアごとに 4 バイトずつ)
    fn enable_for_cpu(&mut self, irq: u32, cpu: usize) {
        self.enabled |= 1 << irq;
        if irq == MAILBOX0_IRQ {
            self.regs.write(CORE0_MBOX_INT_CTRL + 4 * cpu, 1);
        } else {
            self.regs
                .write(CORE0_TIMER_INT_CTRL + 4 * cpu, self.enabled & 0xf);
        }
    }

    /// メールボックスは、消すまで割り込みが立ち続ける
    fn end_of_interrupt_for_cpu(&mut self, irq: u32, cpu: usize) {
        if irq == MAILBOX0_IRQ {
            self.regs.write(CORE0_MBOX0_RDCLR + 0x10 * cpu, 0xffff_ffff);
        }
    }

    fn pending_for_cpu(&mut self, cpu: usize) -> Option<u32> {
        let source = self.regs.read(CORE0_IRQ_SOURCE + 4 * cpu) & self.enabled;
        (source != 0).then(|| source.trailing_zeros())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hal::irq::IrqController;
    use hal::mock::FakeMmio;

    #[test]
    fn enable_cntpns_routes_the_physical_timer_of_core0() {
        let mut intc = LocalIntc::new(FakeMmio::new());
        intc.enable(CNTPNSIRQ);
        assert_eq!(
            intc.regs().writes(),
            [(CORE0_TIMER_INT_CTRL, 1 << CNTPNSIRQ)]
        );
    }

    #[test]
    fn pending_returns_enabled_sources_only() {
        let mut intc = LocalIntc::new(FakeMmio::new());
        intc.enable(CNTPNSIRQ);
        // 0b10 = CNTPNSIRQ、0b1000_0000 = 有効にしていない別の要因
        intc.regs_mut()
            .queue_reads(CORE0_IRQ_SOURCE, &[0b1000_0010, 0b1000_0000, 0]);
        assert_eq!(intc.pending(), Some(CNTPNSIRQ));
        assert_eq!(intc.pending(), None);
        assert_eq!(intc.pending(), None);
    }

    #[test]
    fn each_core_has_its_own_timer_control_and_source_registers() {
        // コア n の制御は 0x40 + 4n、要因は 0x60 + 4n
        let mut intc = LocalIntc::new(FakeMmio::new());
        intc.enable_for_cpu(CNTPNSIRQ, 2);
        assert_eq!(intc.regs().writes(), [(0x48, 1 << CNTPNSIRQ)]);
        intc.regs_mut().queue_reads(0x68, &[0b10]);
        assert_eq!(intc.pending_for_cpu(2), Some(CNTPNSIRQ));
    }

    #[test]
    fn end_of_interrupt_needs_no_register_access() {
        let mut intc = LocalIntc::new(FakeMmio::new());
        intc.end_of_interrupt(CNTPNSIRQ);
        assert!(intc.regs().writes().is_empty());
    }

    #[test]
    fn mailbox_0_of_a_core_is_the_interrupt_between_cores() {
        let mut intc = LocalIntc::new(FakeMmio::new());
        // コア n のメールボックスの割り込みの制御は 0x50 + 4n(ビット 0 = メールボックス 0)
        intc.enable_for_cpu(MAILBOX0_IRQ, 2);
        assert_eq!(intc.regs().writes(), [(0x58, 1)]);
        // 要因のビット 4
        intc.regs_mut().queue_reads(0x68, &[1 << 4]);
        assert_eq!(intc.pending_for_cpu(2), Some(MAILBOX0_IRQ));
        // 終わったら、コア n のメールボックス 0 を消す(0xc0 + 0x10n に 1 を書いたビットが消える)
        intc.end_of_interrupt_for_cpu(MAILBOX0_IRQ, 2);
        assert_eq!(intc.regs().writes()[1], (0xe0, 0xffff_ffff));
    }

    #[test]
    fn a_mailbox_is_sent_by_setting_a_bit_of_the_target_core() {
        let mut regs = FakeMmio::new();
        send_mailbox(&mut regs, 3);
        // コア n のメールボックス 0 を立てるのは 0x80 + 0x10n
        assert_eq!(regs.writes(), [(0xb0, 1)]);
    }
}
