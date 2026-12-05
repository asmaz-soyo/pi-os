//! ARM GICv2(Generic Interrupt Controller)のドライバ。QEMU `virt` の割り込みコントローラ。
//!
//! GIC は2つの部分に分かれている:
//! - ディストリビュータ(GICD):どの割り込みを有効にし、どのコアへ送るかを決める(全コアで共有)
//! - CPU インターフェース(GICC):コアごとに、届いた割り込みの番号を読み、処理の終わりを伝える
#![no_std]

use hal::irq::IrqController;
use hal::mmio::Mmio;

// ディストリビュータのレジスタ
pub const GICD_CTLR: usize = 0x000;
/// 32 個ずつ、1 を書いたビットの割り込みを有効にする
pub const GICD_ISENABLER: usize = 0x100;
/// 1 バイトずつ、割り込みを届ける CPU(ビット 0 = CPU0)。32 番以上(SPI)で設定が要る
pub const GICD_ITARGETSR: usize = 0x800;
/// ソフトウェアが出す割り込み(SGI、0〜15 番)を送る。ビット 16〜23 が届け先のコア
pub const GICD_SGIR: usize = 0xf00;

// CPU インターフェースのレジスタ
pub const GICC_CTLR: usize = 0x000;
/// この優先度より高い(値が小さい)割り込みだけを通す
pub const GICC_PMR: usize = 0x004;
/// 読むと、届いた割り込みの番号が返る(読んだ時点で「処理中」になる)
pub const GICC_IAR: usize = 0x00c;
/// 処理が終わった割り込みの番号を書く
pub const GICC_EOIR: usize = 0x010;

/// 「保留中の割り込みはない」を表す番号
pub const SPURIOUS: u32 = 1023;

/// コア `cpu` に SGI `sgi` を送る(コア間割り込み)。レジスタへの 1 回の書き込みなので、
/// 割り込みコントローラのロックの外から(割り込みのハンドラの中からも)呼べる
pub fn send_sgi(gicd: &mut impl Mmio, sgi: u32, cpu: usize) {
    gicd.write(GICD_SGIR, (1 << (16 + cpu)) | (sgi & 0xf));
}

/// 扱えるコアの数(GICv2 は 8 まで)
const MAX_CPUS: usize = 8;

pub struct GicV2<M: Mmio> {
    gicd: M,
    gicc: M,
    /// コアごとの、処理中の割り込みの IAR の値そのまま(SGI は送り元のコアの番号を含む)
    active: [u32; MAX_CPUS],
}

impl<M: Mmio> GicV2<M> {
    pub const fn new(gicd: M, gicc: M) -> Self {
        Self {
            gicd,
            gicc,
            active: [SPURIOUS; MAX_CPUS],
        }
    }

    pub fn init(&mut self) {
        self.gicd.write(GICD_CTLR, 0);
        self.gicc.write(GICC_PMR, 0xff); // すべての優先度を通す
        self.gicc.write(GICC_CTLR, 1);
        self.gicd.write(GICD_CTLR, 1);
    }

    pub fn distributor(&self) -> &M {
        &self.gicd
    }

    pub fn cpu_interface(&self) -> &M {
        &self.gicc
    }

    pub fn cpu_interface_mut(&mut self) -> &mut M {
        &mut self.gicc
    }
}

impl<M: Mmio> IrqController for GicV2<M> {
    fn enable(&mut self, irq: u32) {
        if irq >= 32 {
            // SPI は届け先を決めないとどの CPU にも届かない。CPU0 にする
            let reg = GICD_ITARGETSR + (irq / 4) as usize * 4;
            let shift = (irq % 4) * 8;
            let value = self.gicd.read(reg) & !(0xff << shift);
            self.gicd.write(reg, value | (1 << shift));
        }
        let reg = GICD_ISENABLER + (irq / 32) as usize * 4;
        self.gicd.write(reg, 1 << (irq % 32));
    }

    fn pending(&mut self) -> Option<u32> {
        let id = self.gicc.read(GICC_IAR) & 0x3ff;
        (id != SPURIOUS).then_some(id)
    }

    /// このコアの CPU インターフェースを開く(レジスタはコアごと。そのコアの上で呼ぶ)
    fn init_cpu(&mut self, _cpu: usize) {
        self.gicc.write(GICC_PMR, 0xff);
        self.gicc.write(GICC_CTLR, 1);
    }

    fn end_of_interrupt(&mut self, irq: u32) {
        self.gicc.write(GICC_EOIR, irq);
    }

    fn pending_for_cpu(&mut self, cpu: usize) -> Option<u32> {
        let iar = self.gicc.read(GICC_IAR);
        let id = iar & 0x3ff;
        if id == SPURIOUS {
            return None;
        }
        self.active[cpu] = iar;
        Some(id)
    }

