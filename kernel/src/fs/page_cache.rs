//! ページキャッシュ:ディスクのファイルの中身を、4KiB のページ(物理メモリのフレーム)に残す。
//!
//! 同じファイルを 2 回目に読むときは、ディスクに行かずにここから写す。ext2 の普通のファイルが使う。
//! ページは (ファイルシステム, inode, ページ番号) で引く。上限のページ数を超えたら、いちばん長く
//! 使っていないページから捨てる(LRU)。ほかの誰か(マップしたプロセス)がフレームを指している
//! ページは捨てない。
//!
//! 書き込みはディスクに書く(今までどおり)のに加えて、キャッシュにあるページも書き換える
//! (write-through)。切り詰めは、はみ出したページを捨てる。

use crate::Errno;
use crate::sync::SpinLock;
use alloc::collections::BTreeMap;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use hal::addr::{PAGE_SIZE, PhysAddr};
use hal::mmu::PhysMemory;

pub const PAGE: usize = PAGE_SIZE as usize;

/// ファイルの名前:(ファイルシステムの番号, inode 番号)
pub type FileKey = (u64, u64);
/// ページの名前:(ファイル, ページ番号)
type Key = (FileKey, u64);

/// 新しいファイルシステムの番号(マウントするたびに 1 つ)
pub fn new_fs_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

struct Table {
    /// ページ → (フレーム, 最後に使った時刻)
    pages: BTreeMap<Key, (PhysAddr, u64)>,
    /// 最後に使った時刻 → ページ(古い順に捨てる)
    lru: BTreeMap<u64, Key>,
    tick: u64,
}

impl Table {
    /// 使った印を付ける
    fn touch(&mut self, key: Key) -> Option<PhysAddr> {
        self.tick += 1;
        let tick = self.tick;
        let (pa, used) = self.pages.get_mut(&key)?;
        self.lru.remove(used);
        *used = tick;
        self.lru.insert(tick, key);
        Some(*pa)
    }

    fn remove(&mut self, key: &Key) -> Option<PhysAddr> {
        let (pa, used) = self.pages.remove(key)?;
        self.lru.remove(&used);
        Some(pa)
    }
}

pub struct PageCache {
    phys: &'static dyn PhysMemory,
    max: usize,
    table: SpinLock<Table>,
    /// 書き込みや切り詰めのたびに 1 つ進む。ディスクから読んでいる間に進んだら、読んだものは
    /// 古いかもしれないので、キャッシュに入れない
    epoch: AtomicU64,
    hits: AtomicUsize,
    misses: AtomicUsize,
}

impl PageCache {
    /// フレームを `phys` から取り、`max` ページまで持つ
    pub fn new(phys: &'static dyn PhysMemory, max: usize) -> Self {
        Self {
            phys,
            max,
            table: SpinLock::new(Table {
                pages: BTreeMap::new(),
                lru: BTreeMap::new(),
                tick: 0,
            }),
            epoch: AtomicU64::new(0),
            hits: AtomicUsize::new(0),
            misses: AtomicUsize::new(0),
        }
    }

    /// (持っているページ数, 当たった回数, 外れた回数)
    pub fn stats(&self) -> (usize, usize, usize) {
        (
            self.table.lock().pages.len(),
            self.hits.load(Ordering::Relaxed),
            self.misses.load(Ordering::Relaxed),
        )
    }

    fn ptr(&self, pa: PhysAddr) -> *mut u8 {
        // SAFETY: pa はこのキャッシュが alloc_frame で取ったフレーム
        unsafe { self.phys.frame_ptr(pa) }
    }

    /// ページ `index` のフレームを返す(参照を 1 つ足してある。使い終わったら `release_frame`)。
    /// なければフレームを取り、`fill` で中身を作って入れる(`fill` はロックの外で呼ぶ:ディスクを読む)
    pub fn frame(
        &self,
        file: FileKey,
        index: u64,
        fill: impl FnOnce(&mut [u8]) -> Result<(), Errno>,
    ) -> Result<PhysAddr, Errno> {
        if let Some(pa) = self.hit((file, index)) {
            return Ok(pa);
        }
        let epoch = self.epoch.load(Ordering::Acquire);
        let pa = self.take_frame()?;
        // SAFETY: 取ったばかりのフレーム。まだ誰も知らない
        let page = unsafe { core::slice::from_raw_parts_mut(self.ptr(pa), PAGE) };
        if let Err(e) = fill(page) {
            self.phys.release_frame(pa);
            return Err(e);
        }
        Ok(self.install((file, index), pa, epoch))
    }

