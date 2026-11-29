//! メモリ関係のシステムコール。

use crate::Errno;
use crate::process::{MMAP_BASE, Process};
use alloc::vec;
use hal::addr::{PAGE_SIZE, VirtAddr};
use hal::mmu::MapFlags;

const PROT_WRITE: u64 = 2;
const PROT_EXEC: u64 = 4;
const PROT_READ: u64 = 1;
const MAP_FIXED: u64 = 0x10;
const MADV_DONTNEED: u64 = 4;
const MAP_ANONYMOUS: u64 = 0x20;

fn page_up(x: u64) -> u64 {
    x.div_ceil(PAGE_SIZE) * PAGE_SIZE
}

fn flags_of(prot: u64) -> Option<MapFlags> {
    if prot & (PROT_READ | PROT_WRITE | PROT_EXEC) == 0 {
        return None; // PROT_NONE:場所だけ確保して、ページは置かない
    }
    Some(MapFlags {
        write: prot & PROT_WRITE != 0,
        exec: prot & PROT_EXEC != 0,
        user: true,
        device: false,
    })
}

/// brk(addr)。ヒープの終わりを `addr` にする。失敗しても(Linux と同じく)今の値を返す。
pub fn brk(p: &mut Process, addr: u64) -> u64 {
    let start = p.entry.brk;
    let brk = p.mem.brk();
    if addr < start || addr >= MMAP_BASE {
        return brk;
    }
    let (old_end, new_end) = (page_up(brk), page_up(addr));
    if new_end > old_end {
        if p.mem
            .map_zeroed(VirtAddr(old_end), new_end - old_end, MapFlags::USER_RW)
            .is_err()
        {
            return brk;
        }
    } else if new_end < old_end {
        p.mem.unmap(VirtAddr(new_end), old_end - new_end);
    }
    p.mem.set_brk(addr);
    addr
}

/// mmap(addr, len, prot, flags, fd, offset)
pub fn mmap(
    p: &mut Process,
    addr: u64,
    len: u64,
    prot: u64,
    flags: u64,
    fd: u64,
    offset: u64,
) -> Result<u64, Errno> {
    if len == 0 || !offset.is_multiple_of(PAGE_SIZE) {
        return Err(Errno::EINVAL);
    }
    let len = page_up(len);
    let file = if flags & MAP_ANONYMOUS == 0 {
        Some(p.fds.get(fd)?)
    } else {
        None
    };
    let start = if flags & MAP_FIXED != 0 {
        if !addr.is_multiple_of(PAGE_SIZE) {
            return Err(Errno::EINVAL);
        }
        p.mem.unmap(VirtAddr(addr), len);
        addr
    } else {
        // 場所はカーネルが選ぶ(下から順に。解放した場所はまだ再利用しない)
        // (ヒープと同じく、スレッドどうしで共有する位置)
        // 使っている所(MAP_FIXED や mremap で伸ばした所)は飛ばす
        let mut start = p.mem.mmap_next();
        while !p.mem.is_free(VirtAddr(start), VirtAddr(start + len)) {
            start += PAGE_SIZE;
        }
        p.mem.set_mmap_next(start + len + PAGE_SIZE); // 隣とくっつかないよう 1 ページ空ける
        start
    };
    let Some(map_flags) = flags_of(prot) else {
        // PROT_NONE:場所だけ取っておく(ガードのページや、あとで mprotect で使う場所)
        p.mem.reserve(VirtAddr(start), len);
        return Ok(start);
    };
    let Some(f) = file else {
        // 名前のないメモリ:触ったときに 0 のページを用意する(デマンドページング)。
        // 大きく取って少しだけ使うプログラム(mimalloc、V8 など)でも、使った分のフレームで済む
        p.mem.map_lazy(VirtAddr(start), len, map_flags)?;
        return Ok(start);
    };
    p.mem.map_zeroed(VirtAddr(start), len, map_flags)?;
    {
        // private マップ:今の中身を写す(書き換えてもファイルには戻らない)
        let mut buf = vec![0u8; PAGE_SIZE as usize];
        let mut done = 0;
        while done < len {
            let n = f.file.read(offset + done, &mut buf)?;
            if n == 0 {
                break;
            }
            p.mem.load(VirtAddr(start + done), &buf[..n])?;
            done += n as u64;
        }
    }
    Ok(start)
}

/// munmap(addr, len)
pub fn munmap(p: &mut Process, addr: u64, len: u64) -> Result<u64, Errno> {
    if !addr.is_multiple_of(PAGE_SIZE) || len == 0 {
        return Err(Errno::EINVAL);
    }
    p.mem.unmap(VirtAddr(addr), len);
    Ok(0)
}

