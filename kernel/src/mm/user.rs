//! プロセスのユーザー空間のメモリ。
//!
//! カーネルはユーザーのポインタを直接読み書きしない。必ず [`UserMemory::copy_from_user`] /
//! [`UserMemory::copy_to_user`] を通す。これらはページテーブルで「ユーザーの領域にマップされているか」
//! 「書き込みが許されているか」を確かめてから、フレームの中身を(カーネルの線形マップ経由で)読み書きする。
//! そのため、ユーザーが変なポインタを渡しても、カーネルはフォールトせずに `EFAULT` を返せる。

use crate::Errno;
use crate::mm::shared::SharedPages;
use crate::sync::SpinLock;
use alloc::boxed::Box;
use alloc::collections::BTreeSet;
use alloc::sync::Arc;
use alloc::vec::Vec;
use hal::addr::{PAGE_SIZE, VirtAddr};
use hal::mmu::{AddressSpace, MapError, MapFlags, PhysMemory};

/// ユーザー空間の上限(48 ビットの下半分)。
pub const USER_END: u64 = 0x0001_0000_0000_0000;

/// プロセス(スレッドのグループ)のユーザー空間。スレッドどうしは [`UserMemory::share`] で
/// 同じものを使う(Linux の CLONE_VM)。中身は最後の 1 つが捨てられたときに返す。
///
/// システムコールは割り込みを止めて動くので、1 つのシステムコールの途中でほかのスレッドに
/// 切り替わることはない(眠るときを除く)。だからロックは、メソッドごとに取れば足りる
pub struct UserMemory {
    inner: Arc<SpinLock<Space>>,
}

/// 中身:アドレス空間と、ヒープ(brk)・mmap の位置(スレッドで共有するもの)
struct Space {
    space: Box<dyn AddressSpace>,
    phys: &'static dyn PhysMemory,
    /// マップしたページ(解放のため)
    pages: BTreeSet<u64>,
    /// フレームをまだ用意していない範囲:PROT_NONE で予約しただけ(権限なし)か、名前のない mmap で
    /// 触ったときに用意する(デマンドページング。権限あり)。マップしたページ(`pages`)が優先する
    areas: Areas,
    /// コピーオンライトのページ:本当は書けるが、フレームをほかのアドレス空間と共有しているので
    /// 読み出し専用にしてある。書くときに [`Space::make_private`] で自分だけのフレームにする
    cow: BTreeSet<u64>,
    /// ヒープ(brk)の今の終わり
    brk: u64,
    /// 次に mmap で使うアドレス
    mmap_next: u64,
}

impl UserMemory {
    pub fn new(space: Box<dyn AddressSpace>, phys: &'static dyn PhysMemory) -> Self {
        Self::wrap(Space::new(space, phys))
    }

    fn wrap(space: Space) -> Self {
        Self {
            inner: Arc::new(SpinLock::new(space)),
        }
    }

    /// 同じユーザー空間をもう 1 つ持つ(スレッドを作るとき。CLONE_VM)
    pub fn share(&self) -> UserMemory {
        Self {
            inner: self.inner.clone(),
        }
    }

    /// ユーザー空間の目印(同じものを共有していれば同じ。futex の鍵に使う)
    pub fn id(&self) -> usize {
        Arc::as_ptr(&self.inner) as usize
    }

    pub fn brk(&self) -> u64 {
        self.inner.lock().brk
    }

    pub fn set_brk(&mut self, brk: u64) {
        self.inner.lock().brk = brk;
    }

    /// brk:ヒープの終わりを `addr` に動かし、新しい終わりを返す。`start` より下か `limit` 以上、
    /// 伸ばす先がほかのマップとぶつかる、メモリが足りない、のどれかなら動かさず、今の終わりを返す。
    /// 今の終わりを読む・ページをマップ(か外す)・終わりを書く、を 1 回のロックの中で済ませる
    /// (ほかのコアのスレッドが同時に動かしても、ページと終わりが食い違わない)
    pub fn move_brk(&mut self, start: u64, limit: u64, addr: u64) -> u64 {
        let up = |v: u64| (v + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        let mut s = self.inner.lock();
        let brk = s.brk;
        if addr < start || addr >= limit {
            return brk;
        }
        let (old_end, new_end) = (VirtAddr(up(brk)), VirtAddr(up(addr)));
        if new_end > old_end {
            if !s.is_free(old_end, new_end)
                || s.map_zeroed(old_end, new_end - old_end, MapFlags::USER_RW)
                    .is_err()
            {
                return brk;
            }
        } else if new_end < old_end {
            s.unmap(new_end, old_end - new_end);
        }
        s.brk = addr;
        addr
    }

    pub fn mmap_next(&self) -> u64 {
        self.inner.lock().mmap_next
    }

    pub fn set_mmap_next(&mut self, next: u64) {
        self.inner.lock().mmap_next = next;
    }

    pub fn map_zeroed(&mut self, va: VirtAddr, len: u64, flags: MapFlags) -> Result<(), Errno> {
        self.inner.lock().map_zeroed(va, len, flags)
    }

    /// mmap の場所を選ぶ:次に探す場所から、`len` バイト空いた所を探し、次に探す場所をその先
    /// (隣とくっつかないよう 1 ページ空ける)へ進める。ほかのコアのスレッドが同時に mmap しても
    /// 同じ場所を渡さないよう、探すのと進めるのを 1 回のロックの中で済ませる
    pub fn take_free_range(&mut self, len: u64) -> u64 {
        self.inner.lock().take_free_range(len)
    }

    /// 共有のマップ `old..old + old_size` の大きさを `new_size` に変える(mremap)。同じ中身を
    /// 新しい範囲にマップし直すだけ(フレームは中身が持っているので、写さない)。伸ばせなければ
    /// `may_move` のとき別の場所へ動かす。戻り値は新しい場所
    pub fn remap_shared(
        &mut self,
        old: VirtAddr,
        old_size: u64,
        new_size: u64,
        may_move: bool,
    ) -> Result<u64, Errno> {
        self.inner
            .lock()
            .remap_shared(old.0, old_size, new_size, may_move)
    }

    /// mremap で、`tail` から `len` バイトがまだ空いていれば、そこを `flags` の「触ったら用意する
    /// 範囲」にして true(確かめるのと取るのを 1 回のロックで)。次の mmap は伸ばした所を渡さない
    pub fn grow_in_place(
        &mut self,
        tail: VirtAddr,
        len: u64,
        flags: MapFlags,
    ) -> Result<bool, Errno> {
        let mut s = self.inner.lock();
        if !s.is_free(tail, tail + len) {
            return Ok(false);
        }
        s.map_lazy(tail, len, flags)?;
        let end = (tail + len).0 + PAGE_SIZE;
        if s.mmap_next < end {
            s.mmap_next = end;
        }
        Ok(true)
    }

    pub fn unmap(&mut self, va: VirtAddr, len: u64) {
        self.inner.lock().unmap(va, len)
    }

    pub fn protect(&mut self, va: VirtAddr, len: u64, flags: MapFlags) -> Result<(), Errno> {
        self.inner.lock().protect(va, len, Some(flags))
    }

    /// `va` から `len` バイトを触れなくする(PROT_NONE)。フレームと中身はそのまま
    pub fn protect_none(&mut self, va: VirtAddr, len: u64) -> Result<(), Errno> {
        self.inner.lock().protect(va, len, None)
    }

    /// PROT_NONE で予約する(mprotect で使えるようになる)
    pub fn reserve(&mut self, va: VirtAddr, len: u64) {
        self.inner.lock().reserve(va, len)
    }

    /// 中身を捨て、0 のページにする(madvise の MADV_DONTNEED)
    pub fn discard(&mut self, va: VirtAddr, len: u64) -> Result<(), Errno> {
        self.inner.lock().discard(va, len)
    }

    pub fn phys(&self) -> &'static dyn PhysMemory {
        self.inner.lock().phys
    }

    /// 同じ中身・同じ権限のユーザー空間を `space` に作る(fork 用。コピーオンライトで、共有はしない)
    pub fn fork(&mut self, space: Box<dyn AddressSpace>) -> Result<UserMemory, Errno> {
        Ok(Self::wrap(self.inner.lock().fork(space)?))
    }

    /// ページ `va` にフレームがあるか(触ったら用意するだけのページは false)
    pub fn is_backed(&self, va: VirtAddr) -> bool {
        self.inner.lock().pages.contains(&va.align_down().0)
    }

    /// ページ `va` の権限(何もなければ None)
    pub fn flags_at(&mut self, va: VirtAddr) -> Option<MapFlags> {
        self.inner.lock().flags_at(va)
    }

    /// `start..end` が空いているか(mremap がその場で伸ばせるか)
    pub fn is_free(&self, start: VirtAddr, end: VirtAddr) -> bool {
        self.inner.lock().is_free(start, end)
    }

    /// 触ったときに 0 のページを用意する範囲にする(名前のない mmap)
    pub fn map_lazy(&mut self, va: VirtAddr, len: u64, flags: MapFlags) -> Result<(), Errno> {
        self.inner.lock().map_lazy(va, len, flags)
    }

