//! 割り込みコントローラのポート。

/// 割り込みコントローラ。割り込み番号の意味はコントローラごとに違う(BSP が決める)。
pub trait IrqController {
    /// 割り込み `irq` を受け付けるようにする。
    fn enable(&mut self, irq: u32);
    /// 保留中の割り込みを1つ取り出す。なければ `None`。
    fn pending(&mut self) -> Option<u32>;
    /// `irq` の処理が終わったことを伝える。
    fn end_of_interrupt(&mut self, irq: u32);
    /// コア `cpu` の口を使えるようにする(そのコアの上で呼ぶ)
    fn init_cpu(&mut self, _cpu: usize) {}
    /// コアごとにある割り込み(タイマなど)のうち、コア `cpu` の分を受け付ける(そのコアの上で呼ぶ)。
    /// GIC はレジスタがコアごとに分かれているので、ふつうの `enable` でよい
    fn enable_for_cpu(&mut self, irq: u32, _cpu: usize) {
        self.enable(irq)
    }
    /// コア `cpu` に保留中の割り込みを 1 つ取り出す(そのコアの上で呼ぶ)
    fn pending_for_cpu(&mut self, _cpu: usize) -> Option<u32> {
        self.pending()
    }
    /// コア `cpu` が受けた `irq` の処理が終わったことを伝える(そのコアの上で呼ぶ)。
    /// コア間割り込みは、終わらせ方がコアごとに違う(送り元の番号を返す、コアのメールボックスを消す)
    fn end_of_interrupt_for_cpu(&mut self, irq: u32, _cpu: usize) {
        self.end_of_interrupt(irq)
    }
}