    /// `frame` と同じ。ただし、なければ `index` を含む `window` ページ分をまとめて読んで入れる
    /// (先読み:ページフォールトのたびに 1 ページずつディスクに行かないように)。
    /// `read(最初のページ番号, バッファ)` は読めたバイト数を返す。読めた所までのページだけ入れる
    pub fn frame_around(
        &self,
        file: FileKey,
        index: u64,
        window: u64,
        read: impl FnOnce(u64, &mut [u8]) -> Result<usize, Errno>,
    ) -> Result<PhysAddr, Errno> {
        if let Some(pa) = self.hit((file, index)) {
            return Ok(pa);
        }
        let epoch = self.epoch.load(Ordering::Acquire);
        let first = index - index % window;
        let mut buf = alloc::vec![0u8; window as usize * PAGE];
        let n = read(first, &mut buf)?;
        let mut wanted = None;
        for (i, chunk) in buf.chunks(PAGE).enumerate() {
            let page = first + i as u64;
            let mine = page == index;
            if !mine && (i * PAGE >= n || self.table.lock().pages.contains_key(&(file, page))) {
                continue;
            }
            let pa = match self.take_frame() {
                Ok(pa) => pa,
                Err(_) if !mine => continue, // 先読みの分は、メモリがなければあきらめる
                Err(e) => return Err(e),
            };
            // SAFETY: 取ったばかりのフレーム
            unsafe { core::ptr::copy_nonoverlapping(chunk.as_ptr(), self.ptr(pa), PAGE) };
            let got = self.install((file, page), pa, epoch);
            if mine {
                wanted = Some(got);
            } else {
                self.phys.release_frame(got); // 先読みの分は、キャッシュの参照だけ残す
            }
        }
        wanted.ok_or(Errno::EIO)
    }

    /// キャッシュにあれば、参照を 1 つ足して返す
    fn hit(&self, key: Key) -> Option<PhysAddr> {
        let pa = self.table.lock().touch(key);
        match pa {
            Some(pa) => {
                self.phys.add_ref(pa);
                self.hits.fetch_add(1, Ordering::Relaxed);
            }
            None => {
                self.misses.fetch_add(1, Ordering::Relaxed);
            }
        }
        pa
    }

    /// 0 のフレームを 1 枚取る(物理メモリが足りなければ、キャッシュから 1 枚捨ててもう一度)
    fn take_frame(&self) -> Result<PhysAddr, Errno> {
        match self.phys.alloc_frame() {
            Some(pa) => Ok(pa),
            None => {
                self.evict(1);
                self.phys.alloc_frame().ok_or(Errno::ENOMEM)
            }
        }
    }

    /// 中身を入れたフレーム `pa` をキャッシュに入れ、呼んだ側の参照を 1 つ足して返す。
    /// `epoch` は読み始めたときの書き込みの数
    fn install(&self, key: Key, pa: PhysAddr, epoch: u64) -> PhysAddr {
        let mut t = self.table.lock();
        if let Some(other) = t.touch(key) {
            // 読んでいる間に、ほかのコアが入れた:そちらを使う
            drop(t);
            self.phys.release_frame(pa);
            self.phys.add_ref(other);
            return other;
        }
        if self.epoch.load(Ordering::Acquire) != epoch {
            // 読んでいる間に書き込みがあった:入れずに、この 1 回だけ使う
            return pa;
        }
        t.tick += 1;
        let tick = t.tick;
        t.pages.insert(key, (pa, tick));
        t.lru.insert(tick, key);
        // 返す分の参照を先に足す(追い出すのが、入れたばかりのこのページでも使えるように)
        self.phys.add_ref(pa);
        let over = t.pages.len().saturating_sub(self.max);
        drop(t);
        self.evict(over);
        pa
    }

    /// 古いページから `n` 枚まで捨て、捨てた数を返す(マップされているページは飛ばす)。
    /// 物理メモリが足りなくなったときにも呼ぶ
    pub fn evict(&self, n: usize) -> usize {
        if n == 0 {
            return 0;
        }
        let mut t = self.table.lock();
        let victims: alloc::vec::Vec<Key> = t
            .lru
            .values()
            .copied()
            // ほかに指している人がいない(キャッシュの参照だけの)ページ
            .filter(|k| self.phys.ref_count(t.pages[k].0) == 1)
            .take(n)
            .collect();
        let count = victims.len();
        for k in victims {
            if let Some(pa) = t.remove(&k) {
                self.phys.release_frame(pa);
            }
        }
        count
    }

    /// ファイルの `offset` から `buf` を読む(`buf` はファイルの終わりを超えないこと)。
    /// ないページは `fill(ページの先頭のバイト位置, ページ)` で作る
    pub fn read(
        &self,
        file: FileKey,
        offset: u64,
        buf: &mut [u8],
        mut fill: impl FnMut(u64, &mut [u8]) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        let mut done = 0;
        while done < buf.len() {
            let pos = offset + done as u64;
            let (index, within) = (pos / PAGE as u64, (pos % PAGE as u64) as usize);
            let n = (PAGE - within).min(buf.len() - done);
            let pa = self.frame(file, index, |page| fill(index * PAGE as u64, page))?;
            // SAFETY: 参照を持っているので、フレームは捨てられない。4KiB の中
            unsafe {
                core::ptr::copy_nonoverlapping(
                    self.ptr(pa).add(within),
                    buf[done..].as_mut_ptr(),
                    n,
                );
            }
            self.phys.release_frame(pa);
            done += n;
        }
        Ok(())
    }

