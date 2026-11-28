//! virtio-blk(virtio-mmio version 2)のドライバ。QEMU virt のディスク。
//!
//! virtio は「仮想マシンのための標準的なデバイス」。ドライバとデバイスは、共有メモリの上の
//! 「virtqueue」(記述子テーブル、avail リング、used リング)でやり取りする。
//!
//! ```text
//! DMA 領域(物理的に続いた DMA_SIZE バイト)
//!   0      記述子テーブル(16 バイト × QUEUE_SIZE)
//!   128    avail リング(ドライバ → デバイス:「この記述子を処理して」)
//!   256    used リング(デバイス → ドライバ:「処理した」)
//!   512    要求のヘッダ(種類、セクタ)
//!   528    状態(デバイスが 0 = 成功を書く)
//!   4096   データ(最大 MAX_SECTORS セクタ = 64KiB)
//! ```
//!
//! 1 回の要求で、続いたセクタを最大 MAX_SECTORS まとめて読み書きする(要求の往復は重いので)。
//!
//! 今は割り込みを使わず、used リングを見て待つ(ポーリング)。
//! レジスタ、初期化の手順、virtqueue の数え方は virtio-mmio のクレート(virtio-net と共通)。
#![no_std]

#[cfg(test)]
extern crate std;

use hal::block::{BLOCK_SIZE, BlockDevice, BlockError};
use hal::mmio::Mmio;

// レジスタと virtqueue は virtio-mmio のクレートに(virtio-net と共通)
pub use virtio_mmio::*;

pub const QUEUE_SIZE: usize = 8;
/// DMA 領域の中の位置(先頭はキュー:記述子、avail、used)
pub const AVAIL_OFFSET: usize = AVAIL;
pub const USED_OFFSET: usize = USED;
pub const HEADER_OFFSET: usize = 512;
pub const STATUS_OFFSET: usize = 528;
pub const DATA_OFFSET: usize = 4096;
/// 1 回の要求で読み書きするセクタの数の上限
pub const MAX_SECTORS: usize = 128;
/// DMA 領域の大きさ(キューのページ + データ)
pub const DMA_SIZE: usize = DATA_OFFSET + MAX_SECTORS * BLOCK_SIZE;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestKind {
    Read,
    Write,
}

pub struct VirtioBlk<M: Mmio> {
    regs: M,
    dma: *mut u8,
    dma_pa: u64,
    capacity: u64,
    queue: Virtqueue,
}

// SAFETY: DMA 領域はこのドライバだけが使う。共有するときはロックで守る
unsafe impl<M: Mmio + Send> Send for VirtioBlk<M> {}

impl<M: Mmio> VirtioBlk<M> {
    /// デバイスを初期化する。virtio-blk でなければ `None`。
    ///
    /// # Safety
    /// `dma` は DMA_SIZE バイトの、物理的に続いた書ける領域で、物理アドレスが `dma_pa`。
    /// このドライバだけが使うこと。
    pub unsafe fn new(mut regs: M, dma: *mut u8, dma_pa: u64) -> Option<Self> {
        // 機能は VIRTIO_F_VERSION_1 だけ(下位 32 ビットは何も求めない)
        let (status, _) = negotiate(&mut regs, DEVICE_BLOCK, 0)?;
        // SAFETY: 呼び出し元が領域の有効性を保証する。先頭の 512 バイトがキュー
        unsafe { core::ptr::write_bytes(dma, 0, 4096) };
        let queue = unsafe { Virtqueue::new(dma, dma_pa, QUEUE_SIZE) };
        setup_queue(&mut regs, 0, QUEUE_SIZE, dma_pa)?;
        // 設定の先頭は容量(セクタ数、u64)
        let low = regs.read(CONFIG) as u64;
        let high = regs.read(CONFIG + 4) as u64;
        driver_ok(&mut regs, status);
        Some(Self {
            regs,
            dma,
            dma_pa,
            capacity: (high << 32) | low,
            queue,
        })
    }

    pub fn capacity(&self) -> u64 {
        self.capacity
    }

    pub fn regs(&self) -> &M {
        &self.regs
    }

