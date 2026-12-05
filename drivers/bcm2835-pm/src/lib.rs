//! BCM2835 の電源管理ブロック(PM)のウォッチドッグ。Raspberry Pi の再起動に使う。
//!
//! ウォッチドッグは、決めた時間のうちに「まだ生きている」と書かれないとチップをリセットする仕掛け。
//! 再起動では、わざと短い時間を書いて放っておく(Linux の bcm2835_wdt と同じ)。
#![no_std]

use hal::mmio::Mmio;

/// リセットの制御
pub const RSTC: usize = 0x1c;
/// ウォッチドッグの残り時間(1 tick = 約 16µs)
pub const WDOG: usize = 0x24;
/// PM のレジスタに書くときに、上位 8 ビットに付ける合言葉
pub const PASSWORD: u32 = 0x5a00_0000;
/// RSTC の「ウォッチドッグが切れたら何をするか」の欄
pub const RSTC_WRCFG_MASK: u32 = 0x30;
/// 全部をリセットする
pub const RSTC_WRCFG_FULL_RESET: u32 = 0x20;

/// `ticks` 後にチップ全体をリセットするよう、ウォッチドッグを仕掛ける
pub fn restart_after<M: Mmio>(pm: &mut M, ticks: u32) {
    pm.write(WDOG, PASSWORD | (ticks & 0xfffff));
    let rstc = pm.read(RSTC) & !RSTC_WRCFG_MASK;
    pm.write(RSTC, PASSWORD | rstc | RSTC_WRCFG_FULL_RESET);
}

#[cfg(test)]
mod tests {
    use super::*;
    use hal::mock::FakeMmio;

    #[test]
    fn restart_arms_the_watchdog_for_a_full_reset() {
        let mut pm = FakeMmio::new();
        pm.queue_reads(RSTC, &[0x0000_0031]);
        restart_after(&mut pm, 10);
        assert_eq!(
            pm.writes(),
            [
                (WDOG, PASSWORD | 10),
                // ほかのビットは残し、切れたときの動きだけを「全部リセット」にする
                (RSTC, PASSWORD | 0x01 | RSTC_WRCFG_FULL_RESET),
            ]
        );
    }
}