/// mprotect(addr, len, prot)
pub fn mprotect(p: &mut Process, addr: u64, len: u64, prot: u64) -> Result<u64, Errno> {
    if !addr.is_multiple_of(PAGE_SIZE) {
        return Err(Errno::EINVAL);
    }
    match flags_of(prot) {
        Some(flags) => p.mem.protect(VirtAddr(addr), len, flags)?,
        None => {
            // 読めない・書けないページ(中身は捨てる)。予約として残す
            p.mem.unmap(VirtAddr(addr), len);
            p.mem.reserve(VirtAddr(addr), len);
        }
    }
    Ok(0)
}

/// madvise(addr, len, advice)。MADV_DONTNEED だけが中身を変える(0 のページに戻す)。
/// ほかの助言(MADV_FREE、WILLNEED など)は、従わなくても見え方が変わらないので何もしない
pub fn madvise(p: &mut Process, addr: u64, len: u64, advice: u64) -> Result<u64, Errno> {
    if !addr.is_multiple_of(PAGE_SIZE) {
        return Err(Errno::EINVAL);
    }
    if advice == MADV_DONTNEED && len != 0 {
        p.mem.discard(VirtAddr(addr), page_up(len))?;
    }
    Ok(0)
}

const MREMAP_MAYMOVE: u64 = 1;
const MREMAP_FIXED: u64 = 2;
const MREMAP_DONTUNMAP: u64 = 4;

/// mremap(old, old_size, new_size, flags, new_addr):マップの大きさを変える。
/// 縮めるなら後ろを外す。伸ばすなら、後ろが空いていればその場で、MREMAP_MAYMOVE なら新しい場所に
/// 動かして(中身はそのまま)。古い範囲にマップされていないページがあれば EFAULT(Linux と同じ)
pub fn mremap(
    p: &mut Process,
    old: u64,
    old_size: u64,
    new_size: u64,
    flags: u64,
) -> Result<u64, Errno> {
    if flags & !(MREMAP_MAYMOVE | MREMAP_FIXED | MREMAP_DONTUNMAP) != 0
        || !old.is_multiple_of(PAGE_SIZE)
        || new_size == 0
    {
        return Err(Errno::EINVAL);
    }
    // 決めた場所へ動かす(FIXED)と、古い方を残す(DONTUNMAP)は、まだない
    if flags & (MREMAP_FIXED | MREMAP_DONTUNMAP) != 0 {
        return Err(Errno::EINVAL);
    }
    let (old_size, new_size) = (page_up(old_size), page_up(new_size));
    let mut pages = alloc::vec::Vec::new();
    let mut at = old;
    while at < old + old_size {
        pages.push(p.mem.flags_at(VirtAddr(at)).ok_or(Errno::EFAULT)?);
        at += PAGE_SIZE;
    }
    if new_size <= old_size {
        p.mem.unmap(VirtAddr(old + new_size), old_size - new_size);
        return Ok(old);
    }
    let last = *pages.last().expect("old_size is at least a page");
    let (tail, grow) = (old + old_size, new_size - old_size);
    if p.mem.is_free(VirtAddr(tail), VirtAddr(tail + grow)) {
        p.mem.map_lazy(VirtAddr(tail), grow, last)?;
        // 次の mmap が、伸ばした所を渡さないように
        if p.mem.mmap_next() < tail + grow + PAGE_SIZE {
            p.mem.set_mmap_next(tail + grow + PAGE_SIZE);
        }
        return Ok(old);
    }
    if flags & MREMAP_MAYMOVE == 0 {
        return Err(Errno::ENOMEM);
    }
    // 新しい場所に、同じ権限で取り直して中身を写し、古い場所を外す
    let mut dest = p.mem.mmap_next();
    while !p.mem.is_free(VirtAddr(dest), VirtAddr(dest + new_size)) {
        dest += PAGE_SIZE;
    }
    p.mem.set_mmap_next(dest + new_size + PAGE_SIZE);
    for (i, f) in pages.iter().enumerate() {
        p.mem
            .map_lazy(VirtAddr(dest + i as u64 * PAGE_SIZE), PAGE_SIZE, *f)?;
    }
    p.mem.map_lazy(VirtAddr(dest + old_size), grow, last)?;
    let mut buf = alloc::vec![0u8; PAGE_SIZE as usize];
    for i in 0..pages.len() as u64 {
        let (from, to) = (old + i * PAGE_SIZE, dest + i * PAGE_SIZE);
        if !p.mem.is_backed(VirtAddr(from)) {
            continue; // まだ触っていないページ:動かした先も 0 のまま
        }
        p.mem.copy_from_user(VirtAddr(from), &mut buf)?;
        p.mem.load(VirtAddr(to), &buf)?;
    }
    p.mem.unmap(VirtAddr(old), old_size);
    Ok(dest)
}
