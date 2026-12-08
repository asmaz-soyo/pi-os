//! ブロックキャッシュ:最近読んだセクタをメモリに残し、同じセクタはディスクから読み直さない。
//!
//! 書き込みは 2 通り:
//! - write-through(`new`):ディスクにもすぐ書く。キャッシュにだけあってディスクにないデータはない
//! - write-back(`write_back`):メモリにだけ書いて「汚れた」印を付け、`flush` のときと、そのセクタを
//!   捨てるときにディスクに書く。同じセクタへの何度もの書き込みが 1 回になるが、`flush` の前に
//!   電源が切れると消える
//!
//! いっぱいになったら、一番長く使われていないセクタを捨てる(LRU)。

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use hal::block::{BLOCK_SIZE, BlockDevice, BlockError};

/// 読み損ねたときに、続けて読んでおくセクタの数(16KiB)。キャッシュの半分までにする
pub const READAHEAD: usize = 32;
/// 1 回の要求で書く、続いたセクタの数の上限(64KiB)
const MAX_RUN: usize = 128;

struct Entry {
    data: Box<[u8; BLOCK_SIZE]>,
    /// 最後に使った順番(大きいほど最近)
    used: u64,
    /// まだディスクに書いていない(write-back)
    dirty: bool,
    /// 最初に汚れた時刻(ナノ秒)
    dirty_since: u64,
}

pub struct CachedDevice {
    inner: Box<dyn BlockDevice>,
    capacity: usize,
    entries: BTreeMap<u64, Entry>,
    /// 使った順番 → セクタ。先頭が一番長く使われていないもの(捨てるものを全部見ずに選べる)
    order: BTreeMap<u64, u64>,
    clock: u64,
    write_back: bool,
    /// 今の時刻(ナノ秒)。テストでは差し替える
    now: fn() -> u64,
}

impl CachedDevice {
    /// `capacity` 個のセクタまで覚えておく
    pub fn new(inner: Box<dyn BlockDevice>, capacity: usize) -> Self {
        Self {
            inner,
            capacity: capacity.max(1),
            entries: BTreeMap::new(),
            order: BTreeMap::new(),
            clock: 0,
            write_back: false,
            now: crate::time::now_ns,
        }
    }

    /// 時刻の取り方を差し替える(テスト用)
    pub fn with_clock(self, now: fn() -> u64) -> Self {
        Self { now, ..self }
    }

    /// write-back のキャッシュ(書き込みは `flush` か、そのセクタを捨てるときにディスクへ)
    pub fn write_back(inner: Box<dyn BlockDevice>, capacity: usize) -> Self {
        Self {
            write_back: true,
            ..Self::new(inner, capacity)
        }
    }

    /// `lba` を今使ったことにする
    fn touch(&mut self, lba: u64) {
        self.clock += 1;
        let now = self.clock;
        if let Some(e) = self.entries.get_mut(&lba) {
            self.order.remove(&e.used);
            e.used = now;
            self.order.insert(now, lba);
        }
    }

    /// セクタを覚える。いっぱいなら、一番長く使われていないものを捨てる(汚れていれば書いてから)
    fn remember(
        &mut self,
        lba: u64,
        data: &[u8; BLOCK_SIZE],
        dirty: bool,
    ) -> Result<(), BlockError> {
        let now = (self.now)();
        if let Some(e) = self.entries.get_mut(&lba) {
            e.data.copy_from_slice(data);
            if dirty && !e.dirty {
                e.dirty_since = now;
            }
            e.dirty |= dirty;
            self.touch(lba);
            return Ok(());
        }
        // 捨てるもののバッファを使い回す(セクタごとに確保し直さない)
        let buffer = if self.entries.len() >= self.capacity {
            let (_, oldest) = self.order.pop_first().expect("cache is full");
            if self.entries.get(&oldest).is_some_and(|e| e.dirty) {
                // 汚れていれば、続いた汚れたセクタと一緒に 1 回で書く(大きなファイルの書き込みは続く)
                self.write_run_around(oldest)?;
            }
            let e = self.entries.remove(&oldest).expect("listed in order");
            Some(e.data)
        } else {
            None
        };
        let mut data_box = buffer.unwrap_or_else(|| Box::new([0; BLOCK_SIZE]));
        data_box.copy_from_slice(data);
        self.entries.insert(
            lba,
            Entry {
                data: data_box,
                used: 0,
                dirty,
                dirty_since: now,
            },
        );
        // 順番は 1 から数えるので、used: 0 は順番の表にない。touch で表に入る
        self.touch(lba);
        Ok(())
    }
}

