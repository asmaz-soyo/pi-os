//! BCM2835 のハードウェア乱数(RNG。Pi 3B の BCM2837 にもある。QEMU の raspi3b も持つ)。
//!
//! 熱雑音から乱数を作り、32 ビットずつ FIFO にためる。STATUS の上位 8 ビットが「たまっている数」。
#![no_std]

use hal::mmio::Mmio;

/// 制御(ビット 0 = 動かす)
pub const CTRL: usize = 0x0;
/// 状態(上位 8 ビット = FIFO にたまっている 32 ビットの数、下位 = 捨てる初めの数)
pub const STATUS: usize = 0x4;
/// 乱数(読むたびに FIFO から 1 つ出る)
pub const DATA: usize = 0x8;
/// 動かし始めに捨てる数(作り始めの乱数は質が悪い。Linux の bcm2835-rng と同じ値)
pub const WARMUP_COUNT: u32 = 0x40000;
pub const CTRL_RBGEN: u32 = 1;

/// 待つ回数の上限(FIFO にたまるのを待ちきれなければ、そこまでで返す)
const SPINS: usize = 100_000;

/// 動かし始める
pub fn init<M: Mmio>(regs: &mut M) {
    regs.write(STATUS, WARMUP_COUNT);
    regs.write(CTRL, CTRL_RBGEN);
}

/// `buf` を乱数で埋め、埋めたバイト数を返す(FIFO が空のまま待ちきれなければ、そこまで)
pub fn fill<M: Mmio>(regs: &mut M, buf: &mut [u8]) -> usize {
    let mut done = 0;
    for chunk in buf.chunks_mut(4) {
        if !(0..SPINS).any(|_| regs.read(STATUS) >> 24 != 0) {
            break;
        }
        let word = regs.read(DATA).to_le_bytes();
        chunk.copy_from_slice(&word[..chunk.len()]);
        done += chunk.len();
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use hal::mock::FakeMmio;

    #[test]
    fn init_discards_the_first_numbers_and_starts_the_generator() {
        let mut regs = FakeMmio::new();
        init(&mut regs);
        assert_eq!(regs.writes(), [(STATUS, WARMUP_COUNT), (CTRL, CTRL_RBGEN)]);
    }

    #[test]
    fn fill_waits_for_words_in_the_fifo() {
        let mut regs = FakeMmio::new();
        // 1 回目は空、2 回目に 1 つ、その次に 1 つ
        regs.queue_reads(STATUS, &[0, 1 << 24, 1 << 24]);
        regs.queue_reads(DATA, &[0x4433_2211, 0x0000_0055]);
        let mut buf = [0u8; 5];
        assert_eq!(fill(&mut regs, &mut buf), 5);
        assert_eq!(buf, [0x11, 0x22, 0x33, 0x44, 0x55]);
    }

    #[test]
    fn fill_gives_up_when_nothing_comes() {
        let mut regs = FakeMmio::new();
        let mut buf = [0u8; 8];
        assert_eq!(fill(&mut regs, &mut buf), 0);
    }
}
