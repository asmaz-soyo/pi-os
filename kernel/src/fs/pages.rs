//! ページに置くファイルの中身(tmpfs が使う)。
//!
//! 中身を 4KiB のページ(物理メモリのフレーム)に分けて持つ。カーネルのヒープ(数 MB)には
//! 置かないので、大きなファイルも持てる。書いていないページ(穴)はフレームを使わず、0 として読む。
//!
//! ファイルシステム全体で使えるページの数を [`PageStore`] が数える。足りなければ `ENOSPC`。

use crate::Errno;
use crate::sync::SpinLock;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicUsize, Ordering};
use hal::addr::{PAGE_SIZE, PhysAddr};
use hal::mmu::PhysMemory;

const PAGE: usize = PAGE_SIZE as usize;

/// フレームの取り先と、ファイルシステム全体で使えるページの数
pub struct PageStore {
    phys: &'static dyn PhysMemory,
    max: usize,
    used: AtomicUsize,
}

impl PageStore {
    pub fn new(phys: &'static dyn PhysMemory, max: usize) -> Arc<Self> {
        Arc::new(Self {
            phys,
            max,
            used: AtomicUsize::new(0),
        })
    }

    /// (全体, 使っている)のページ数
    pub fn usage(&self) -> (usize, usize) {
        (self.max, self.used.load(Ordering::Relaxed))
    }

    /// 0 で埋めたフレームを 1 枚取る。上限に届いているか、物理メモリがなければ ENOSPC
    fn take(&self) -> Result<PhysAddr, Errno> {
        self.used
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |u| {
                (u < self.max).then_some(u + 1)
            })
            .map_err(|_| Errno::ENOSPC)?;
        self.phys.alloc_frame().ok_or_else(|| {
            self.used.fetch_sub(1, Ordering::Relaxed);
            Errno::ENOSPC
        })
    }

    fn give_back(&self, pa: PhysAddr) {
        self.phys.release_frame(pa);
        self.used.fetch_sub(1, Ordering::Relaxed);
    }

    /// フレームの中身を指すポインタ
    fn frame(&self, pa: PhysAddr) -> *mut u8 {
        // SAFETY: pa は take で取ったフレーム
        unsafe { self.phys.frame_ptr(pa) }
    }

    /// フレームの `within` から `out` の長さだけ読む
    fn copy_out(&self, pa: PhysAddr, within: usize, out: &mut [u8]) {
        assert!(within + out.len() <= PAGE);
        // SAFETY: フレームの中に収まる。持ち主の Pages のロックの中でだけ呼ぶ
        unsafe {
            core::ptr::copy_nonoverlapping(self.frame(pa).add(within), out.as_mut_ptr(), out.len())
        }
    }

    /// フレームの `within` から `src` を書く
    fn copy_in(&self, pa: PhysAddr, within: usize, src: &[u8]) {
        assert!(within + src.len() <= PAGE);
        // SAFETY: copy_out と同じ
        unsafe {
            core::ptr::copy_nonoverlapping(src.as_ptr(), self.frame(pa).add(within), src.len())
        }
    }

    /// フレームの `from` から終わりまでを 0 にする
    fn zero_from(&self, pa: PhysAddr, from: usize) {
        // SAFETY: copy_out と同じ
        unsafe { core::ptr::write_bytes(self.frame(pa).add(from), 0, PAGE - from) }
    }
}

/// 1 つのファイルの中身:ページの番号 → フレーム、と長さ
pub struct Pages {
    store: Arc<PageStore>,
    inner: SpinLock<Inner>,
}

struct Inner {
    frames: BTreeMap<u64, PhysAddr>,
    len: u64,
}

impl Pages {
    pub fn new(store: Arc<PageStore>) -> Self {
        Self {
            store,
            inner: SpinLock::new(Inner {
                frames: BTreeMap::new(),
                len: 0,
            }),
        }
    }

    pub fn len(&self) -> u64 {
        self.inner.lock().len
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn read(&self, offset: u64, buf: &mut [u8]) -> usize {
        let inner = self.inner.lock();
        let end = inner.len.min(offset.saturating_add(buf.len() as u64));
        let mut at = offset;
        while at < end {
            let (page, within) = (at / PAGE_SIZE, (at % PAGE_SIZE) as usize);
            let n = (PAGE - within).min((end - at) as usize);
            let out = &mut buf[(at - offset) as usize..][..n];
            match inner.frames.get(&page) {
                Some(&pa) => self.store.copy_out(pa, within, out),
                None => out.fill(0),
            }
            at += n as u64;
        }
        end.saturating_sub(offset) as usize
    }

    /// 書く。ページが足りなくなったら、そこまでに書けた分を返す(1 バイトも書けなければ ENOSPC)
    pub fn write(&self, offset: u64, buf: &[u8]) -> Result<usize, Errno> {
        let mut inner = self.inner.lock();
        let mut done = 0;
        while done < buf.len() {
            let at = offset + done as u64;
            let (page, within) = (at / PAGE_SIZE, (at % PAGE_SIZE) as usize);
            let pa = match inner.frames.get(&page) {
                Some(&pa) => pa,
                None => match self.store.take() {
                    Ok(pa) => {
                        inner.frames.insert(page, pa);
                        pa
                    }
                    Err(e) if done == 0 => return Err(e),
                    Err(_) => break,
                },
            };
            let n = (PAGE - within).min(buf.len() - done);
            self.store.copy_in(pa, within, &buf[done..done + n]);
            done += n;
        }
        inner.len = inner.len.max(offset + done as u64);
        Ok(done)
    }

    /// 長さを変える。縮めたら先のページを返し、残った最後のページの切った先を 0 にする
    pub fn truncate(&self, len: u64) {
        let mut inner = self.inner.lock();
        let keep = len.div_ceil(PAGE_SIZE);
        for (_, pa) in inner.frames.split_off(&keep) {
            self.store.give_back(pa);
        }
        let within = (len % PAGE_SIZE) as usize;
        if within != 0
            && let Some(&pa) = inner.frames.get(&(len / PAGE_SIZE))
        {
            self.store.zero_from(pa, within);
        }
        inner.len = len;
    }
}

/// tmpfs と memfd のファイルの共有のマップ(MAP_SHARED):ファイルのフレームをそのままマップする
impl crate::mm::shared::SharedPages for Pages {
    fn frame(&self, index: u64) -> Result<PhysAddr, Errno> {
        let mut inner = self.inner.lock();
        let pa = match inner.frames.get(&index) {
            Some(&pa) => pa,
            None => {
                let pa = self.store.take()?;
                inner.frames.insert(index, pa);
                pa
            }
        };
        self.store.phys.add_ref(pa);
        Ok(pa)
    }
}

impl Drop for Pages {
    fn drop(&mut self) {
        for (_, pa) in core::mem::take(&mut self.inner.lock().frames) {
            self.store.give_back(pa);
        }
    }
}