impl CachedDevice {
    /// 汚れたセクタ `lba` を含む、続いた汚れたセクタの並びを 1 回で書き、きれいにする
    fn write_run_around(&mut self, lba: u64) -> Result<(), BlockError> {
        let dirty = |s: &Self, l: u64| s.entries.get(&l).is_some_and(|e| e.dirty);
        let mut start = lba;
        while start > 0 && lba - start + 1 < MAX_RUN as u64 && dirty(self, start - 1) {
            start -= 1;
        }
        let mut end = lba + 1;
        while ((end - start) as usize) < MAX_RUN && dirty(self, end) {
            end += 1;
        }
        self.write_range(start, end)
    }

    /// `start..end`(どれも汚れたセクタ)を 1 回で書き、きれいにする
    fn write_range(&mut self, start: u64, end: u64) -> Result<(), BlockError> {
        let mut buf = Vec::with_capacity((end - start) as usize * BLOCK_SIZE);
        for l in start..end {
            buf.extend_from_slice(&*self.entries[&l].data);
        }
        self.inner.write_blocks(start, &buf)?;
        for l in start..end {
            self.entries.get_mut(&l).expect("listed above").dirty = false;
        }
        Ok(())
    }

    /// 汚れたセクタのうち `pick` に当たるものを、続いた並びごとに書く(番号の順)
    fn write_dirty(&mut self, pick: impl Fn(&Entry) -> bool) -> Result<(), BlockError> {
        let lbas: Vec<u64> = self
            .entries
            .iter()
            .filter(|(_, e)| e.dirty && pick(e))
            .map(|(&l, _)| l)
            .collect();
        let mut i = 0;
        while i < lbas.len() {
            let mut j = i + 1;
            while j < lbas.len() && lbas[j] == lbas[j - 1] + 1 && j - i < MAX_RUN {
                j += 1;
            }
            self.write_range(lbas[i], lbas[j - 1] + 1)?;
            i = j;
        }
        Ok(())
    }
}

impl BlockDevice for CachedDevice {
    fn block_count(&self) -> u64 {
        self.inner.block_count()
    }

    fn read_block(&mut self, lba: u64, buf: &mut [u8; BLOCK_SIZE]) -> Result<(), BlockError> {
        if let Some(e) = self.entries.get(&lba) {
            buf.copy_from_slice(&*e.data);
            self.touch(lba);
            return Ok(());
        }
        // 先読み:続きのセクタも 1 回の要求で読んでおく(ディスクの終わりと、キャッシュの半分まで)
        let n = READAHEAD
            .min(self.capacity / 2)
            .max(1)
            .min((self.inner.block_count() - lba) as usize);
        let mut run = alloc::vec![0u8; n * BLOCK_SIZE];
        self.inner.read_blocks(lba, &mut run)?;
        buf.copy_from_slice(&run[..BLOCK_SIZE]);
        self.remember(lba, buf, false)?;
        for (i, chunk) in run.as_chunks::<BLOCK_SIZE>().0.iter().enumerate().skip(1) {
            let l = lba + i as u64;
            // もう覚えているもの(書いたばかりで汚れているかもしれない)は、そのまま
            if !self.entries.contains_key(&l) {
                self.remember(l, chunk, false)?;
            }
        }
        // 読んだセクタを、一番最近に使ったものにしておく(先読みの分で押し出されないように)
        self.touch(lba);
        Ok(())
    }