    /// `va` から `len` バイトを、共有の中身 `obj` の `first` ページ目からの共有のマップにする
    /// (MAP_SHARED)。フレームは触ったときに `obj` からもらう
    pub fn map_shared(
        &mut self,
        va: VirtAddr,
        len: u64,
        flags: MapFlags,
        obj: Arc<dyn SharedPages>,
        first: u64,
    ) -> Result<(), Errno> {
        self.inner.lock().map_shared(va, len, flags, obj, first)
    }

    /// `va` から `len` バイトを、`obj` のページ `first` からの中身を写して使う範囲にする
    /// (MAP_PRIVATE のファイル、ELF のセグメント。デマンドページング:触ったページだけ中身から
    /// 取り、書いたページだけ写す)
    pub fn map_private(
        &mut self,
        va: VirtAddr,
        len: u64,
        flags: MapFlags,
        obj: Arc<dyn SharedPages>,
        first: u64,
    ) -> Result<(), Errno> {
        self.inner.lock().map_private(va, len, flags, obj, first)
    }

    /// `va` のページが共有のマップか(mremap は共有のマップを動かせない)
    pub fn is_shared(&self, va: VirtAddr) -> bool {
        self.inner.lock().areas.is_shared(va.align_down().0)
    }

    /// ユーザーが触って翻訳のフォールトになった(触ったら用意するページなら用意して true)
    pub fn page_fault(&mut self, va: VirtAddr, write: bool) -> bool {
        crate::counters::timed(crate::counters::Event::PageFault, va.0, || {
            self.inner.lock().page_fault(va, write)
        })
    }

    /// ユーザーの書き込みが権限のフォールトになった(コピーオンライトなら写して true)
    pub fn write_fault(&mut self, va: VirtAddr) -> bool {
        crate::counters::timed(crate::counters::Event::CowFault, va.0, || {
            self.inner.lock().write_fault(va)
        })
    }

    pub fn is_mapped(&self, va: VirtAddr) -> bool {
        self.inner.lock().is_mapped(va)
    }

    /// ユーザーの `va` から `buf.len()` バイトを読む。
    pub fn copy_from_user(&mut self, va: VirtAddr, buf: &mut [u8]) -> Result<(), Errno> {
        self.inner.lock().copy_from_user(va, buf)
    }

    /// ユーザーの `va` に `data` を書く。書き込みが許されたページだけ。
    pub fn copy_to_user(&mut self, va: VirtAddr, data: &[u8]) -> Result<(), Errno> {
        self.inner.lock().copy_to_user(va, data)
    }

    /// プログラムの読み込み用:読み出し専用のページにも書ける。
    pub fn load(&mut self, va: VirtAddr, data: &[u8]) -> Result<(), Errno> {
        self.inner.lock().load(va, data)
    }

    /// NUL で終わる文字列を読む(NUL は含めない)。`max` バイト以内に NUL がなければ `ENAMETOOLONG`。
    pub fn read_cstr(&mut self, va: VirtAddr, max: usize) -> Result<Vec<u8>, Errno> {
        self.inner.lock().read_cstr(va, max)
    }

    /// このアドレス空間を CPU に設定する。
    pub fn activate(&mut self) {
        self.inner.lock().activate()
    }
}

/// PROT_NONE のページの権限:ユーザーからは読むことも書くこともできない
const NO_ACCESS: MapFlags = MapFlags {
    write: false,
    exec: false,
    user: false,
    device: false,
};

/// 共有のマップの中身と、範囲の先頭のページがその何ページ目か
type Backing = Option<(Arc<dyn SharedPages>, u64)>;

/// ページの範囲:終わり、権限(None なら予約しただけ:PROT_NONE)、中身(共有のマップ、
/// またはファイルの private なマップ)
#[derive(Clone)]
struct Area {
    end: u64,
    flags: Option<MapFlags>,
    shared: Backing,
    /// 中身を写して使う(MAP_PRIVATE のファイル、ELF のセグメント)。触ると中身のフレームを
    /// 読み出し専用でマップし、書くと写す。false なら共有のマップ(みんなが同じフレームに書く)
    private: bool,
}

/// ページの範囲の表:始まり → 範囲
#[derive(Default, Clone)]
struct Areas(alloc::collections::BTreeMap<u64, Area>);

impl Areas {
    /// ページ `page` を含む範囲
    fn area(&self, page: u64) -> Option<(u64, &Area)> {
        self.0
            .range(..=page)
            .next_back()
            .filter(|(_, a)| page < a.end)
            .map(|(s, a)| (*s, a))
    }

    /// ページ `page` を含む範囲の権限
    fn get(&self, page: u64) -> Option<Option<MapFlags>> {
        self.area(page).map(|(_, a)| a.flags)
    }

    /// ページ `page` が共有のマップなら、その中身と、中身の何ページ目か
    fn shared(&self, page: u64) -> Option<(Arc<dyn SharedPages>, u64)> {
        let (start, area) = self.area(page)?;
        let (obj, first) = area.shared.as_ref()?;
        Some((obj.clone(), first + (page - start) / PAGE_SIZE))
    }

    /// 共有のマップか(private なファイルのマップは違う)
    fn is_shared(&self, page: u64) -> bool {
        self.area(page)
            .is_some_and(|(_, a)| a.shared.is_some() && !a.private)
    }

    /// 中身のある範囲か(共有でも private でも)。MADV_DONTNEED のあと、触り直すと中身から取る
    fn is_backed(&self, page: u64) -> bool {
        self.area(page).is_some_and(|(_, a)| a.shared.is_some())
    }

    /// 中身を写して使う範囲か
    fn is_private_backed(&self, page: u64) -> bool {
        self.area(page)
            .is_some_and(|(_, a)| a.shared.is_some() && a.private)
    }

    /// `start..end` を表から外す(またがる範囲は切る。切った後ろの方は、共有の中身の
    /// ページの番号を進める)
    fn remove(&mut self, start: u64, end: u64) {
        let overlapping: Vec<(u64, Area)> = self
            .0
            .range(..end)
            .filter(|(_, a)| a.end > start)
            .map(|(s, a)| (*s, a.clone()))
            .collect();
        for (s, a) in overlapping {
            self.0.remove(&s);
            if s < start {
                self.0.insert(
                    s,
                    Area {
                        end: start,
                        ..a.clone()
                    },
                );
            }
            if a.end > end {
                let shared = a
                    .shared
                    .map(|(obj, first)| (obj, first + (end - s) / PAGE_SIZE));
                self.0.insert(end, Area { shared, ..a });
            }
        }
    }

    /// `start..end` を権限 `flags` の範囲にする(前の範囲は上書き)
    fn insert(&mut self, start: u64, end: u64, flags: Option<MapFlags>) {
        self.insert_backed(start, end, flags, None);
    }

    fn insert_backed(&mut self, start: u64, end: u64, flags: Option<MapFlags>, shared: Backing) {
        self.insert_area(start, end, flags, shared, false);
    }

    fn insert_area(
        &mut self,
        start: u64,
        end: u64,
        flags: Option<MapFlags>,
        shared: Backing,
        private: bool,
    ) {
        self.remove(start, end);
        if start < end {
            self.0.insert(
                start,
                Area {
                    end,
                    flags,
                    shared,
                    private,
                },
            );
        }
    }

    /// `start..end` の権限を `flags` に変える。共有のマップの範囲は、中身をそのままにする。
    /// 範囲のない所は、権限 `flags` の名前のない範囲にする
    fn set_flags(&mut self, start: u64, end: u64, flags: Option<MapFlags>) {
        let pieces: Vec<(u64, Area)> = self
            .0
            .range(..end)
            .filter(|(_, a)| a.end > start)
            .map(|(s, a)| (*s, a.clone()))
            .collect();
        let mut covered: Vec<(u64, u64, Backing, bool)> = Vec::new();
        for (s, a) in pieces {
            let (from, to) = (s.max(start), a.end.min(end));
            let shared = a
                .shared
                .map(|(obj, first)| (obj, first + (from - s) / PAGE_SIZE));
            covered.push((from, to, shared, a.private));
        }
        self.insert(start, end, flags);
        for (from, to, shared, private) in covered {
            if shared.is_some() {
                self.insert_area(from, to, flags, shared, private);
            }
        }
    }
}

impl Space {
    fn new(space: Box<dyn AddressSpace>, phys: &'static dyn PhysMemory) -> Self {
        Self {
            space,
            phys,
            pages: BTreeSet::new(),
            areas: Areas::default(),
            cow: BTreeSet::new(),
            brk: 0,
            mmap_next: 0,
        }
    }

    /// `va` から `len` バイトを予約する(PROT_NONE の mmap。ページはまだ用意しない)
    fn reserve(&mut self, va: VirtAddr, len: u64) {
        let (start, end) = (va.align_down().0, (va + len).align_up().0);
        self.areas.insert(start, end, None);
    }

    /// `va` から `len` バイトを、触ったときに 0 のページを用意する範囲にする(名前のない mmap。
    /// デマンドページング:フレームは触ったページの分だけ使う)
    pub fn map_lazy(&mut self, va: VirtAddr, len: u64, flags: MapFlags) -> Result<(), Errno> {
        let (start, end) = (va.align_down().0, (va + len).align_up().0);
        if end > USER_END || end < start {
            return Err(Errno::EINVAL);
        }
        // ユーザーから触れない権限(PROT_NONE のページを mremap で動かしたとき)は、予約にする
        self.areas.insert(start, end, flags.user.then_some(flags));
        Ok(())
    }