    fn put<const N: usize>(&mut self, off: usize, bytes: [u8; N]) {
        // SAFETY: off + N は DMA 領域(4KiB)の中
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), self.dma.add(off), N) };
    }

    fn get_u8(&self, off: usize) -> u8 {
        // SAFETY: DMA 領域の中。デバイスが書くので volatile で読む
        unsafe { core::ptr::read_volatile(self.dma.add(off)) }
    }

    /// `lba` から `sectors` セクタの要求を組み立てて、デバイスに知らせる(完了は `poll` で確かめる)。
    /// 書くときは `data`(sectors × 512 バイト)を渡す
    pub fn start(&mut self, kind: RequestKind, lba: u64, sectors: usize, data: Option<&[u8]>) {
        assert!((1..=MAX_SECTORS).contains(&sectors));
        let ty: u32 = match kind {
            RequestKind::Read => 0,  // VIRTIO_BLK_T_IN
            RequestKind::Write => 1, // VIRTIO_BLK_T_OUT
        };
        self.put(HEADER_OFFSET, ty.to_le_bytes());
        self.put(HEADER_OFFSET + 4, 0u32.to_le_bytes());
        self.put(HEADER_OFFSET + 8, lba.to_le_bytes());
        self.put(STATUS_OFFSET, [0xffu8]);
        if let Some(d) = data {
            assert_eq!(d.len(), sectors * BLOCK_SIZE);
            // SAFETY: DATA_OFFSET から MAX_SECTORS セクタは DMA 領域の中
            unsafe {
                core::ptr::copy_nonoverlapping(d.as_ptr(), self.dma.add(DATA_OFFSET), d.len())
            };
        }
        let data_flags = if kind == RequestKind::Read {
            DESC_NEXT | DESC_WRITE
        } else {
            DESC_NEXT
        };
        let pa = |off: usize| self.dma_pa + off as u64;
        let (header, data, status) = (pa(HEADER_OFFSET), pa(DATA_OFFSET), pa(STATUS_OFFSET));
        // 記述子の鎖:ヘッダ → データ → 状態
        self.queue.desc(0, header, 16, DESC_NEXT, 1);
        self.queue
            .desc(1, data, (sectors * BLOCK_SIZE) as u32, data_flags, 2);
        self.queue.desc(2, status, 1, DESC_WRITE, 0);
        self.queue.offer(0);
        self.regs.write(QUEUE_NOTIFY, 0);
    }

    /// 要求が終わっていれば結果を返す。まだなら `None`。
    pub fn poll(&mut self) -> Option<Result<(), BlockError>> {
        self.queue.take_used()?;
        Some(if self.get_u8(STATUS_OFFSET) == 0 {
            Ok(())
        } else {
            Err(BlockError::Io)
        })
    }

    /// 読んだデータを取り出す(`buf` の長さの分)
    pub fn take_data(&self, buf: &mut [u8]) {
        assert!(buf.len() <= MAX_SECTORS * BLOCK_SIZE);
        // SAFETY: DATA_OFFSET から MAX_SECTORS セクタは DMA 領域の中
        unsafe {
            core::ptr::copy_nonoverlapping(self.dma.add(DATA_OFFSET), buf.as_mut_ptr(), buf.len())
        };
    }

    fn wait(&mut self) -> Result<(), BlockError> {
        loop {
            if let Some(r) = self.poll() {
                return r;
            }
            core::hint::spin_loop();
        }
    }
}

impl<M: Mmio> VirtioBlk<M> {
    /// `lba` から `len` バイト(セクタの倍数)がディスクの中にあるか
    fn check(&self, lba: u64, len: usize) -> Result<(), BlockError> {
        let n = (len / BLOCK_SIZE) as u64;
        if !len.is_multiple_of(BLOCK_SIZE)
            || lba.checked_add(n).is_none_or(|end| end > self.capacity)
        {
            return Err(BlockError::OutOfRange);
        }
        Ok(())
    }
}

impl<M: Mmio + Send> BlockDevice for VirtioBlk<M> {
    fn block_count(&self) -> u64 {
        self.capacity
    }

