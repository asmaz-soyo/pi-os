//! virtio-rng(virtio-mmio version 2)のドライバ。QEMU virt の乱数源(`-device virtio-rng-device`)。
//!
//! 使い方は virtio のなかでいちばん簡単:デバイスが書く記述子を 1 つ渡すと、ホストの乱数
//! (QEMU は /dev/urandom)で埋めて、used リングに返してくる。
//!
//! ```text
//! DMA 領域(1 ページ)
//!   0      記述子テーブル
//!   128    avail リング
//!   256    used リング
//!   1024   乱数を書いてもらう場所(最大 MAX_READ バイト)
//! ```
#![no_std]

#[cfg(test)]
extern crate std;

use hal::mmio::Mmio;
pub use virtio_mmio::*;

pub const QUEUE_SIZE: usize = 4;
pub const DATA_OFFSET: usize = 1024;
/// 1 回の要求で読む上限
pub const MAX_READ: usize = 256;
pub const DMA_SIZE: usize = 4096;

pub struct VirtioRng<M: Mmio> {
    regs: M,
    dma: *mut u8,
    dma_pa: u64,
    queue: Virtqueue,
}

// SAFETY: DMA 領域はこのドライバだけが使う。共有するときはロックで守る
unsafe impl<M: Mmio + Send> Send for VirtioRng<M> {}

impl<M: Mmio> VirtioRng<M> {
    /// デバイスを初期化する。virtio-rng でなければ `None`。
    ///
    /// # Safety
    /// `dma` は DMA_SIZE バイトの、物理的に続いた書ける領域で、物理アドレスが `dma_pa`。
    /// このドライバだけが使うこと。
    pub unsafe fn new(mut regs: M, dma: *mut u8, dma_pa: u64) -> Option<Self> {
        let (status, _) = negotiate(&mut regs, DEVICE_RNG, 0)?;
        // SAFETY: 呼び出し元が領域の有効性を保証する
        unsafe { core::ptr::write_bytes(dma, 0, DMA_SIZE) };
        let queue = unsafe { Virtqueue::new(dma, dma_pa, QUEUE_SIZE) };
        setup_queue(&mut regs, 0, QUEUE_SIZE, dma_pa)?;
        driver_ok(&mut regs, status);
        Some(Self {
            regs,
            dma,
            dma_pa,
            queue,
        })
    }

    pub fn regs(&self) -> &M {
        &self.regs
    }

    /// `len` バイト(MAX_READ まで)の乱数を頼む(届いたかは `poll` で確かめる)
    pub fn start(&mut self, len: usize) {
        let len = len.min(MAX_READ) as u32;
        self.queue
            .desc(0, self.dma_pa + DATA_OFFSET as u64, len, DESC_WRITE, 0);
        self.queue.offer(0);
        self.regs.write(QUEUE_NOTIFY, 0);
    }

    /// 届いていれば `buf` に写し、デバイスが書いたバイト数を返す。まだなら `None`
    pub fn poll(&mut self, buf: &mut [u8]) -> Option<usize> {
        let (_, written) = self.queue.take_used()?;
        let n = written.min(buf.len()).min(MAX_READ);
        // SAFETY: DATA_OFFSET から MAX_READ バイトは DMA 領域の中。デバイスが書き終えている
        unsafe { core::ptr::copy_nonoverlapping(self.dma.add(DATA_OFFSET), buf.as_mut_ptr(), n) };
        Some(n)
    }

    /// `buf` を乱数で埋める(届くまで used リングを見て待つ)。埋めたバイト数を返す
    pub fn read(&mut self, buf: &mut [u8]) -> usize {
        let mut done = 0;
        while done < buf.len() {
            self.start(buf.len() - done);
            let got = (0..1_000_000).find_map(|_| {
                core::hint::spin_loop();
                self.poll(&mut buf[done..])
            });
            match got {
                Some(n) if n > 0 => done += n,
                _ => break,
            }
        }
        done
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hal::mock::FakeMmio;
    use std::boxed::Box;

    #[repr(align(4096))]
    struct Page([u8; DMA_SIZE]);
    const PA: u64 = 0x8000_0000;

    fn device() -> (VirtioRng<FakeMmio>, &'static mut Page) {
        let mut mmio = FakeMmio::new();
        mmio.queue_reads(MAGIC, &[MAGIC_VALUE]);
        mmio.queue_reads(VERSION, &[2]);
        mmio.queue_reads(DEVICE_ID, &[DEVICE_RNG]);
        mmio.queue_reads(QUEUE_NUM_MAX, &[16]);
        mmio.queue_reads(STATUS, &[STATUS_ACK | STATUS_DRIVER | STATUS_FEATURES_OK]);
        let page = Box::leak(Box::new(Page([0; DMA_SIZE])));
        let dev = unsafe { VirtioRng::new(mmio, page.0.as_mut_ptr(), PA) }.unwrap();
        (dev, page)
    }

    #[test]
    fn only_an_entropy_device_is_accepted() {
        let (dev, _) = device();
        assert!(dev.regs().writes().contains(&(QUEUE_READY, 1)));
        let mut mmio = FakeMmio::new();
        mmio.queue_reads(MAGIC, &[MAGIC_VALUE]);
        mmio.queue_reads(VERSION, &[2]);
        mmio.queue_reads(DEVICE_ID, &[DEVICE_BLOCK]);
        let page = Box::leak(Box::new(Page([0; DMA_SIZE])));
        assert!(unsafe { VirtioRng::new(mmio, page.0.as_mut_ptr(), PA) }.is_none());
    }

    #[test]
    fn a_request_is_one_device_writable_buffer() {
        let (mut dev, page) = device();
        dev.start(32);
        // 記述子 0:乱数を書いてもらう場所、32 バイト、デバイスが書く
        assert_eq!(
            u64::from_le_bytes(page.0[0..8].try_into().unwrap()),
            PA + DATA_OFFSET as u64
        );
        assert_eq!(u32::from_le_bytes(page.0[8..12].try_into().unwrap()), 32);
        assert_eq!(
            u16::from_le_bytes(page.0[12..14].try_into().unwrap()),
            DESC_WRITE
        );
        assert_eq!(dev.regs().writes().last(), Some(&(QUEUE_NOTIFY, 0)));
        // まだ返ってこない
        let mut buf = [0u8; 32];
        assert_eq!(dev.poll(&mut buf), None);
        // デバイスのふり:16 バイトだけ書いて返す(used の id 0、長さ 16、idx 1)
        page.0[DATA_OFFSET..DATA_OFFSET + 16].fill(0x77);
        page.0[USED + 8..USED + 12].copy_from_slice(&16u32.to_le_bytes());
        page.0[USED + 2] = 1;
        assert_eq!(dev.poll(&mut buf), Some(16));
        assert_eq!(&buf[..16], &[0x77; 16]);
    }
}