    fn take_free_range(&mut self, len: u64) -> u64 {
        let mut start = self.mmap_next;
        while !self.is_free(VirtAddr(start), VirtAddr(start + len)) {
            start += PAGE_SIZE;
        }
        self.mmap_next = start + len + PAGE_SIZE;
        start
    }

    fn remap_shared(
        &mut self,
        old: u64,
        old_size: u64,
        new_size: u64,
        may_move: bool,
    ) -> Result<u64, Errno> {
        let (obj, first) = self.areas.shared(old).ok_or(Errno::EFAULT)?;
        let flags = self.areas.get(old).flatten().ok_or(Errno::EFAULT)?;
        if new_size <= old_size {
            self.unmap(VirtAddr(old + new_size), old_size - new_size);
            return Ok(old);
        }
        let tail = old + old_size;
        if self.is_free(VirtAddr(tail), VirtAddr(old + new_size)) {
            self.areas
                .insert_backed(old, old + new_size, Some(flags), Some((obj, first)));
            self.mmap_next = self.mmap_next.max(old + new_size + PAGE_SIZE);
            return Ok(old);
        }
        if !may_move {
            return Err(Errno::ENOMEM);
        }
        let dest = self.take_free_range(new_size);
        self.areas
            .insert_backed(dest, dest + new_size, Some(flags), Some((obj, first)));
        self.unmap(VirtAddr(old), old_size);
        Ok(dest)
    }

    fn map_shared(
        &mut self,
        va: VirtAddr,
        len: u64,
        flags: MapFlags,
        obj: Arc<dyn SharedPages>,
        first: u64,
    ) -> Result<(), Errno> {
        let (start, end) = (va.align_down().0, (va + len).align_up().0);
        if end > USER_END || end < start {
            return Err(Errno::EINVAL);
        }
        self.areas
            .insert_backed(start, end, Some(flags), Some((obj, first)));
        Ok(())
    }

    fn map_private(
        &mut self,
        va: VirtAddr,
        len: u64,
        flags: MapFlags,
        obj: Arc<dyn SharedPages>,
        first: u64,
    ) -> Result<(), Errno> {
        let (start, end) = (va.align_down().0, (va + len).align_up().0);
        if end > USER_END || end < start {
            return Err(Errno::EINVAL);
        }
        self.areas
            .insert_area(start, end, Some(flags), Some((obj, first)), true);
        Ok(())
    }

    /// まだフレームのない、触ったら用意するページ `page` にフレームを用意してマップする。
    /// 共有のマップなら中身からもらい、そうでなければ 0 のフレーム。
    /// private な中身なら、中身のフレームを読み出し専用でマップし、書けるならコピーオンライトにする
    fn fault_in(&mut self, page: VirtAddr) -> Result<(), Errno> {
        let Some(Some(flags)) = self.areas.get(page.0) else {
            return Err(Errno::EFAULT);
        };
        let private = self.areas.is_private_backed(page.0);
        let frame = match self.areas.shared(page.0) {
            Some((obj, index)) => obj.frame(index)?,
            None => self.phys.alloc_frame().ok_or(Errno::ENOMEM)?,
        };
        let mapped = MapFlags {
            write: flags.write && !private,
            ..flags
        };
        if self.space.map_page(page, frame, mapped).is_err() {
            self.phys.release_frame(frame);
            return Err(Errno::ENOMEM);
        }
        self.pages.insert(page.0);
        if private && flags.write {
            self.cow.insert(page.0);
        }
        Ok(())
    }

    /// ユーザーが触って翻訳のフォールトになった:触ったら用意するページなら用意して true
    /// (命令をやり直せばよい)。そうでなければ(権限が足りない、何もない場所)false
    pub fn page_fault(&mut self, va: VirtAddr, write: bool) -> bool {
        let page = va.align_down();
        if self.pages.contains(&page.0) {
            // もうある:同じページに触ったほかのコアのスレッドが、先に用意した。
            // 今のマップでこの触り方が許されるなら、やり直せばよい
            return self.permits(page, write);
        }
        match self.areas.get(page.0) {
            Some(Some(flags)) if !write || flags.write => {
                if self.fault_in(page).is_err() {
                    return false;
                }
                // private な中身に書いた:すぐ写す(もう一度フォールトさせない)
                !(write && self.cow.contains(&page.0)) || self.make_private(page).is_ok()
            }
            _ => false,
        }
    }

    /// `va` から `len` バイトを 0 で埋めたページでマップする。既にマップされているページはそのまま使う。
    pub fn map_zeroed(&mut self, va: VirtAddr, len: u64, flags: MapFlags) -> Result<(), Errno> {
        let start = va.align_down();
        let end = (va + len).align_up();
        if end.0 > USER_END || end < start {
            return Err(Errno::EINVAL);
        }
        let mut page = start;
        // この呼び出しで新しくマップしたページ(途中で失敗したら返す:フレームを漏らさない)
        let mut added = Vec::new();
        while page < end {
            if !self.pages.contains(&page.0) {
                let mapped = match self.phys.alloc_frame() {
                    None => Err(Errno::ENOMEM),
                    Some(frame) => match self.space.map_page(page, frame, flags) {
                        Ok(()) => Ok(()),
                        Err(e) => {
                            self.phys.release_frame(frame);
                            Err(match e {
                                MapError::OutOfMemory => Errno::ENOMEM,
                                _ => Errno::EINVAL,
                            })
                        }
                    },
                };
                if let Err(e) = mapped {
                    for p in added {
                        self.unmap(VirtAddr(p), PAGE_SIZE);
                    }
                    return Err(e);
                }
                self.pages.insert(page.0);
                added.push(page.0);
            }
            page = page + PAGE_SIZE;
        }
        Ok(())
    }

    /// `va` から `len` バイトのマッピングを外し、フレームを返す。
    pub fn unmap(&mut self, va: VirtAddr, len: u64) {
        let (start, end) = (va.align_down().0, (va + len).align_up().0);
        self.areas.remove(start, end);
        let mapped: Vec<u64> = self.pages.range(start..end).copied().collect();
        for page in mapped {
            self.cow.remove(&page);
            self.pages.remove(&page);
            if let Some(frame) = self.space.unmap_page(VirtAddr(page)) {
                self.phys.release_frame(frame);
            }
        }
    }

    /// `va` から `len` バイトのページの属性を変える。マップ済みのページは中身をそのままに、
    /// 予約しただけのページは 0 のページを用意する。どちらでもないページがあれば ENOMEM(Linux と同じ)
    fn protect(&mut self, va: VirtAddr, len: u64, flags: Option<MapFlags>) -> Result<(), Errno> {
        let start = va.align_down();
        let end = (va + len).align_up();
        // マップしたページか、予約・触ったら用意する範囲でなければ ENOMEM(Linux と同じ)
        let mut page = start;
        while page < end {
            if !self.pages.contains(&page.0) && self.areas.get(page.0).is_none() {
                return Err(Errno::ENOMEM);
            }
            page = page + PAGE_SIZE;
        }
        // まだフレームのない所は、権限を変えた「触ったら用意する範囲」にする(フレームは要らない)。
        // 共有のマップの範囲は、中身をそのままに権限だけ変える
        self.areas.set_flags(start.0, end.0, flags);
        let mapped: Vec<u64> = self.pages.range(start.0..end.0).copied().collect();
        for page in mapped {
            let page = VirtAddr(page);
            let Some(flags) = flags else {
                // PROT_NONE:フレームは残し、ユーザーから触れない権限でマップし直す。
                // コピーオンライトの印も外す(書き込みのフォールトで書けるようにしないため。
                // 戻すときに、まだ共有していればまたコピーオンライトにする)
                let (frame, _) = self.space.translate(page).ok_or(Errno::EFAULT)?;
                self.remap(page, frame, NO_ACCESS)?;
                self.cow.remove(&page.0);
                continue;
            };
            {
                let (frame, _) = self.space.translate(page).ok_or(Errno::EFAULT)?;
                // 共有しているフレームを書けるようにするなら、コピーオンライトのままにする
                // (書いたときに写す。共有の相手のページは変えない)
                // (共有のマップは、共有しているのが正しいのでそのまま書けるようにする)
                let shared =
                    flags.write && self.phys.ref_count(frame) > 1 && !self.areas.is_shared(page.0);
                let mapped = MapFlags {
                    write: flags.write && !shared,
                    ..flags
                };
                self.remap(page, frame, mapped)?;
                if shared {
                    self.cow.insert(page.0);
                } else {
                    self.cow.remove(&page.0);
                }
            }
        }
        Ok(())
    }