    fn read_block(&mut self, lba: u64, buf: &mut [u8; BLOCK_SIZE]) -> Result<(), BlockError> {
        self.read_blocks(lba, buf)
    }

    fn write_block(&mut self, lba: u64, buf: &[u8; BLOCK_SIZE]) -> Result<(), BlockError> {
        self.write_blocks(lba, buf)
    }

    /// 続いたセクタを、MAX_SECTORS ずつの要求で読む
    fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        self.check(lba, buf.len())?;
        for (i, chunk) in buf.chunks_mut(MAX_SECTORS * BLOCK_SIZE).enumerate() {
            let at = lba + (i * MAX_SECTORS) as u64;
            self.start(RequestKind::Read, at, chunk.len() / BLOCK_SIZE, None);
            self.wait()?;
            self.take_data(chunk);
        }
        Ok(())
    }

    /// 続いたセクタに、MAX_SECTORS ずつの要求で書く
    fn write_blocks(&mut self, lba: u64, buf: &[u8]) -> Result<(), BlockError> {
        self.check(lba, buf.len())?;
        for (i, chunk) in buf.chunks(MAX_SECTORS * BLOCK_SIZE).enumerate() {
            let at = lba + (i * MAX_SECTORS) as u64;
            self.start(
                RequestKind::Write,
                at,
                chunk.len() / BLOCK_SIZE,
                Some(chunk),
            );
            self.wait()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hal::mock::FakeMmio;
    use std::boxed::Box;

    /// DMA に使う領域(物理アドレスは 0x8000_0000 に見立てる)
    #[repr(align(4096))]
    struct Page([u8; DMA_SIZE]);
    const PA: u64 = 0x8000_0000;

    fn device() -> (VirtioBlk<FakeMmio>, &'static mut Page) {
        let mut mmio = FakeMmio::new();
        mmio.queue_reads(MAGIC, &[0x7472_6976]);
        mmio.queue_reads(VERSION, &[2]);
        mmio.queue_reads(DEVICE_ID, &[2]);
        mmio.queue_reads(QUEUE_NUM_MAX, &[16]);
        mmio.queue_reads(STATUS, &[STATUS_ACK | STATUS_DRIVER | STATUS_FEATURES_OK]);
        mmio.queue_reads(CONFIG, &[2048, 0]); // 容量 2048 セクタ(下位、上位)
        let page = Box::leak(Box::new(Page([0; DMA_SIZE])));
        let dev = unsafe { VirtioBlk::new(mmio, page.0.as_mut_ptr(), PA) }.unwrap();
        (dev, page)
    }

    #[test]
    fn init_negotiates_version_1_and_sets_up_queue_0() {
        let (dev, _) = device();
        let w = dev.regs().writes();
        assert_eq!(w[0], (STATUS, 0), "reset first");
        assert!(
            w.contains(&(DRIVER_FEATURES_SEL, 1)) && w.contains(&(DRIVER_FEATURES, 1)),
            "VERSION_1"
        );
        assert!(w.contains(&(QUEUE_NUM, QUEUE_SIZE as u32)));
        assert!(w.contains(&(QUEUE_DESC_LOW, PA as u32)));
        assert!(w.contains(&(QUEUE_DRIVER_LOW, (PA + AVAIL_OFFSET as u64) as u32)));
        assert!(w.contains(&(QUEUE_DEVICE_LOW, (PA + USED_OFFSET as u64) as u32)));
        assert!(w.contains(&(QUEUE_READY, 1)));
        assert_eq!(
            *w.last().unwrap(),
            (
                STATUS,
                STATUS_ACK | STATUS_DRIVER | STATUS_FEATURES_OK | STATUS_DRIVER_OK
            )
        );
        assert_eq!(dev.capacity(), 2048);
    }

    #[test]
    fn not_a_virtio_block_device_is_rejected() {
        let mut mmio = FakeMmio::new();
        mmio.queue_reads(MAGIC, &[0x7472_6976]);
        mmio.queue_reads(VERSION, &[2]);
        mmio.queue_reads(DEVICE_ID, &[1]); // ネットワーク
        let page = Box::leak(Box::new(Page([0; DMA_SIZE])));
        assert!(unsafe { VirtioBlk::new(mmio, page.0.as_mut_ptr(), PA) }.is_none());
    }

    fn u16_at(p: &Page, off: usize) -> u16 {
        u16::from_le_bytes(p.0[off..off + 2].try_into().unwrap())
    }
    fn u64_at(p: &Page, off: usize) -> u64 {
        u64::from_le_bytes(p.0[off..off + 8].try_into().unwrap())
    }

    #[test]
    fn a_read_request_is_a_chain_of_header_data_and_status() {
        let (mut dev, page) = device();
        dev.start(RequestKind::Read, 7, 1, None);
        // ヘッダ:種類 0(読む)、セクタ 7
        assert_eq!(page.0[HEADER_OFFSET], 0);
        assert_eq!(u64_at(page, HEADER_OFFSET + 8), 7);
        // 記述子 0 → 1 → 2(NEXT)、データはデバイスが書く(WRITE)
        assert_eq!(u64_at(page, 0), PA + HEADER_OFFSET as u64);
        assert_eq!(u16_at(page, 12), DESC_NEXT);
        assert_eq!(u64_at(page, 16), PA + DATA_OFFSET as u64);
        assert_eq!(u16_at(page, 16 + 12), DESC_NEXT | DESC_WRITE);
        assert_eq!(u64_at(page, 32), PA + STATUS_OFFSET as u64);
        assert_eq!(u16_at(page, 32 + 12), DESC_WRITE);
        // avail リングに記述子 0 を載せ、idx を進め、通知する
        assert_eq!(u16_at(page, AVAIL_OFFSET + 2), 1);
        assert_eq!(u16_at(page, AVAIL_OFFSET + 4), 0);
        assert_eq!(dev.regs().writes().last(), Some(&(QUEUE_NOTIFY, 0)));
    }

    #[test]
    fn poll_completes_when_the_device_advances_the_used_ring() {
        let (mut dev, page) = device();
        dev.start(RequestKind::Read, 0, 1, None);
        assert_eq!(dev.poll(), None, "device has not answered yet");
        // デバイスのふり:データを書き、状態 0(成功)、used の idx を 1 にする
        page.0[DATA_OFFSET..DATA_OFFSET + 4].copy_from_slice(b"DISK");
        page.0[STATUS_OFFSET] = 0;
        page.0[USED_OFFSET + 2] = 1;
        let mut buf = [0u8; 512];
        assert_eq!(dev.poll(), Some(Ok(())));
        dev.take_data(&mut buf);
        assert_eq!(&buf[..4], b"DISK");
    }

    #[test]
    fn one_request_carries_many_sectors() {
        let (mut dev, page) = device();
        let data = std::vec![5u8; 8 * 512];
        dev.start(RequestKind::Write, 100, 8, Some(&data));
        assert_eq!(u64_at(page, HEADER_OFFSET + 8), 100);
        // データの記述子の長さは 8 セクタ分
        let len = u32::from_le_bytes(page.0[16 + 8..16 + 12].try_into().unwrap());
        assert_eq!(len, 8 * 512);
        assert_eq!(&page.0[DATA_OFFSET..DATA_OFFSET + 8 * 512], &data[..]);
        // ディスクの終わりを越える要求は出さない
        let mut buf = std::vec![0u8; 2 * 512];
        assert_eq!(
            dev.read_blocks(2047, &mut buf),
            Err(hal::block::BlockError::OutOfRange)
        );
    }

    #[test]
    fn a_failed_status_is_an_io_error() {
        let (mut dev, page) = device();
        dev.start(RequestKind::Write, 3, 1, Some(&[1u8; 512]));
        assert_eq!(page.0[HEADER_OFFSET], 1, "type OUT");
        assert_eq!(&page.0[DATA_OFFSET..DATA_OFFSET + 2], &[1, 1]);
        page.0[STATUS_OFFSET] = 1; // VIRTIO_BLK_S_IOERR
        page.0[USED_OFFSET + 2] = 1;
        assert_eq!(dev.poll(), Some(Err(hal::block::BlockError::Io)));
    }
}
