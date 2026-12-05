//! 乱数(getrandom、/dev/urandom、AT_RANDOM)。
//!
//! ハードウェアの乱数源(qemu-virt は virtio-rng、Pi は BCM2835 の RNG)から種をもらい、
//! ChaCha20 で乱数を作る(Linux の crng と同じ考え方)。
//!
//! ```text
//! ハードウェア ──(種:起動時と、1 分ごと)──▶ mix ──▶ 鍵(32 バイト)
//!                                                     │ ChaCha20
//!                                    ┌────────────────┴──────────────┐
//!                         ブロック 0:次の鍵            ブロック 1〜:出す乱数
//! ```
//!
//! 出すたびに、最初のブロックで鍵を作り直す(fast key erasure)。あとで今の鍵が漏れても、
//! 前に出した乱数は割り出せない。ハードウェアの乱数源が無いボードでは、時刻だけが種になる。

use crate::Errno;
use crate::sync::SpinLock;

/// ChaCha20 の 1 ブロック(64 バイト)。RFC 8439 の 2.3
pub fn chacha20_block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; 64] {
    let word = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    let mut init = [0u32; 16];
    // "expand 32-byte k"
    init[..4].copy_from_slice(&[0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574]);
    for i in 0..8 {
        init[4 + i] = word(&key[i * 4..]);
    }
    init[12] = counter;
    for i in 0..3 {
        init[13 + i] = word(&nonce[i * 4..]);
    }
    let mut x = init;
    fn quarter(x: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
        x[a] = x[a].wrapping_add(x[b]);
        x[d] = (x[d] ^ x[a]).rotate_left(16);
        x[c] = x[c].wrapping_add(x[d]);
        x[b] = (x[b] ^ x[c]).rotate_left(12);
        x[a] = x[a].wrapping_add(x[b]);
        x[d] = (x[d] ^ x[a]).rotate_left(8);
        x[c] = x[c].wrapping_add(x[d]);
        x[b] = (x[b] ^ x[c]).rotate_left(7);
    }
    // 20 ラウンド = 縦の 4 つと斜めの 4 つを 10 回
    for _ in 0..10 {
        quarter(&mut x, 0, 4, 8, 12);
        quarter(&mut x, 1, 5, 9, 13);
        quarter(&mut x, 2, 6, 10, 14);
        quarter(&mut x, 3, 7, 11, 15);
        quarter(&mut x, 0, 5, 10, 15);
        quarter(&mut x, 1, 6, 11, 12);
        quarter(&mut x, 2, 7, 8, 13);
        quarter(&mut x, 3, 4, 9, 14);
    }
    let mut out = [0u8; 64];
    for i in 0..16 {
        out[i * 4..i * 4 + 4].copy_from_slice(&x[i].wrapping_add(init[i]).to_le_bytes());
    }
    out
}

/// 乱数を作るもの(鍵だけを持つ)
pub struct Crng {
    key: [u8; 32],
}

impl Crng {
    pub const fn new() -> Self {
        Self { key: [0; 32] }
    }

    /// 種を混ぜる:鍵に XOR で重ね、ChaCha20 を通して新しい鍵にする
    pub fn mix(&mut self, input: &[u8]) {
        for chunk in input.chunks(32) {
            for (k, b) in self.key.iter_mut().zip(chunk) {
                *k ^= b;
            }
            let block = chacha20_block(&self.key, 0, b"pios-mix\0\0\0\0");
            self.key.copy_from_slice(&block[..32]);
        }
    }

    /// `out` を乱数で埋め、鍵を作り直す(最初のブロックの前半を次の鍵にする)
    pub fn fill(&mut self, out: &mut [u8]) {
        let first = chacha20_block(&self.key, 0, &[0; 12]);
        for (i, chunk) in out.chunks_mut(64).enumerate() {
            let block = chacha20_block(&self.key, i as u32 + 1, &[0; 12]);
            chunk.copy_from_slice(&block[..chunk.len()]);
        }
        self.key.copy_from_slice(&first[..32]);
    }
}

impl Default for Crng {
    fn default() -> Self {
        Self::new()
    }
}

/// ハードウェアの乱数源から読む関数。読めたバイト数を返す
pub type ReadFn = fn(&mut [u8]) -> usize;