    /// `va` から `len` バイトの中身を捨てる(MADV_DONTNEED)。Linux と同じく、フレームを返して
    /// 「触ったら 0 のページを用意する」に戻す(共有の相手のページは変わらない:参照を減らすだけ)。
    /// マップも予約もされていないページがあれば、ほかのページは捨ててから ENOMEM を返す
    pub fn discard(&mut self, va: VirtAddr, len: u64) -> Result<(), Errno> {
        let (start, end) = (va.align_down().0, (va + len).align_up().0);
        let mut hole = false;
        let mut page = start;
        while page < end {
            if !self.pages.contains(&page) && self.areas.get(page).is_none() {
                hole = true;
            }
            page += PAGE_SIZE;
        }
        let mapped: Vec<u64> = self.pages.range(start..end).copied().collect();
        for page in mapped {
            let va = VirtAddr(page);
            let (frame, flags) = self.space.translate(va).ok_or(Errno::EFAULT)?;
            let logical = MapFlags {
                write: flags.write || self.cow.contains(&page),
                ..flags
            };
            self.cow.remove(&page);
            self.pages.remove(&page);
            self.space.unmap_page(va);
            self.phys.release_frame(frame);
            // 中身のある範囲は、このアドレス空間から外すだけ(触り直すと中身から取る。
            // private なファイルのマップは、書いたものを捨ててファイルの中身に戻る)。
            // 触れなくしてあったページ(PROT_NONE)は、触れないまま
            if !self.areas.is_backed(page) {
                let logical = logical.user.then_some(logical);
                self.areas.insert(page, page + PAGE_SIZE, logical);
            }
        }
        if hole { Err(Errno::ENOMEM) } else { Ok(()) }
    }

    /// 同じ中身・同じ権限のユーザー空間を `space` に作る(fork 用)。コピーオンライト:
    /// フレームは写さずに共有し(参照を 1 つ増やす)、書けるページは親子とも読み出し専用にして
    /// `cow` に入れる。どちらかが書いたときに、そのページだけを写す
    fn fork(&mut self, space: Box<dyn AddressSpace>) -> Result<Space, Errno> {
        let mut child = Space::new(space, self.phys);
        child.brk = self.brk;
        child.mmap_next = self.mmap_next;
        child.areas = self.areas.clone();
        let pages: Vec<u64> = self.pages.iter().copied().collect();
        for page in pages {
            let va = VirtAddr(page);
            let (frame, flags) = self.space.translate(va).ok_or(Errno::EFAULT)?;
            if self.areas.is_shared(page) {
                // 共有のマップ:同じフレームを、同じ権限で(コピーオンライトにしない)
                self.phys.add_ref(frame);
                if child.space.map_page(va, frame, flags).is_err() {
                    self.phys.release_frame(frame);
                    return Err(Errno::ENOMEM);
                }
                child.pages.insert(page);
                continue;
            }
            let writable = flags.write || self.cow.contains(&page);
            let shared = MapFlags {
                write: false,
                ..flags
            };
            self.phys.add_ref(frame);
            if child.space.map_page(va, frame, shared).is_err() {
                self.phys.release_frame(frame);
                return Err(Errno::ENOMEM);
            }
            child.pages.insert(page);
            if writable {
                child.cow.insert(page);
                if flags.write {
                    self.remap(va, frame, shared)?;
                }
                self.cow.insert(page);
            }
        }
        Ok(child)
    }

    /// ユーザーが書こうとして権限のフォールトになった:コピーオンライトのページなら自分だけの
    /// フレームにして書けるようにし、true(命令をやり直せばよい)。そうでなければ false(本当の誤り)
    pub fn write_fault(&mut self, va: VirtAddr) -> bool {
        let page = va.align_down();
        if self.cow.contains(&page.0) {
            return self.make_private(page).is_ok();
        }
        // ほかのコアのスレッドが先に写して、もう書ける
        self.permits(page, true)
    }

    /// `page` が今マップされていて、`write` の触り方が許されているか
    fn permits(&mut self, page: VirtAddr, write: bool) -> bool {
        self.space
            .translate(page)
            .is_some_and(|(_, flags)| flags.user && (!write || flags.write))
    }

    /// `page` のフレームを、このアドレス空間だけのものにして返す。ほかと共有していれば写す。
    /// コピーオンライトのページは、書けるようにする
    fn make_private(&mut self, page: VirtAddr) -> Result<hal::addr::PhysAddr, Errno> {
        let (frame, flags) = self.space.translate(page).ok_or(Errno::EFAULT)?;
        let wanted = MapFlags {
            write: flags.write || self.cow.contains(&page.0),
            ..flags
        };
        let frame = if self.phys.ref_count(frame) > 1 {
            let copy = self.phys.alloc_frame().ok_or(Errno::ENOMEM)?;
            // SAFETY: どちらもこのカーネルが持つ 4KiB のフレーム
            unsafe {
                core::ptr::copy_nonoverlapping(
                    self.phys.frame_ptr(frame),
                    self.phys.frame_ptr(copy),
                    PAGE_SIZE as usize,
                );
            }
            if let Err(e) = self.remap(page, copy, wanted) {
                self.phys.release_frame(copy);
                return Err(e);
            }
            self.phys.release_frame(frame); // 共有の相手の分は残る
            copy
        } else {
            // もう自分しか使っていない:写さずに、権限だけ戻す
            if wanted.write != flags.write {
                self.remap(page, frame, wanted)?;
            }
            frame
        };
        self.cow.remove(&page.0);
        Ok(frame)
    }

    /// マップをし直す(同じページに、別のフレームか別の権限で)。TLB は unmap_page が無効にする
    fn remap(
        &mut self,
        page: VirtAddr,
        frame: hal::addr::PhysAddr,
        flags: MapFlags,
    ) -> Result<(), Errno> {
        self.space.unmap_page(page);
        self.space
            .map_page(page, frame, flags)
            .map_err(|_| Errno::ENOMEM)
    }

    pub fn is_mapped(&self, va: VirtAddr) -> bool {
        let page = va.align_down().0;
        self.pages.contains(&page) || matches!(self.areas.get(page), Some(Some(_)))
    }

    /// ページ `va` の(本当の)権限。コピーオンライトのページは書ける。何もなければ None
    pub fn flags_at(&mut self, va: VirtAddr) -> Option<MapFlags> {
        let page = va.align_down();
        if self.pages.contains(&page.0) {
            let (_, flags) = self.space.translate(page)?;
            return Some(MapFlags {
                write: flags.write || self.cow.contains(&page.0),
                ..flags
            });
        }
        self.areas.get(page.0).flatten()
    }

    /// `start..end` に、マップしたページも、予約や触ったら用意する範囲もないか
    pub fn is_free(&self, start: VirtAddr, end: VirtAddr) -> bool {
        self.pages.range(start.0..end.0).next().is_none()
            && !self.areas.0.range(..end.0).any(|(_, a)| a.end > start.0)
    }

    /// ユーザーのアドレス `va` を含むページの中身と、その中の位置。権限を確かめる。
    fn page_slice(&mut self, va: VirtAddr, write: bool) -> Result<(*mut u8, usize), Errno> {
        if va.0 >= USER_END {
            return Err(Errno::EFAULT);
        }
        if !self.pages.contains(&va.align_down().0)
            && matches!(self.areas.get(va.align_down().0), Some(Some(_)))
        {
            // まだフレームのないページ:ユーザーが触ったときと同じく、ここで用意する
            self.fault_in(va.align_down())?;
        }
        if write && self.cow.contains(&va.align_down().0) {
            // カーネルがユーザーの代わりに書く:コピーオンライトのページは先に写す
            // (用意したばかりの、ファイルを写して使うページもここで写す)
            self.make_private(va.align_down())?;
        }
        let (pa, flags) = self.space.translate(va).ok_or(Errno::EFAULT)?;
        if !flags.user || (write && !flags.write) {
            return Err(Errno::EFAULT);
        }
        let page = hal::addr::PhysAddr(pa.0 & !(PAGE_SIZE - 1));
        let offset = (pa.0 & (PAGE_SIZE - 1)) as usize;
        // SAFETY: page はこのアドレス空間にマップされたフレーム
        Ok((unsafe { self.phys.frame_ptr(page) }, offset))
    }

    /// ページをまたぐ読み書きを、ページごとに分けて行う。
    fn each_chunk(
        &mut self,
        va: VirtAddr,
        len: usize,
        write: bool,
        mut f: impl FnMut(*mut u8, usize, usize),
    ) -> Result<(), Errno> {
        let mut done = 0;
        while done < len {
            let (base, offset) = self.page_slice(va + done as u64, write)?;
            let n = (PAGE_SIZE as usize - offset).min(len - done);
            // SAFETY: base は 4KiB のフレーム、offset + n <= 4KiB
            f(unsafe { base.add(offset) }, done, n);
            done += n;
        }
        Ok(())
    }

    /// ユーザーの `va` から `buf.len()` バイトを読む。
    pub fn copy_from_user(&mut self, va: VirtAddr, buf: &mut [u8]) -> Result<(), Errno> {
        let len = buf.len();
        self.each_chunk(va, len, false, |src, done, n| {
            // SAFETY: src は n バイト読めるフレームの中
            unsafe { core::ptr::copy_nonoverlapping(src, buf[done..].as_mut_ptr(), n) };
        })
    }

    /// ユーザーの `va` に `data` を書く。書き込みが許されたページだけ。
    pub fn copy_to_user(&mut self, va: VirtAddr, data: &[u8]) -> Result<(), Errno> {
        self.each_chunk(va, data.len(), true, |dst, done, n| {
            // SAFETY: dst は n バイト書けるフレームの中
            unsafe { core::ptr::copy_nonoverlapping(data[done..].as_ptr(), dst, n) };
        })
    }