    /// ファイルの `offset` に `data` を書いた:キャッシュにあるページも書き換える(ないページは作らない)
    pub fn write(&self, file: FileKey, offset: u64, data: &[u8]) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        let t = self.table.lock();
        let mut done = 0;
        while done < data.len() {
            let pos = offset + done as u64;
            let (index, within) = (pos / PAGE as u64, (pos % PAGE as u64) as usize);
            let n = (PAGE - within).min(data.len() - done);
            if let Some(&(pa, _)) = t.pages.get(&(file, index)) {
                // SAFETY: キャッシュのフレーム。ロックの中で書く
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        data[done..].as_ptr(),
                        self.ptr(pa).add(within),
                        n,
                    );
                }
            }
            done += n;
        }
    }

    /// ファイルを `len` に切り詰めた:はみ出したページを捨て、最後のページの残りを 0 にする
    pub fn truncate(&self, file: FileKey, len: u64) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        let mut t = self.table.lock();
        let first_gone = len.div_ceil(PAGE as u64);
        let gone: alloc::vec::Vec<Key> = t
            .pages
            .range((file, first_gone)..=(file, u64::MAX))
            .map(|(k, _)| *k)
            .collect();
        for k in gone {
            if let Some(pa) = t.remove(&k) {
                self.phys.release_frame(pa);
            }
        }
        let within = (len % PAGE as u64) as usize;
        if within != 0
            && let Some(&(pa, _)) = t.pages.get(&(file, len / PAGE as u64))
        {
            // SAFETY: キャッシュのフレーム。ロックの中で書く
            unsafe { core::ptr::write_bytes(self.ptr(pa).add(within), 0, PAGE - within) };
        }
    }

    /// ファイルシステム `fs` のページを全部捨てる(アンマウント)
    pub fn forget_fs(&self, fs: u64) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        let mut t = self.table.lock();
        let gone: alloc::vec::Vec<Key> = t
            .pages
            .range(((fs, 0), 0)..=((fs, u64::MAX), u64::MAX))
            .map(|(k, _)| *k)
            .collect();
        for k in gone {
            if let Some(pa) = t.remove(&k) {
                self.phys.release_frame(pa);
            }
        }
    }
}

static GLOBAL: SpinLock<Option<&'static PageCache>> = SpinLock::new(None);

/// カーネル全体のページキャッシュを用意する(起動のとき 1 回)
pub fn init(phys: &'static dyn PhysMemory, max_pages: usize) {
    let mut g = GLOBAL.lock();
    if g.is_none() {
        *g = Some(alloc::boxed::Box::leak(alloc::boxed::Box::new(
            PageCache::new(phys, max_pages),
        )));
    }
}