    /// 続いたセクタをまとめて読む(ページキャッシュに入れるファイルの中身など)。1 回の要求で
    /// ディスクから読み、キャッシュには入れない(大きな読み込みでメタデータを押し出さないように)。
    /// キャッシュにあるセクタ(書いたばかりで、まだディスクにないかもしれない)は、そちらを返す
    fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        let n = (buf.len() / BLOCK_SIZE) as u64;
        if n <= 1 {
            for (i, block) in buf.as_chunks_mut::<BLOCK_SIZE>().0.iter_mut().enumerate() {
                self.read_block(lba + i as u64, block)?;
            }
            return Ok(());
        }
        self.inner.read_blocks(lba, buf)?;
        for (l, e) in self.entries.range(lba..lba + n) {
            let at = ((l - lba) as usize) * BLOCK_SIZE;
            buf[at..at + BLOCK_SIZE].copy_from_slice(&*e.data);
        }
        Ok(())
    }

    fn write_block(&mut self, lba: u64, buf: &[u8; BLOCK_SIZE]) -> Result<(), BlockError> {
        if !self.write_back {
            self.inner.write_block(lba, buf)?;
        }
        self.remember(lba, buf, self.write_back)
    }

    /// 汚れたセクタを、番号の順に、続いた並びごとに 1 回でディスクへ書く
    fn flush(&mut self) -> Result<(), BlockError> {
        self.write_dirty(|_| true)?;
        self.inner.flush()
    }

    fn flush_older(&mut self, age_ns: u64) -> Result<(), BlockError> {
        let now = (self.now)();
        self.write_dirty(|e| now.saturating_sub(e.dirty_since) >= age_ns)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block::ramdisk::RamDisk;
    use std::boxed::Box;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 読んだ回数(と書いた回数)を数えるディスク
    struct Counting(RamDisk, Arc<AtomicUsize>);

    struct CountingWrites(RamDisk, Arc<AtomicUsize>);

    impl BlockDevice for CountingWrites {
        fn block_count(&self) -> u64 {
            self.0.block_count()
        }
        fn read_block(&mut self, lba: u64, buf: &mut [u8; BLOCK_SIZE]) -> Result<(), BlockError> {
            self.0.read_block(lba, buf)
        }
        fn write_block(&mut self, lba: u64, buf: &[u8; BLOCK_SIZE]) -> Result<(), BlockError> {
            self.1.fetch_add(1, Ordering::Relaxed);
            self.0.write_block(lba, buf)
        }
        /// 続いたセクタをまとめて書く要求も、1 回と数える
        fn write_blocks(&mut self, lba: u64, buf: &[u8]) -> Result<(), BlockError> {
            self.1.fetch_add(1, Ordering::Relaxed);
            self.0.write_blocks(lba, buf)
        }
    }

    fn write_back(capacity: usize) -> (CachedDevice, Arc<AtomicUsize>) {
        let writes = Arc::new(AtomicUsize::new(0));
        let dev = CachedDevice::write_back(
            Box::new(CountingWrites(RamDisk::new(64), writes.clone())),
            capacity,
        );
        (dev, writes)
    }

    #[test]
    fn write_back_keeps_writes_in_memory_until_flush() {
        let (mut dev, writes) = write_back(8);
        dev.write_block(1, &[1; BLOCK_SIZE]).unwrap();
        dev.write_block(1, &[2; BLOCK_SIZE]).unwrap(); // 同じセクタへの 2 回目
        dev.write_block(2, &[3; BLOCK_SIZE]).unwrap();
        assert_eq!(writes.load(Ordering::Relaxed), 0);
        let mut buf = [0u8; BLOCK_SIZE];
        dev.read_block(1, &mut buf).unwrap();
        assert_eq!(buf, [2; BLOCK_SIZE]);
        dev.flush().unwrap();
        assert_eq!(
            writes.load(Ordering::Relaxed),
            1,
            "sectors 1 and 2 are next to each other: one request"
        );
        dev.inner.read_block(1, &mut buf).unwrap();
        assert_eq!(buf, [2; BLOCK_SIZE]);
        dev.flush().unwrap();
        assert_eq!(writes.load(Ordering::Relaxed), 1, "nothing left to write");
    }

    static FAKE_NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    fn fake_now() -> u64 {
        FAKE_NOW.load(Ordering::Relaxed)
    }
    const SEC: u64 = 1_000_000_000;

    #[test]
    fn sectors_dirty_for_long_enough_are_written_in_the_background() {
        let writes = Arc::new(AtomicUsize::new(0));
        let mut dev = CachedDevice::write_back(
            Box::new(CountingWrites(RamDisk::new(64), writes.clone())),
            8,
        )
        .with_clock(fake_now);
        FAKE_NOW.store(0, Ordering::Relaxed);
        dev.write_block(1, &[1; BLOCK_SIZE]).unwrap();
        FAKE_NOW.store(3 * SEC, Ordering::Relaxed);
        dev.write_block(2, &[2; BLOCK_SIZE]).unwrap();
        // 書き直しても、最初に汚れた時刻は変わらない(書き続けると、いつまでも書かれないのを防ぐ)
        FAKE_NOW.store(4 * SEC, Ordering::Relaxed);
        dev.write_block(1, &[9; BLOCK_SIZE]).unwrap();
        dev.flush_older(5 * SEC).unwrap();
        assert_eq!(writes.load(Ordering::Relaxed), 0, "nothing is 5 s old yet");
        FAKE_NOW.store(6 * SEC, Ordering::Relaxed);
        dev.flush_older(5 * SEC).unwrap();
        assert_eq!(
            writes.load(Ordering::Relaxed),
            1,
            "sector 1 was dirtied at 0 s"
        );
        let mut buf = [0u8; BLOCK_SIZE];
        dev.inner.read_block(1, &mut buf).unwrap();
        assert_eq!(buf, [9; BLOCK_SIZE]);
        FAKE_NOW.store(9 * SEC, Ordering::Relaxed);
        dev.flush_older(5 * SEC).unwrap();
        assert_eq!(
            writes.load(Ordering::Relaxed),
            2,
            "sector 2 was dirtied at 3 s"
        );
    }

    #[test]
    fn flush_writes_each_run_of_dirty_sectors_in_one_request() {
        let (mut dev, writes) = write_back(16);
        for lba in [1, 2, 3, 10] {
            dev.write_block(lba, &[lba as u8; BLOCK_SIZE]).unwrap();
        }
        dev.flush().unwrap();
        assert_eq!(writes.load(Ordering::Relaxed), 2, "1-3 and 10");
        let mut buf = [0u8; BLOCK_SIZE];
        dev.inner.read_block(2, &mut buf).unwrap();
        assert_eq!(buf, [2; BLOCK_SIZE]);
    }

    #[test]
    fn dropping_a_dirty_sector_writes_its_dirty_neighbours_too() {
        let (mut dev, writes) = write_back(3);
        for lba in [1, 2, 3] {
            dev.write_block(lba, &[lba as u8; BLOCK_SIZE]).unwrap();
        }
        let mut buf = [0u8; BLOCK_SIZE];
        dev.read_block(40, &mut buf).unwrap(); // いっぱい:1 を捨てる。2 と 3 も一緒に書く
        assert_eq!(writes.load(Ordering::Relaxed), 1);
        for lba in [41, 42] {
            dev.read_block(lba, &mut buf).unwrap(); // 2 と 3 を捨てても、もう書かない
        }
        assert_eq!(writes.load(Ordering::Relaxed), 1);
        dev.inner.read_block(3, &mut buf).unwrap();
        assert_eq!(buf, [3; BLOCK_SIZE]);
    }

    #[test]
    fn a_dirty_sector_is_written_before_it_is_dropped() {
        let (mut dev, writes) = write_back(1);
        dev.write_block(1, &[7; BLOCK_SIZE]).unwrap();
        let mut buf = [0u8; BLOCK_SIZE];
        dev.read_block(2, &mut buf).unwrap(); // いっぱい:汚れた 1 を書いてから捨てる
        assert_eq!(writes.load(Ordering::Relaxed), 1);
        dev.inner.read_block(1, &mut buf).unwrap();
        assert_eq!(buf, [7; BLOCK_SIZE]);
    }

    impl BlockDevice for Counting {
        fn block_count(&self) -> u64 {
            self.0.block_count()
        }
        fn read_block(&mut self, lba: u64, buf: &mut [u8; BLOCK_SIZE]) -> Result<(), BlockError> {
            self.1.fetch_add(1, Ordering::Relaxed);
            self.0.read_block(lba, buf)
        }
        fn write_block(&mut self, lba: u64, buf: &[u8; BLOCK_SIZE]) -> Result<(), BlockError> {
            self.0.write_block(lba, buf)
        }
        /// 続いたセクタをまとめて読む要求も、1 回と数える
        fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), BlockError> {
            self.1.fetch_add(1, Ordering::Relaxed);
            self.0.read_blocks(lba, buf)
        }
    }

    #[test]
    fn a_miss_reads_the_following_sectors_in_the_same_request() {
        // 先読み:ディスクへの要求は重いので、続きのセクタも 1 回で読んでおく
        let (mut dev, reads) = cached(64);
        let mut buf = [0u8; BLOCK_SIZE];
        for lba in 5..5 + READAHEAD as u64 {
            dev.read_block(lba, &mut buf).unwrap();
            assert_eq!(buf, [lba as u8; BLOCK_SIZE]);
        }
        assert_eq!(reads.load(Ordering::Relaxed), 1);
        // ディスクの終わりを越えては読まない
        dev.read_block(63, &mut buf).unwrap();
        assert_eq!(buf, [63; BLOCK_SIZE]);
    }

    #[test]
    fn read_ahead_does_not_overwrite_newer_data_in_the_cache() {
        let writes = Arc::new(AtomicUsize::new(0));
        let mut dev = CachedDevice::write_back(
            Box::new(CountingWrites(RamDisk::new(64), writes.clone())),
            64,
        );
        dev.write_block(3, &[9; BLOCK_SIZE]).unwrap(); // 汚れたまま
        let mut buf = [0u8; BLOCK_SIZE];
        dev.read_block(2, &mut buf).unwrap(); // 3 も先読みの範囲
        dev.read_block(3, &mut buf).unwrap();
        assert_eq!(buf, [9; BLOCK_SIZE]);
    }

    fn cached(capacity: usize) -> (CachedDevice, Arc<AtomicUsize>) {
        let reads = Arc::new(AtomicUsize::new(0));
        let mut disk = RamDisk::new(64);
        for lba in 0..64u64 {
            disk.write_block(lba, &[lba as u8; BLOCK_SIZE]).unwrap();
        }
        (
            CachedDevice::new(Box::new(Counting(disk, reads.clone())), capacity),
            reads,
        )
    }

    #[test]
    fn a_long_read_goes_around_the_cache_in_one_request() {
        // ページキャッシュに入れるファイルの中身:1 回の要求で読み、キャッシュには入れない
        // (メタデータを押し出さないように)。キャッシュにある新しい中身は、そちらを返す
        let (mut dev, reads) = cached(64);
        let mut one = [0u8; BLOCK_SIZE];
        dev.read_block(12, &mut one).unwrap(); // 12〜43 が入る
        dev.write_block(12, &[99; BLOCK_SIZE]).unwrap();
        let before = reads.load(Ordering::Relaxed);
        let mut buf = alloc::vec![0u8; 16 * BLOCK_SIZE];
        dev.read_blocks(4, &mut buf).unwrap();
        assert_eq!(reads.load(Ordering::Relaxed) - before, 1, "one request");
        assert_eq!(buf[0], 4);
        assert_eq!(buf[8 * BLOCK_SIZE], 99, "the newer contents in the cache");
        assert_eq!(buf[15 * BLOCK_SIZE], 19);
        // 4〜11 はキャッシュに入っていない
        dev.read_block(4, &mut one).unwrap();
        assert_eq!(reads.load(Ordering::Relaxed) - before, 2);
    }

    #[test]
    fn a_sector_read_twice_comes_from_memory_the_second_time() {
        let (mut dev, reads) = cached(8);
        let mut buf = [0u8; BLOCK_SIZE];
        dev.read_block(5, &mut buf).unwrap();
        dev.read_block(5, &mut buf).unwrap();
        assert_eq!(buf, [5; BLOCK_SIZE]);
        assert_eq!(reads.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn writes_go_to_the_disk_and_the_cache() {
        let (mut dev, reads) = cached(8);
        let mut buf = [0u8; BLOCK_SIZE];
        dev.read_block(3, &mut buf).unwrap();
        dev.write_block(3, &[0xaa; BLOCK_SIZE]).unwrap();
        dev.read_block(3, &mut buf).unwrap();
        assert_eq!(buf, [0xaa; BLOCK_SIZE], "the cache holds the new data");
        assert_eq!(reads.load(Ordering::Relaxed), 1);
        // ディスクにも書かれている(書き込みはそのまま通す:write-through)
        dev.inner.read_block(3, &mut buf).unwrap();
        assert_eq!(buf, [0xaa; BLOCK_SIZE]);
    }

    #[test]
    fn the_least_recently_used_sector_is_dropped_when_full() {
        let (mut dev, reads) = cached(2);
        let mut buf = [0u8; BLOCK_SIZE];
        dev.read_block(1, &mut buf).unwrap();
        dev.read_block(2, &mut buf).unwrap();
        dev.read_block(1, &mut buf).unwrap(); // 1 を最近使った
        dev.read_block(3, &mut buf).unwrap(); // いっぱい:一番使っていない 2 を捨てる
        assert_eq!(reads.load(Ordering::Relaxed), 3);
        dev.read_block(1, &mut buf).unwrap();
        assert_eq!(reads.load(Ordering::Relaxed), 3, "1 is still cached");
        dev.read_block(2, &mut buf).unwrap();
        assert_eq!(reads.load(Ordering::Relaxed), 4, "2 was dropped");
        assert_eq!(buf, [2; BLOCK_SIZE]);
    }
}