    /// プログラムの読み込み用:読み出し専用のページにも書ける。
    pub fn load(&mut self, va: VirtAddr, data: &[u8]) -> Result<(), Errno> {
        // 読み出し専用でも書くので、共有しているフレームは先に自分だけのものに
        let mut page = va.align_down();
        while page < (va + data.len() as u64).align_up() {
            if self.pages.contains(&page.0) {
                let (frame, _) = self.space.translate(page).ok_or(Errno::EFAULT)?;
                if self.phys.ref_count(frame) > 1 {
                    self.make_private(page)?;
                }
            }
            page = page + PAGE_SIZE;
        }
        self.each_chunk(va, data.len(), false, |dst, done, n| {
            // SAFETY: dst は n バイト書けるフレームの中(カーネルの線形マップ経由)
            unsafe { core::ptr::copy_nonoverlapping(data[done..].as_ptr(), dst, n) };
        })
    }

    /// NUL で終わる文字列を読む(NUL は含めない)。`max` バイト以内に NUL がなければ `ENAMETOOLONG`。
    pub fn read_cstr(&mut self, va: VirtAddr, max: usize) -> Result<Vec<u8>, Errno> {
        let mut out = Vec::new();
        let mut byte = [0u8; 1];
        while out.len() < max {
            self.copy_from_user(va + out.len() as u64, &mut byte)?;
            if byte[0] == 0 {
                return Ok(out);
            }
            out.push(byte[0]);
        }
        Err(Errno::ENAMETOOLONG)
    }

    /// このアドレス空間を CPU に設定する。
    pub fn activate(&mut self) {
        self.space.activate();
    }
}