/// カーネル全体のページキャッシュ(用意していなければ None:ファイルシステムは直接読む)
pub fn global() -> Option<&'static PageCache> {
    *GLOBAL.lock()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mm::user::tests::FakePhys;
    use alloc::vec;

    /// ページ番号 `i` の中身は、すべてのバイトが i(fill を呼んだ回数も数える)
    fn filler(calls: &core::cell::Cell<usize>) -> impl FnMut(u64, &mut [u8]) -> Result<(), Errno> {
        move |at, page| {
            calls.set(calls.get() + 1);
            page.fill((at / PAGE as u64) as u8 + 1);
            Ok(())
        }
    }

    #[test]
    fn a_second_read_comes_from_memory() {
        let cache = PageCache::new(FakePhys::leak(), 16);
        let calls = core::cell::Cell::new(0);
        let mut buf = vec![0u8; PAGE + 10];
        cache.read((1, 5), 100, &mut buf, filler(&calls)).unwrap();
        assert_eq!(calls.get(), 2, "two pages read from the disk");
        assert_eq!((buf[0], buf[PAGE - 101], buf[PAGE - 100]), (1, 1, 2));
        cache.read((1, 5), 100, &mut buf, filler(&calls)).unwrap();
        assert_eq!(calls.get(), 2, "nothing read the second time");
        assert_eq!(cache.stats(), (2, 2, 2));
        // 別のファイルは別のページ
        cache
            .read((1, 6), 0, &mut buf[..1], filler(&calls))
            .unwrap();
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn writes_update_cached_pages_and_truncate_drops_them() {
        let cache = PageCache::new(FakePhys::leak(), 16);
        let calls = core::cell::Cell::new(0);
        let mut buf = vec![0u8; 2 * PAGE];
        cache.read((1, 1), 0, &mut buf, filler(&calls)).unwrap();
        cache.write((1, 1), PAGE as u64 - 2, b"abcd");
        cache
            .read((1, 1), PAGE as u64 - 2, &mut buf[..4], filler(&calls))
            .unwrap();
        assert_eq!(&buf[..4], b"abcd");
        assert_eq!(calls.get(), 2, "still cached");
        // 切り詰め:2 ページ目は捨て、1 ページ目の残りは 0
        cache.truncate((1, 1), 10);
        assert_eq!(cache.stats().0, 1);
        cache
            .read((1, 1), 8, &mut buf[..4], filler(&calls))
            .unwrap();
        assert_eq!(&buf[..4], &[1, 1, 0, 0]);
        assert_eq!(calls.get(), 2);
        cache.forget_fs(1);
        assert_eq!(cache.stats().0, 0);
    }

    #[test]
    fn the_oldest_unmapped_page_goes_first() {
        let phys = FakePhys::leak();
        let cache = PageCache::new(phys, 2);
        let calls = core::cell::Cell::new(0);
        let mut b = [0u8; 1];
        let mut fill = filler(&calls);
        // ページ 0 はマップされている(参照を持ったまま)
        let mapped = cache.frame((1, 1), 0, |p| fill(0, p)).unwrap();
        cache.read((1, 1), PAGE as u64, &mut b, &mut fill).unwrap(); // ページ 1
        cache
            .read((1, 1), 2 * PAGE as u64, &mut b, &mut fill)
            .unwrap(); // ページ 2:1 を追い出す
        assert_eq!(cache.stats().0, 2);
        assert_eq!(calls.get(), 3);
        cache.read((1, 1), 0, &mut b, &mut fill).unwrap();
        assert_eq!(calls.get(), 3, "page 0 stayed because it is mapped");
        cache.read((1, 1), PAGE as u64, &mut b, &mut fill).unwrap();
        assert_eq!(calls.get(), 4, "page 1 was evicted");
        phys.release_frame(mapped);
        cache.forget_fs(1);
        assert_eq!(phys.live_frames(), 0, "every frame went back");
    }

    #[test]
    fn a_fault_reads_the_pages_around_it_at_once() {
        let phys = FakePhys::leak();
        let cache = PageCache::new(phys, 64);
        let reads = core::cell::Cell::new(0);
        // ファイルは 6 ページと少し。ページ 5 に触ると、4〜7 をまとめて読む(7 はファイルの外)
        let read = |first: u64, buf: &mut [u8]| {
            reads.set(reads.get() + 1);
            for (i, page) in buf.chunks_mut(PAGE).enumerate() {
                page.fill(first as u8 + i as u8);
            }
            Ok(((6 - first) as usize) * PAGE + 10)
        };
        let pa = cache.frame_around((1, 1), 5, 4, read).unwrap();
        assert_eq!(unsafe { *cache.ptr(pa) }, 5);
        phys.release_frame(pa);
        assert_eq!(reads.get(), 1);
        assert_eq!(cache.stats().0, 3, "pages 4, 5 and 6, not 7");
        // となりは、もうキャッシュにある
        let mut b = [0u8; 1];
        cache
            .read((1, 1), 4 * PAGE as u64, &mut b, |_, _| panic!("cached"))
            .unwrap();
        assert_eq!(b, [4]);
        cache.forget_fs(1);
        assert_eq!(phys.live_frames(), 0);
    }

    #[test]
    fn a_cache_with_no_room_still_reads() {
        // 入れたばかりのページが追い出されても、返したフレームは使える
        let phys = FakePhys::leak();
        let cache = PageCache::new(phys, 0);
        let calls = core::cell::Cell::new(0);
        let mut buf = [0u8; 8];
        for i in 0..3u64 {
            cache
                .read((1, 1), i * PAGE as u64, &mut buf, filler(&calls))
                .unwrap();
            assert_eq!(buf, [i as u8 + 1; 8]);
        }
        // 使っている最中のページは残るが、次に入れるときに追い出される
        assert_eq!(cache.stats().0, 1);
        cache.forget_fs(1);
        assert_eq!(phys.live_frames(), 0);
    }

    #[test]
    fn a_page_read_during_a_write_is_not_kept() {
        let cache = PageCache::new(FakePhys::leak(), 16);
        let mut buf = [0u8; 4];
        cache
            .read((1, 1), 0, &mut buf, |_, page| {
                page[..4].copy_from_slice(b"old!");
                // ディスクを読んでいる間に、ほかのコアが書いた
                cache.write((1, 1), 0, b"new!");
                Ok(())
            })
            .unwrap();
        assert_eq!(cache.stats().0, 0, "the stale page is not cached");
    }
}