    /// SGI の IAR には送り元のコアの番号が入っている。EOIR には、読んだ値をそのまま書く
    fn end_of_interrupt_for_cpu(&mut self, irq: u32, cpu: usize) {
        let iar = core::mem::replace(&mut self.active[cpu], SPURIOUS);
        let value = if iar & 0x3ff == irq { iar } else { irq };
        self.gicc.write(GICC_EOIR, value);
    }
}

/// デバイスツリーの `interrupts`(GIC の書き方:種類、番号、フラグの 3 つの数)を、GIC の
/// 割り込み番号にする。種類 0 は SPI(32 から)、1 は PPI(16 から)
pub fn irq_from_devicetree(cells: &[u32]) -> Option<u32> {
    const SPI: u32 = 0;
    const PPI: u32 = 1;
    match cells {
        [SPI, n, _, ..] => Some(32 + n),
        [PPI, n, _, ..] => Some(16 + n),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hal::irq::IrqController;
    use hal::mock::FakeMmio;

    #[test]
    fn device_tree_interrupts_become_gic_numbers() {
        // デバイスツリーの GIC の割り込みは 3 つの数:種類(0 = SPI、1 = PPI)、番号、フラグ。
        // GIC の番号では、SPI は 32 から、PPI は 16 から
        assert_eq!(
            irq_from_devicetree(&[0, 16, 1]),
            Some(48),
            "virtio-mmio の枠 0"
        );
        assert_eq!(
            irq_from_devicetree(&[1, 14, 0xf04]),
            Some(30),
            "タイマ(PPI 14)"
        );
        assert_eq!(irq_from_devicetree(&[2, 1, 4]), None, "知らない種類");
        assert_eq!(irq_from_devicetree(&[0, 1]), None, "数が足りない");
    }

    fn gic() -> GicV2<FakeMmio> {
        GicV2::new(FakeMmio::new(), FakeMmio::new())
    }

    #[test]
    fn init_enables_distributor_and_cpu_interface() {
        let mut gic = gic();
        gic.init();
        assert_eq!(gic.distributor().writes(), [(GICD_CTLR, 0), (GICD_CTLR, 1)]);
        assert_eq!(
            gic.cpu_interface().writes(),
            [(GICC_PMR, 0xff), (GICC_CTLR, 1)]
        );
    }

    #[test]
    fn init_cpu_opens_only_the_cpu_interface_of_that_core() {
        // CPU インターフェースのレジスタはコアごとに分かれている(同じ番地でも、
        // 読み書きしたコアのものになる)。配り手(distributor)は全体で 1 つなので触らない
        let mut gic = gic();
        gic.init_cpu(1);
        assert!(gic.distributor().writes().is_empty());
        assert_eq!(
            gic.cpu_interface().writes(),
            [(GICC_PMR, 0xff), (GICC_CTLR, 1)]
        );
    }

    #[test]
    fn enable_sets_the_bit_in_the_right_isenabler_register() {
        let mut gic = gic();
        gic.enable(30);
        assert_eq!(gic.distributor().writes(), [(GICD_ISENABLER, 1 << 30)]);
    }

    #[test]
    fn shared_interrupts_are_also_routed_to_cpu0() {
        let mut gic = gic();
        gic.enable(39);
        assert_eq!(
            gic.distributor().writes(),
            [(GICD_ITARGETSR + 36, 1 << 24), (GICD_ISENABLER + 4, 1 << 7)]
        );
    }

    #[test]
    fn pending_reads_the_interrupt_id_from_iar() {
        let mut gic = gic();
        gic.cpu_interface_mut()
            .queue_reads(GICC_IAR, &[30, SPURIOUS]);
        assert_eq!(gic.pending(), Some(30));
        assert_eq!(gic.pending(), None);
    }

    #[test]
    fn end_of_interrupt_writes_eoir() {
        let mut gic = gic();
        gic.end_of_interrupt(30);
        assert_eq!(gic.cpu_interface().writes(), [(GICC_EOIR, 30)]);
    }

    #[test]
    fn an_sgi_is_sent_to_one_core_through_sgir() {
        // 届け先のコアはビット 16 + n、SGI の番号は下の 4 ビット
        let mut gicd = FakeMmio::new();
        send_sgi(&mut gicd, 0, 2);
        assert_eq!(gicd.writes(), [(GICD_SGIR, 1 << 18)]);
    }

    #[test]
    fn the_end_of_an_sgi_writes_back_the_whole_iar_value() {
        // SGI の IAR には送り元のコアの番号(ビット 10〜12)が入る。EOIR にはそれも含めて書く
        let mut gic = gic();
        let from_cpu3 = 3 << 10; // SGI 0 番、送り元はコア 3
        gic.cpu_interface_mut().queue_reads(GICC_IAR, &[from_cpu3]);
        assert_eq!(gic.pending_for_cpu(1), Some(0));
        gic.end_of_interrupt_for_cpu(0, 1);
        assert_eq!(gic.cpu_interface().writes(), [(GICC_EOIR, from_cpu3)]);
    }
}