impl Drop for Space {
    fn drop(&mut self) {
        let pages: Vec<u64> = self.pages.iter().copied().collect();
        for page in pages {
            if let Some(frame) = self.space.unmap_page(VirtAddr(page)) {
                self.phys.release_frame(frame);
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::Errno;
    use hal::addr::{PAGE_SIZE, PhysAddr, VirtAddr};
    use hal::mmu::{AddressSpace, MapError, MapFlags, PhysMemory};
    use std::boxed::Box;
    use std::collections::BTreeMap;
    use std::vec::Vec;

    /// 偽のフレーム:(中身, 参照の数)
    type FakeFrame = (Box<[u8; 4096]>, usize);

    /// 偽の物理メモリ。フレームは Box で確保し、番号を物理アドレスに見立てる。参照の数も数える
    pub struct FakePhys {
        frames: crate::sync::SpinLock<BTreeMap<u64, FakeFrame>>,
        next: core::sync::atomic::AtomicU64,
        /// 同時に持てるフレームの数(物理メモリの大きさのまね)
        limit: usize,
    }

    impl FakePhys {
        pub fn leak() -> &'static FakePhys {
            Self::with_limit(usize::MAX)
        }
        pub fn with_limit(limit: usize) -> &'static FakePhys {
            Box::leak(Box::new(FakePhys {
                frames: crate::sync::SpinLock::new(BTreeMap::new()),
                next: core::sync::atomic::AtomicU64::new(0x1000_0000),
                limit,
            }))
        }
        pub fn live_frames(&self) -> usize {
            self.frames.lock().len()
        }
    }

    impl PhysMemory for FakePhys {
        fn alloc_frame(&self) -> Option<PhysAddr> {
            if self.frames.lock().len() >= self.limit {
                return None;
            }
            let pa = self
                .next
                .fetch_add(PAGE_SIZE, core::sync::atomic::Ordering::Relaxed);
            self.frames.lock().insert(pa, (Box::new([0; 4096]), 1));
            Some(PhysAddr(pa))
        }
        fn release_frame(&self, pa: PhysAddr) {
            let mut frames = self.frames.lock();
            let (_, refs) = frames.get_mut(&pa.0).expect("double free");
            *refs -= 1;
            if *refs == 0 {
                frames.remove(&pa.0);
            }
        }
        fn add_ref(&self, pa: PhysAddr) {
            self.frames
                .lock()
                .get_mut(&pa.0)
                .expect("allocated frame")
                .1 += 1;
        }
        fn ref_count(&self, pa: PhysAddr) -> usize {
            self.frames.lock().get(&pa.0).map_or(0, |f| f.1)
        }
        unsafe fn frame_ptr(&self, pa: PhysAddr) -> *mut u8 {
            self.frames
                .lock()
                .get_mut(&pa.0)
                .expect("allocated frame")
                .0
                .as_mut_ptr()
        }
    }

    /// 偽のアドレス空間。
    #[derive(Default)]
    pub struct FakeSpace {
        pages: BTreeMap<u64, (PhysAddr, MapFlags)>,
    }

    impl AddressSpace for FakeSpace {
        fn map_page(
            &mut self,
            va: VirtAddr,
            pa: PhysAddr,
            flags: MapFlags,
        ) -> Result<(), MapError> {
            if self.pages.contains_key(&va.0) {
                return Err(MapError::AlreadyMapped);
            }
            self.pages.insert(va.0, (pa, flags));
            Ok(())
        }
        fn unmap_page(&mut self, va: VirtAddr) -> Option<PhysAddr> {
            self.pages.remove(&va.0).map(|(pa, _)| pa)
        }
        fn translate(&mut self, va: VirtAddr) -> Option<(PhysAddr, MapFlags)> {
            let page = va.align_down();
            self.pages
                .get(&page.0)
                .map(|&(pa, f)| (pa + (va - page), f))
        }
        fn activate(&mut self) {}
    }

    pub fn memory() -> (UserMemory, &'static FakePhys) {
        let phys = FakePhys::leak();
        (UserMemory::new(Box::new(FakeSpace::default()), phys), phys)
    }

    #[test]
    fn threads_moving_the_break_at_once_keep_the_heap_and_the_pages_in_step() {
        // ほかのコアのスレッドが同時に brk を動かしても、マップされたページは
        // いつも [始まり, 今の終わり) とちょうど同じ(読む・マップする・書くを 1 回のロックで)
        const START: u64 = 0x50_0000;
        let (mut a, _) = memory();
        a.set_brk(START);
        let threads: Vec<_> = (0..4u64)
            .map(|t| {
                let mut m = a.share();
                std::thread::spawn(move || {
                    for i in 0..300u64 {
                        let pages = (i * 7 + t * 3) % 9;
                        m.move_brk(START, 0x1000_0000, START + pages * PAGE_SIZE + 1);
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let end = (a.brk() + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        for page in (START..START + 16 * PAGE_SIZE).step_by(PAGE_SIZE as usize) {
            assert_eq!(
                a.is_mapped(VirtAddr(page)),
                page < end,
                "page {page:#x}, end {end:#x}"
            );
        }
    }

    #[test]
    fn shared_memory_is_one_address_space() {
        // スレッドは同じアドレス空間を使う(CLONE_VM)。最後の 1 つが捨てられたときにフレームを返す
        let (mut a, phys) = memory();
        let before = phys.live_frames();
        a.map_zeroed(VirtAddr(0x40_0000), PAGE_SIZE, MapFlags::USER_RW)
            .unwrap();
        let mut b = a.share();
        assert_eq!(a.id(), b.id());
        b.copy_to_user(VirtAddr(0x40_0010), b"seen by both")
            .unwrap();
        let mut back = [0u8; 12];
        a.copy_from_user(VirtAddr(0x40_0010), &mut back).unwrap();
        assert_eq!(&back, b"seen by both");
        // ヒープの終わりと mmap の位置も共有する(どのスレッドが malloc しても同じ所を使う)
        a.set_brk(0x50_0000);
        b.set_mmap_next(0x7000_0000);
        assert_eq!((b.brk(), a.mmap_next()), (0x50_0000, 0x7000_0000));
        drop(a);
        assert!(phys.live_frames() > before, "まだ b が使っている");
        drop(b);
        assert_eq!(phys.live_frames(), before);
    }

    #[test]
    fn fork_copies_and_does_not_share() {
        let (mut a, _) = memory();
        a.map_zeroed(VirtAddr(0x40_0000), PAGE_SIZE, MapFlags::USER_RW)
            .unwrap();
        a.set_brk(0x41_0000);
        let mut b = a.fork(Box::new(FakeSpace::default())).unwrap();
        assert_ne!(a.id(), b.id());
        assert_eq!(b.brk(), 0x41_0000);
        b.copy_to_user(VirtAddr(0x40_0000), b"child").unwrap();
        let mut back = [0u8; 5];
        a.copy_from_user(VirtAddr(0x40_0000), &mut back).unwrap();
        assert_eq!(back, [0; 5]);
    }

    #[test]
    fn copy_round_trips_across_page_boundaries() {
        let (mut mem, _) = memory();
        mem.map_zeroed(VirtAddr(0x40_0000), 2 * PAGE_SIZE, MapFlags::USER_RW)
            .unwrap();
        let data: Vec<u8> = (0..100).collect();
        let va = VirtAddr(0x40_0000 + PAGE_SIZE - 50);
        mem.copy_to_user(va, &data).unwrap();
        let mut back = [0u8; 100];
        mem.copy_from_user(va, &mut back).unwrap();
        assert_eq!(&back[..], &data[..]);
    }

    #[test]
    fn new_memory_reads_as_zero() {
        let (mut mem, _) = memory();
        mem.map_zeroed(VirtAddr(0x40_0000), PAGE_SIZE, MapFlags::USER_RW)
            .unwrap();
        let mut buf = [0xffu8; 8];
        mem.copy_from_user(VirtAddr(0x40_0010), &mut buf).unwrap();
        assert_eq!(buf, [0; 8]);
    }

    #[test]
    fn unmapped_addresses_are_efault() {
        let (mut mem, _) = memory();
        let mut buf = [0u8; 4];
        assert_eq!(
            mem.copy_from_user(VirtAddr(0x1234), &mut buf),
            Err(Errno::EFAULT)
        );
        assert_eq!(
            mem.copy_to_user(VirtAddr(0x1234), b"hi"),
            Err(Errno::EFAULT)
        );
    }

    #[test]
    fn kernel_addresses_are_efault_even_if_mapped() {
        let (mut mem, _) = memory();
        let mut buf = [0u8; 4];
        assert_eq!(
            mem.copy_from_user(VirtAddr(0xffff_0000_4008_0000), &mut buf),
            Err(Errno::EFAULT)
        );
    }

    #[test]
    fn read_only_pages_reject_copy_to_user() {
        let (mut mem, _) = memory();
        mem.map_zeroed(VirtAddr(0x40_0000), PAGE_SIZE, MapFlags::USER_RX)
            .unwrap();
        assert_eq!(
            mem.copy_to_user(VirtAddr(0x40_0000), b"x"),
            Err(Errno::EFAULT)
        );
        // ローダーは読み出し専用のページにも中身を書ける
        mem.load(VirtAddr(0x40_0000), b"code").unwrap();
        let mut buf = [0u8; 4];
        mem.copy_from_user(VirtAddr(0x40_0000), &mut buf).unwrap();
        assert_eq!(&buf, b"code");
    }

    #[test]
    fn read_cstr_stops_at_nul_and_limits_length() {
        let (mut mem, _) = memory();
        mem.map_zeroed(VirtAddr(0x40_0000), PAGE_SIZE, MapFlags::USER_RW)
            .unwrap();
        mem.copy_to_user(VirtAddr(0x40_0000), b"/bin/qjs\0rest")
            .unwrap();
        assert_eq!(mem.read_cstr(VirtAddr(0x40_0000), 64).unwrap(), b"/bin/qjs");
        assert_eq!(
            mem.read_cstr(VirtAddr(0x40_0000), 4),
            Err(Errno::ENAMETOOLONG)
        );
    }

    #[test]
    fn mapping_over_an_existing_page_keeps_it() {
        let (mut mem, phys) = memory();
        mem.map_zeroed(VirtAddr(0x40_0000), PAGE_SIZE, MapFlags::USER_RX)
            .unwrap();
        mem.map_zeroed(VirtAddr(0x40_0000), 2 * PAGE_SIZE, MapFlags::USER_RW)
            .unwrap();
        assert_eq!(phys.live_frames(), 2);
    }

    #[test]
    fn dropping_the_memory_releases_all_frames() {
        let (mut mem, phys) = memory();
        mem.map_zeroed(VirtAddr(0x40_0000), 3 * PAGE_SIZE, MapFlags::USER_RW)
            .unwrap();
        assert_eq!(phys.live_frames(), 3);
        drop(mem);
        assert_eq!(phys.live_frames(), 0);
    }

    const A: VirtAddr = VirtAddr(0x40_0000);
    /// 2 つ目の場所(A から十分に離れたところ)
    const B: VirtAddr = VirtAddr(0x80_0000);

    /// 書けるページ 2 枚と、読み出し専用のページ 1 枚(0x40_2000)を持つ親と、その fork
    fn forked() -> (UserMemory, UserMemory, &'static FakePhys) {
        let (mut parent, phys) = memory();
        parent
            .map_zeroed(A, 2 * PAGE_SIZE, MapFlags::USER_RW)
            .unwrap();
        parent
            .map_zeroed(A + 2 * PAGE_SIZE, PAGE_SIZE, MapFlags::USER_RX)
            .unwrap();
        parent.copy_to_user(A, b"parent").unwrap();
        parent.load(A + 2 * PAGE_SIZE, b"code").unwrap();
        let child = parent.fork(Box::new(FakeSpace::default())).unwrap();
        (parent, child, phys)
    }

    fn read(mem: &mut UserMemory, va: VirtAddr, n: usize) -> Vec<u8> {
        let mut b = std::vec![0u8; n];
        mem.copy_from_user(va, &mut b).unwrap();
        b
    }

    #[test]
    fn fork_shares_the_frames_instead_of_copying_them() {
        // コピーオンライト:fork ではフレームを写さず、親と子で同じものを読む
        let (mut parent, mut child, phys) = forked();
        assert_eq!(phys.live_frames(), 3);
        assert_eq!(read(&mut child, A, 6), b"parent");
        assert_eq!(read(&mut child, A + 2 * PAGE_SIZE, 4), b"code");
        assert_eq!(read(&mut parent, A, 6), b"parent");
    }

    #[test]
    fn a_write_after_fork_copies_only_that_page() {
        let (mut parent, mut child, phys) = forked();
        // カーネルが書く(copy_to_user)ときも、先に写す
        child.copy_to_user(A + 1, b"CHILD").unwrap();
        assert_eq!(phys.live_frames(), 4);
        assert_eq!(read(&mut child, A, 6), b"pCHILD");
        assert_eq!(read(&mut parent, A, 6), b"parent");
        // ユーザーが書いて権限のフォールトになった:写して書けるようにする(命令はやり直す)
        assert!(parent.write_fault(A + PAGE_SIZE + 8));
        assert_eq!(phys.live_frames(), 5);
        parent.copy_to_user(A + PAGE_SIZE, b"p2").unwrap();
        assert_eq!(read(&mut child, A + PAGE_SIZE, 2), [0, 0]);
    }

    #[test]
    fn the_last_user_of_a_shared_frame_just_gets_write_access_back() {
        let (mut parent, child, phys) = forked();
        drop(child);
        assert_eq!(phys.live_frames(), 3);
        // もう 1 人しか使っていない:写さずに、書けるように戻す
        assert!(parent.write_fault(A));
        assert_eq!(phys.live_frames(), 3);
        parent.copy_to_user(A, b"P").unwrap();
        assert_eq!(read(&mut parent, A, 6), b"Parent");
    }

    #[test]
    fn faults_that_are_not_copy_on_write_are_real_faults() {
        let (mut parent, _child, _) = forked();
        // 読み出し専用のページと、マップされていないページへの書き込みは、本当の誤り(SIGSEGV)
        assert!(!parent.write_fault(A + 2 * PAGE_SIZE));
        assert!(!parent.write_fault(VirtAddr(0x90_0000)));
        assert_eq!(
            parent.copy_to_user(A + 2 * PAGE_SIZE, b"x"),
            Err(Errno::EFAULT)
        );
    }

    #[test]
    fn making_a_shared_page_writable_keeps_it_copy_on_write() {
        // fork のあと mprotect で書けるようにしても、相手のページは変わらない
        let (mut parent, mut child, _) = forked();
        let code = A + 2 * PAGE_SIZE;
        child.protect(code, PAGE_SIZE, MapFlags::USER_RW).unwrap();
        child.copy_to_user(code, b"edit").unwrap();
        assert_eq!(read(&mut parent, code, 4), b"code");
        assert_eq!(read(&mut child, code, 4), b"edit");
        // 書けないようにした COW のページは、もう書けない
        parent.protect(A, PAGE_SIZE, MapFlags::USER_R).unwrap();
        assert!(!parent.write_fault(A));
    }

    #[test]
    fn discarding_a_shared_page_does_not_touch_the_other_process() {
        let (mut parent, mut child, _) = forked();
        child.discard(A, PAGE_SIZE).unwrap();
        assert_eq!(read(&mut child, A, 6), [0; 6]);
        assert_eq!(read(&mut parent, A, 6), b"parent");
    }

    const GIB: u64 = 1 << 30;

    #[test]
    fn a_lazy_mapping_takes_frames_only_for_the_pages_touched() {
        // デマンドページング:1GiB を取っても、フレームは触ったページの分だけ
        let (mut mem, phys) = memory();
        mem.map_lazy(A, GIB, MapFlags::USER_RW).unwrap();
        assert_eq!(phys.live_frames(), 0);
        assert!(mem.is_mapped(A + (GIB - 1)));
        mem.copy_to_user(A + 5 * PAGE_SIZE + 3, b"lazy").unwrap();
        assert_eq!(phys.live_frames(), 1);
        assert_eq!(read(&mut mem, A + 5 * PAGE_SIZE, 7), b"\0\0\0lazy");
        // まだ触っていないページも、読めば 0
        assert_eq!(read(&mut mem, A + 100 * PAGE_SIZE, 4), [0; 4]);
    }

    #[test]
    fn a_fault_on_a_lazy_page_maps_it_and_other_faults_are_real() {
        let (mut mem, phys) = memory();
        mem.map_lazy(A, 4 * PAGE_SIZE, MapFlags::USER_RW).unwrap();
        mem.map_lazy(A + 8 * PAGE_SIZE, PAGE_SIZE, MapFlags::USER_R)
            .unwrap();
        // ユーザーが触った(翻訳のフォールト):フレームを用意して、命令をやり直せばよい
        assert!(mem.page_fault(A + PAGE_SIZE + 9, true));
        assert_eq!(phys.live_frames(), 1);
        // 読み出し専用の lazy なページへの書き込み、マップされていない場所は本当の誤り
        assert!(!mem.page_fault(A + 8 * PAGE_SIZE, true));
        assert!(mem.page_fault(A + 8 * PAGE_SIZE, false));
        assert!(!mem.page_fault(VirtAddr(0x9000_0000), false));
    }

    #[test]
    fn fork_keeps_untouched_pages_lazy_in_both() {
        let (mut parent, phys) = memory();
        parent
            .map_lazy(A, 16 * PAGE_SIZE, MapFlags::USER_RW)
            .unwrap();
        parent.copy_to_user(A, b"p").unwrap();
        let mut child = parent.fork(Box::new(FakeSpace::default())).unwrap();
        assert_eq!(
            phys.live_frames(),
            1,
            "the touched page is shared, the rest stays lazy"
        );
        child.copy_to_user(A + 3 * PAGE_SIZE, b"c").unwrap();
        assert_eq!(phys.live_frames(), 2);
        assert_eq!(read(&mut parent, A + 3 * PAGE_SIZE, 1), [0]);
        assert_eq!(read(&mut child, A, 1), b"p");
    }

    #[test]
    fn dontneed_gives_the_frame_back_and_the_page_reads_zero() {
        // MADV_DONTNEED:Linux と同じく、フレームを返して、次に触ったときに 0 のページ
        let (mut mem, phys) = memory();
        mem.map_lazy(A, 2 * PAGE_SIZE, MapFlags::USER_RW).unwrap();
        mem.copy_to_user(A, b"data").unwrap();
        mem.discard(A, 2 * PAGE_SIZE).unwrap();
        assert_eq!(phys.live_frames(), 0);
        assert_eq!(read(&mut mem, A, 4), [0; 4]);
    }

    #[test]
    fn mprotect_on_reserved_or_lazy_pages_takes_no_frames() {
        // V8 のように、PROT_NONE で大きく取ってから mprotect で使えるようにしても、フレームは要らない
        let (mut mem, phys) = memory();
        mem.reserve(A, GIB);
        mem.protect(A, GIB, MapFlags::USER_RW).unwrap();
        assert_eq!(phys.live_frames(), 0);
        mem.copy_to_user(A + 10 * PAGE_SIZE, b"v8").unwrap();
        mem.protect(A, 64 * PAGE_SIZE, MapFlags::USER_R).unwrap();
        assert_eq!(
            mem.copy_to_user(A + 11 * PAGE_SIZE, b"x"),
            Err(Errno::EFAULT)
        );
        assert_eq!(read(&mut mem, A + 10 * PAGE_SIZE, 2), b"v8");
    }

    #[test]
    fn a_failed_eager_mapping_gives_back_what_it_took() {
        let phys = FakePhys::with_limit(8);
        let mut mem = UserMemory::new(Box::new(FakeSpace::default()), phys);
        assert_eq!(
            mem.map_zeroed(A, 16 * PAGE_SIZE, MapFlags::USER_RW),
            Err(Errno::ENOMEM)
        );
        assert_eq!(phys.live_frames(), 0);
        assert!(mem.map_zeroed(A, 4 * PAGE_SIZE, MapFlags::USER_RW).is_ok());
    }

    #[test]
    fn unmap_range_releases_frames() {
        let (mut mem, phys) = memory();
        mem.map_zeroed(VirtAddr(0x40_0000), 3 * PAGE_SIZE, MapFlags::USER_RW)
            .unwrap();
        mem.unmap(VirtAddr(0x40_1000), PAGE_SIZE);
        assert_eq!(phys.live_frames(), 2);
        assert!(!mem.is_mapped(VirtAddr(0x40_1000)));
        assert!(mem.is_mapped(VirtAddr(0x40_2000)));
    }

    #[test]
    fn faults_are_counted() {
        use crate::counters::{COUNTERS, Event};
        let (mut mem, _) = memory();
        let before = COUNTERS.get(Event::PageFault).0;
        mem.map_lazy(A, PAGE_SIZE, MapFlags::USER_RW).unwrap();
        assert!(mem.page_fault(A, true));
        assert!(COUNTERS.get(Event::PageFault).0 > before);
    }

    #[test]
    fn a_second_fault_on_a_page_another_core_just_mapped_is_retried() {
        // 2 つのスレッドが別々のコアで、同じページにほぼ同時に触った。先のフォールトが
        // ページを用意したあとで、後のフォールトの処理が走る。後の方も「やり直せばよい」(true)
        let (mut mem, _) = memory();
        mem.map_lazy(A, PAGE_SIZE, MapFlags::USER_RW).unwrap();
        assert!(mem.page_fault(A + 8, true));
        assert!(
            mem.page_fault(A + 16, false),
            "読み込みのフォールトが遅れて来た"
        );
        assert!(
            mem.page_fault(A + 16, true),
            "書き込みのフォールトが遅れて来た"
        );
        // 読み出し専用のページへの書き込みは、すでに用意してあっても本当の誤り
        mem.map_lazy(A + 4 * PAGE_SIZE, PAGE_SIZE, MapFlags::USER_R)
            .unwrap();
        assert!(mem.page_fault(A + 4 * PAGE_SIZE, false));
        assert!(!mem.page_fault(A + 4 * PAGE_SIZE, true));
    }

    #[test]
    fn a_second_write_fault_on_a_page_another_core_just_copied_is_retried() {
        // コピーオンライトのページに、2 つのスレッドがほぼ同時に書いた。先の方が写して
        // 書けるようにしたあとで、後の方の処理が走る
        let (mut parent, _) = memory();
        parent.map_zeroed(A, PAGE_SIZE, MapFlags::USER_RW).unwrap();
        let _child = parent.fork(Box::new(FakeSpace::default())).unwrap();
        assert!(parent.write_fault(A));
        assert!(parent.write_fault(A + 8), "もう書けるので、やり直せばよい");
    }

    #[test]
    fn taking_a_free_range_moves_the_next_search_past_it_at_once() {
        // 2 つのスレッドが同時に mmap しても、同じ場所を渡さない:探すのと、次に探す場所を
        // 進めるのを、1 回のロックの中で済ませる
        let (mut mem, _) = memory();
        mem.set_mmap_next(A.0);
        // A + 1 ページ目は使っている
        mem.map_lazy(A + PAGE_SIZE, PAGE_SIZE, MapFlags::USER_RW)
            .unwrap();
        let first = mem.take_free_range(PAGE_SIZE);
        assert_eq!(first, A.0, "A は空いている");
        // 隣とくっつかないよう 1 ページ空けた先から探す(A + 1 は使っているので、その次)
        let second = mem.take_free_range(2 * PAGE_SIZE);
        assert_eq!(second, A.0 + 2 * PAGE_SIZE);
        assert_eq!(mem.mmap_next(), A.0 + 5 * PAGE_SIZE);
    }

    #[test]
    fn growing_in_place_takes_the_range_only_if_it_is_free() {
        let (mut mem, _) = memory();
        mem.set_mmap_next(A.0);
        mem.map_lazy(A, PAGE_SIZE, MapFlags::USER_RW).unwrap();
        assert_eq!(
            mem.grow_in_place(A + PAGE_SIZE, PAGE_SIZE, MapFlags::USER_RW),
            Ok(true)
        );
        assert!(mem.page_fault(A + PAGE_SIZE, true), "伸ばした所は触れる");
        assert!(
            mem.mmap_next() >= A.0 + 3 * PAGE_SIZE,
            "次の mmap は伸ばした所を渡さない"
        );
        // 使っている所へは伸ばせない
        mem.map_lazy(A + 4 * PAGE_SIZE, PAGE_SIZE, MapFlags::USER_RW)
            .unwrap();
        assert_eq!(
            mem.grow_in_place(A + 3 * PAGE_SIZE, 2 * PAGE_SIZE, MapFlags::USER_RW),
            Ok(false)
        );
    }

    fn shared_mapping() -> (UserMemory, UserMemory, &'static FakePhys) {
        // 名前のない共有メモリ(MAP_SHARED | MAP_ANONYMOUS)を 2 ページ。1 ページ目だけ触ってから fork
        let (mut parent, phys) = memory();
        let obj = crate::mm::shared::AnonShared::new(phys);
        parent
            .map_shared(A, 2 * PAGE_SIZE, MapFlags::USER_RW, obj, 0)
            .unwrap();
        parent.copy_to_user(A, b"before").unwrap();
        let child = parent.fork(Box::new(FakeSpace::default())).unwrap();
        (parent, child, phys)
    }

    #[test]
    fn a_shared_mapping_is_not_copied_on_write_after_fork() {
        let (mut parent, mut child, _) = shared_mapping();
        assert_eq!(read(&mut child, A, 6), b"before");
        // 子が書いたものが、親に見える(コピーオンライトにしない)
        child.copy_to_user(A, b"child!").unwrap();
        assert_eq!(read(&mut parent, A, 6), b"child!");
    }

    #[test]
    fn a_page_first_touched_after_fork_is_shared_too() {
        // fork の後で初めて触ったページも、同じ中身から取る
        let (mut parent, mut child, _) = shared_mapping();
        parent.copy_to_user(A + PAGE_SIZE, b"late").unwrap();
        assert_eq!(read(&mut child, A + PAGE_SIZE, 4), b"late");
    }

    #[test]
    fn shared_frames_live_until_the_last_mapping_goes() {
        let (parent, child, phys) = shared_mapping();
        drop(parent);
        assert!(phys.live_frames() > 0, "子がまだ使っている");
        drop(child);
        assert_eq!(phys.live_frames(), 0);
    }

    #[test]
    fn protecting_a_shared_mapping_keeps_it_shared() {
        // 読み出し専用にしてから書けるように戻しても、コピーオンライトにはならない
        let (mut parent, mut child, _) = shared_mapping();
        child.protect(A, PAGE_SIZE, MapFlags::USER_R).unwrap();
        child.protect(A, PAGE_SIZE, MapFlags::USER_RW).unwrap();
        child.copy_to_user(A, b"again!").unwrap();
        assert_eq!(read(&mut parent, A, 6), b"again!");
    }

    #[test]
    fn discarding_a_shared_mapping_keeps_its_contents() {
        // MADV_DONTNEED:共有のマップは、このアドレス空間から外すだけ。触り直すと同じ中身
        let (mut parent, mut child, _) = shared_mapping();
        parent.discard(A, PAGE_SIZE).unwrap();
        assert_eq!(read(&mut parent, A, 6), b"before");
        child.copy_to_user(A, b"later!").unwrap();
        assert_eq!(read(&mut parent, A, 6), b"later!");
    }

    #[test]
    fn a_shared_mapping_can_start_in_the_middle_of_its_pages() {
        // ファイルの途中(ページ 3)からマップする。範囲を切っても、ページの番号はずれない
        let (mut mem, phys) = memory();
        let obj = crate::mm::shared::AnonShared::new(phys);
        mem.map_shared(A, 2 * PAGE_SIZE, MapFlags::USER_RW, obj.clone(), 3)
            .unwrap();
        mem.copy_to_user(A + PAGE_SIZE, b"page4").unwrap();
        // 先頭のページを外しても、残りはページ 4 のまま
        mem.unmap(A, PAGE_SIZE);
        let mut other = UserMemory::new(Box::new(FakeSpace::default()), phys);
        other
            .map_shared(A, PAGE_SIZE, MapFlags::USER_RW, obj, 4)
            .unwrap();
        assert_eq!(read(&mut other, A, 5), b"page4");
    }

    /// ファイルの代わり:中身を「ファイル」として書いた共有メモリと、それを書いたアドレス空間
    fn private_file() -> (
        Arc<crate::mm::shared::AnonShared>,
        UserMemory,
        &'static FakePhys,
    ) {
        let (mut writer, phys) = memory();
        let obj = crate::mm::shared::AnonShared::new(phys);
        writer
            .map_shared(B, 3 * PAGE_SIZE, MapFlags::USER_RW, obj.clone(), 0)
            .unwrap();
        writer.copy_to_user(B, b"page0").unwrap();
        writer.copy_to_user(B + PAGE_SIZE, b"page1").unwrap();
        writer.copy_to_user(B + 2 * PAGE_SIZE, b"page2").unwrap();
        (obj, writer, phys)
    }

    #[test]
    fn a_private_file_mapping_reads_the_file_and_copies_on_write() {
        // MAP_PRIVATE のファイルや ELF のセグメント:触ったときに中身のフレームをそのまま
        // (読み出し専用で)マップし、書いたときに自分だけのページに写す
        let (obj, mut writer, phys) = private_file();
        let (mut mem, _) = (UserMemory::new(Box::new(FakeSpace::default()), phys), ());
        mem.map_private(A, 2 * PAGE_SIZE, MapFlags::USER_RW, obj.clone(), 1)
            .unwrap();
        let before = phys.live_frames();
        assert_eq!(read(&mut mem, A, 5), b"page1");
        assert_eq!(read(&mut mem, A + PAGE_SIZE, 5), b"page2");
        assert_eq!(
            phys.live_frames(),
            before,
            "reading shares the file's frames"
        );
        assert!(!mem.is_shared(A), "mremap and fork treat it as private");
        // 書くと写す。ファイルは変わらない
        mem.copy_to_user(A, b"mine!").unwrap();
        assert_eq!(read(&mut mem, A, 5), b"mine!");
        assert_eq!(read(&mut writer, B + PAGE_SIZE, 5), b"page1");
        // まだ書いていないページは、ファイルの変更が見える(Linux と同じ)。書いたページは見えない
        writer.copy_to_user(B + 2 * PAGE_SIZE, b"PAGE2").unwrap();
        writer.copy_to_user(B + PAGE_SIZE, b"PAGE1").unwrap();
        assert_eq!(read(&mut mem, A + PAGE_SIZE, 5), b"PAGE2");
        assert_eq!(read(&mut mem, A, 5), b"mine!");
        // MADV_DONTNEED は、書いたものを捨ててファイルの中身に戻す
        mem.discard(A, PAGE_SIZE).unwrap();
        assert_eq!(read(&mut mem, A, 5), b"PAGE1");
        drop(mem);
        drop(writer);
        drop(obj);
        assert_eq!(phys.live_frames(), 0);
    }

    #[test]
    fn a_read_only_private_mapping_cannot_be_written() {
        let (obj, _writer, phys) = private_file();
        let mut mem = UserMemory::new(Box::new(FakeSpace::default()), phys);
        mem.map_private(A, PAGE_SIZE, MapFlags::USER_R, obj, 0)
            .unwrap();
        assert!(mem.page_fault(A, false));
        assert!(!mem.write_fault(A), "text pages stay read-only");
    }

    #[test]
    fn fork_and_mprotect_keep_a_private_file_mapping_private() {
        let (obj, mut writer, phys) = private_file();
        let mut parent = UserMemory::new(Box::new(FakeSpace::default()), phys);
        parent
            .map_private(A, 2 * PAGE_SIZE, MapFlags::USER_RW, obj, 0)
            .unwrap();
        assert_eq!(read(&mut parent, A, 5), b"page0");
        let mut child = parent.fork(Box::new(FakeSpace::default())).unwrap();
        child.copy_to_user(A, b"child").unwrap();
        assert_eq!(read(&mut parent, A, 5), b"page0");
        assert_eq!(read(&mut writer, B, 5), b"page0");
        // 権限を変えても、まだ触っていないページはファイルから来る
        parent.protect(A, 2 * PAGE_SIZE, MapFlags::USER_R).unwrap();
        assert_eq!(read(&mut parent, A + PAGE_SIZE, 5), b"page1");
        assert!(!parent.write_fault(A + PAGE_SIZE));
    }

    #[test]
    fn prot_none_hides_the_pages_but_keeps_their_contents() {
        // mprotect(PROT_NONE) は触れなくするだけ。読み書きできるように戻すと、中身はそのまま
        // (GC がヒープの一部を一時的に隠す、ガードのページにする、などで使う)
        let (mut mem, phys) = memory();
        mem.map_zeroed(A, 2 * PAGE_SIZE, MapFlags::USER_RW).unwrap();
        mem.copy_to_user(A, b"keep").unwrap();
        mem.protect_none(A, 2 * PAGE_SIZE).unwrap();
        assert_eq!(phys.live_frames(), 2, "フレームは返さない");
        assert!(!mem.page_fault(A, false), "ユーザーが触ると誤り(SIGSEGV)");
        assert!(!mem.write_fault(A));
        let mut b = [0u8; 4];
        assert_eq!(
            mem.copy_from_user(A, &mut b),
            Err(Errno::EFAULT),
            "カーネルからも読めない"
        );
        mem.protect(A, 2 * PAGE_SIZE, MapFlags::USER_RW).unwrap();
        assert_eq!(read(&mut mem, A, 4), b"keep");
    }

    #[test]
    fn a_copy_on_write_page_hidden_with_prot_none_is_not_made_writable_by_a_write() {
        // fork のあとに PROT_NONE にしたページへ書いても、コピーオンライトで書けるようにはしない
        let (mut parent, _child, _) = forked();
        parent.protect_none(A, PAGE_SIZE).unwrap();
        assert!(!parent.write_fault(A));
        parent.protect(A, PAGE_SIZE, MapFlags::USER_RW).unwrap();
        assert_eq!(read(&mut parent, A, 6), b"parent");
    }

    #[test]
    fn discarding_a_hidden_page_leaves_it_hidden() {
        let (mut mem, _) = memory();
        mem.map_zeroed(A, PAGE_SIZE, MapFlags::USER_RW).unwrap();
        mem.protect_none(A, PAGE_SIZE).unwrap();
        mem.discard(A, PAGE_SIZE).unwrap();
        assert!(
            !mem.page_fault(A, false),
            "隠したまま(触れるページを用意しない)"
        );
    }
}