/// ハードウェアの乱数源(ボードが起動時に登録する)
pub struct Source(SpinLock<Option<(&'static str, ReadFn)>>);

impl Source {
    pub const fn new() -> Self {
        Self(SpinLock::new(None))
    }

    pub fn register(&self, name: &'static str, read: ReadFn) {
        *self.0.lock() = Some((name, read));
    }

    /// 乱数源の名前(無ければ None)
    pub fn name(&self) -> Option<&'static str> {
        self.0.lock().map(|(name, _)| name)
    }

    /// 乱数源の生のバイト(/dev/hwrng)。乱数源が無ければ ENODEV
    pub fn read_raw(&self, buf: &mut [u8]) -> Result<usize, Errno> {
        let (_, read) = (*self.0.lock()).ok_or(Errno::ENODEV)?;
        Ok(read(buf))
    }

    /// 種を `seed` に読む。読めたバイト数を返す(乱数源が無ければ 0)
    pub fn seed(&self, seed: &mut [u8; 32]) -> usize {
        self.read_raw(seed).unwrap_or(0)
    }
}

impl Default for Source {
    fn default() -> Self {
        Self::new()
    }
}

/// カーネル全体の乱数源と、乱数を作るもの
pub static SOURCE: Source = Source::new();
static CRNG: SpinLock<Crng> = SpinLock::new(Crng::new());
/// 最後に種を足した時刻(ナノ秒。0 ならまだ)
static RESEEDED_AT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// 種を足し直す間隔
const RESEED_INTERVAL_NS: u64 = 60_000_000_000;

/// ハードウェアの乱数源を登録し、すぐに種をもらう
pub fn register_source(name: &'static str, read: ReadFn) {
    SOURCE.register(name, read);
    reseed();
}

/// 乱数源から種を読み、時刻と一緒に混ぜる(乱数源を読む間は、CRNG のロックを持たない)
pub fn reseed() {
    let mut seed = [0u8; 32];
    SOURCE.seed(&mut seed);
    let now = crate::time::now_ns();
    let mut crng = CRNG.lock();
    crng.mix(&seed);
    crng.mix(&now.to_le_bytes());
    RESEEDED_AT.store(now.max(1), core::sync::atomic::Ordering::Relaxed);
}

/// `buf` を乱数で埋める。種が古ければ足し直す
pub fn fill(buf: &mut [u8]) {
    use core::sync::atomic::Ordering;
    let last = RESEEDED_AT.load(Ordering::Relaxed);
    if last == 0 || crate::time::now_ns().saturating_sub(last) > RESEED_INTERVAL_NS {
        reseed();
    }
    CRNG.lock().fill(buf);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chacha20_matches_the_rfc_8439_test_vector() {
        // RFC 8439 2.3.2:鍵 00 01 02 … 1f、カウンタ 1、nonce 00 00 00 09 00 00 00 4a 00 00 00 00
        let key: [u8; 32] = core::array::from_fn(|i| i as u8);
        let nonce = [0, 0, 0, 9, 0, 0, 0, 0x4a, 0, 0, 0, 0];
        let block = chacha20_block(&key, 1, &nonce);
        assert_eq!(
            &block[..16],
            &[
                0x10, 0xf1, 0xe7, 0xe4, 0xd1, 0x3b, 0x59, 0x15, 0x50, 0x0f, 0xdd, 0x1f, 0xa3, 0x20,
                0x71, 0xc4
            ]
        );
        assert_eq!(&block[60..], &[0xa2, 0x50, 0x3c, 0x4e]);
    }

    #[test]
    fn the_generator_changes_its_key_every_time_it_gives_out_bytes() {
        let mut a = Crng::new();
        a.mix(b"seed");
        let mut b = Crng::new();
        b.mix(b"seed");
        // 同じ種なら同じ乱数(決まった手順で作る)
        let (mut x, mut y) = ([0u8; 100], [0u8; 100]);
        a.fill(&mut x);
        b.fill(&mut y);
        assert_eq!(x, y);
        // 出したあとは鍵が変わる:次に出すものは前と違う
        let key = a.key;
        let mut x2 = [0u8; 100];
        a.fill(&mut x2);
        assert_ne!(a.key, key);
        assert_ne!(x, x2);
        // 種を足すと、もう一方とは違う乱数になる
        a.mix(b"more");
        b.fill(&mut y);
        a.fill(&mut x);
        assert_ne!(x, y);
    }

    #[test]
    fn a_hardware_source_seeds_the_generator_and_can_be_read_raw() {
        fn fake(buf: &mut [u8]) -> usize {
            buf.fill(0xab);
            buf.len()
        }
        let src = Source::new();
        assert_eq!(src.name(), None);
        let mut raw = [0u8; 4];
        assert_eq!(src.read_raw(&mut raw), Err(crate::Errno::ENODEV));
        src.register("fake-rng", fake);
        assert_eq!(src.name(), Some("fake-rng"));
        assert_eq!(src.read_raw(&mut raw), Ok(4));
        assert_eq!(raw, [0xab; 4]);
        // 種は乱数源から読む(足りなければ時刻だけ)
        let mut seed = [0u8; 32];
        assert_eq!(src.seed(&mut seed), 32);
        assert_eq!(seed, [0xab; 32]);
    }
}
