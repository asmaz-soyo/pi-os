//! プロセスのユーザー空間のメモリ。
//!
//! カーネルはユーザーのポインタを直接読み書きしない。必ず [`UserMemory::copy_from_user`] /
//! [`UserMemory::copy_to_user`] を通す。これらはページテーブルで「ユーザーの領域にマップされているか」
//! 「書き込みが許されているか」を確かめてから、フレームの中身を(カーネルの線形マップ経由で)読み書きする。
//! そのため、ユーザーが変なポインタを渡しても、カーネルはフォールトせずに `EFAULT` を返せる。

use crate::Errno;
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
    /// PROT_NONE で予約したページ(まだ用意していない。mprotect で使えるようにする)
    reserved: BTreeSet<u64>,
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

    pub fn mmap_next(&self) -> u64 {
        self.inner.lock().mmap_next
    }

    pub fn set_mmap_next(&mut self, next: u64) {
        self.inner.lock().mmap_next = next;
    }

    pub fn map_zeroed(&mut self, va: VirtAddr, len: u64, flags: MapFlags) -> Result<(), Errno> {
        self.inner.lock().map_zeroed(va, len, flags)
    }

    pub fn unmap(&mut self, va: VirtAddr, len: u64) {
        self.inner.lock().unmap(va, len)
    }

    pub fn protect(&mut self, va: VirtAddr, len: u64, flags: MapFlags) -> Result<(), Errno> {
        self.inner.lock().protect(va, len, flags)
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

    /// ユーザーの書き込みが権限のフォールトになった(コピーオンライトなら写して true)
    pub fn write_fault(&mut self, va: VirtAddr) -> bool {
        self.inner.lock().write_fault(va)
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

impl Space {
    fn new(space: Box<dyn AddressSpace>, phys: &'static dyn PhysMemory) -> Self {
        Self {
            space,
            phys,
            pages: BTreeSet::new(),
            reserved: BTreeSet::new(),
            cow: BTreeSet::new(),
            brk: 0,
            mmap_next: 0,
        }
    }

    /// `va` から `len` バイトを予約する(PROT_NONE の mmap。ページはまだ用意しない)
    fn reserve(&mut self, va: VirtAddr, len: u64) {
        let mut page = va.align_down();
        let end = (va + len).align_up();
        while page < end {
            if !self.pages.contains(&page.0) {
                self.reserved.insert(page.0);
            }
            page = page + PAGE_SIZE;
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
        while page < end {
            if !self.pages.contains(&page.0) {
                let frame = self.phys.alloc_frame().ok_or(Errno::ENOMEM)?;
                match self.space.map_page(page, frame, flags) {
                    Ok(()) => {
                        self.pages.insert(page.0);
                    }
                    Err(e) => {
                        self.phys.release_frame(frame);
                        return Err(match e {
                            MapError::OutOfMemory => Errno::ENOMEM,
                            _ => Errno::EINVAL,
                        });
                    }
                }
            }
            page = page + PAGE_SIZE;
        }
        Ok(())
    }

    /// `va` から `len` バイトのマッピングを外し、フレームを返す。
    pub fn unmap(&mut self, va: VirtAddr, len: u64) {
        let mut page = va.align_down();
        let end = (va + len).align_up();
        while page < end {
            self.reserved.remove(&page.0);
            self.cow.remove(&page.0);
            if self.pages.remove(&page.0)
                && let Some(frame) = self.space.unmap_page(page)
            {
                self.phys.release_frame(frame);
            }
            page = page + PAGE_SIZE;
        }
    }

    /// `va` から `len` バイトのページの属性を変える。マップ済みのページは中身をそのままに、
    /// 予約しただけのページは 0 のページを用意する。どちらでもないページがあれば ENOMEM(Linux と同じ)
    pub fn protect(&mut self, va: VirtAddr, len: u64, flags: MapFlags) -> Result<(), Errno> {
        let start = va.align_down();
        let end = (va + len).align_up();
        let mut page = start;
        while page < end {
            if !self.pages.contains(&page.0) && !self.reserved.contains(&page.0) {
                return Err(Errno::ENOMEM);
            }
            page = page + PAGE_SIZE;
        }
        let mut page = start;
        while page < end {
            if self.reserved.remove(&page.0) {
                self.map_zeroed(page, PAGE_SIZE, flags)?;
            } else {
                let (frame, _) = self.space.translate(page).ok_or(Errno::EFAULT)?;
                // 共有しているフレームを書けるようにするなら、コピーオンライトのままにする
                // (書いたときに写す。共有の相手のページは変えない)
                let shared = flags.write && self.phys.ref_count(frame) > 1;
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
            page = page + PAGE_SIZE;
        }
        Ok(())
    }

    /// `va` から `len` バイトの中身を捨て、0 のページにする(MADV_DONTNEED)。
    /// Linux はフレームを返して、次に触ったときに 0 のページを用意する。ここにはまだ
    /// 「触ったときにページを用意する」仕組みがないので、フレームはそのままで中身を 0 にする
    /// (見え方は同じ。使うメモリは減らない)。マップも予約もされていないページがあれば、
    /// Linux と同じく、ほかのページは捨ててから ENOMEM を返す
    pub fn discard(&mut self, va: VirtAddr, len: u64) -> Result<(), Errno> {
        let mut hole = false;
        let mut page = va.align_down();
        let end = (va + len).align_up();
        while page < end {
            if self.pages.contains(&page.0) {
                // 共有しているフレームを 0 にすると、相手のページまで消える:先に自分だけのものに
                let frame = self.make_private(page)?;
                // SAFETY: このアドレス空間にマップされた 4KiB のフレーム
                unsafe {
                    core::ptr::write_bytes(self.phys.frame_ptr(frame), 0, PAGE_SIZE as usize)
                };
            } else if !self.reserved.contains(&page.0) {
                hole = true;
            }
            // 予約しただけのページ(PROT_NONE)には、捨てる中身がない
            page = page + PAGE_SIZE;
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
        child.reserved = self.reserved.clone();
        let pages: Vec<u64> = self.pages.iter().copied().collect();
        for page in pages {
            let va = VirtAddr(page);
            let (frame, flags) = self.space.translate(va).ok_or(Errno::EFAULT)?;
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
        self.cow.contains(&page.0) && self.make_private(page).is_ok()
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
        self.pages.contains(&va.align_down().0)
    }

    /// ユーザーのアドレス `va` を含むページの中身と、その中の位置。権限を確かめる。
    fn page_slice(&mut self, va: VirtAddr, write: bool) -> Result<(*mut u8, usize), Errno> {
        if va.0 >= USER_END {
            return Err(Errno::EFAULT);
        }
        if write && self.cow.contains(&va.align_down().0) {
            // カーネルがユーザーの代わりに書く:コピーオンライトのページは先に写す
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
    }

    impl FakePhys {
        pub fn leak() -> &'static FakePhys {
            Box::leak(Box::new(FakePhys {
                frames: crate::sync::SpinLock::new(BTreeMap::new()),
                next: core::sync::atomic::AtomicU64::new(0x1000_0000),
            }))
        }
        pub fn live_frames(&self) -> usize {
            self.frames.lock().len()
        }
    }

    impl PhysMemory for FakePhys {
        fn alloc_frame(&self) -> Option<PhysAddr> {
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
}
