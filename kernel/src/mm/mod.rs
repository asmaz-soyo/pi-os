//! メモリ管理。

pub mod frame;
pub mod heap;
pub mod layout;
pub mod shared;
pub mod user;

use crate::Errno;
use crate::sync::SpinLock;
use frame::FrameAllocator;
use hal::addr::PhysAddr;

/// カーネル全体の物理ページ割り当て器。起動時に [`init_frames`] で用意する。
static FRAMES: SpinLock<Option<FrameAllocator<'static>>> = SpinLock::new(None);

/// 物理ページ割り当て器を登録する。
pub fn init_frames(allocator: FrameAllocator<'static>) {
    *FRAMES.lock() = Some(allocator);
}

/// フレームを1枚取る。
pub fn alloc_frame() -> Result<PhysAddr, Errno> {
    let r = FRAMES.lock().as_mut().ok_or(Errno::ENOMEM)?.alloc();
    if r.is_ok() {
        return r;
    }
    // 空きがない:ページキャッシュから使っていないページを返してもらって、もう一度
    // (FRAMES のロックは放してから。捨てるときに release_frame が取る)
    match crate::fs::page_cache::global() {
        Some(c) if c.evict(32) > 0 => FRAMES.lock().as_mut().ok_or(Errno::ENOMEM)?.alloc(),
        _ => r,
    }
}

/// 連続したフレームを `count` 枚取る。
pub fn alloc_frames(count: usize) -> Result<PhysAddr, Errno> {
    FRAMES
        .lock()
        .as_mut()
        .ok_or(Errno::ENOMEM)?
        .alloc_contiguous(count)
}

/// フレームの参照を1つ増やす(コピーオンライトで共有するとき)。
pub fn add_ref(frame: PhysAddr) -> Result<(), Errno> {
    FRAMES.lock().as_mut().ok_or(Errno::EINVAL)?.add_ref(frame)
}

/// フレームを指している数。
pub fn ref_count(frame: PhysAddr) -> usize {
    FRAMES
        .lock()
        .as_ref()
        .map_or(0, |f| f.ref_count(frame) as usize)
}

/// フレームの参照を1つ減らす(0 になったら空きに戻る)。
pub fn release_frame(frame: PhysAddr) -> Result<(), Errno> {
    FRAMES.lock().as_mut().ok_or(Errno::EINVAL)?.release(frame)
}

/// (空き, 全体)のフレーム数。
pub fn frame_stats() -> (usize, usize) {
    FRAMES
        .lock()
        .as_ref()
        .map(|f| (f.free_frames(), f.total_frames()))
        .unwrap_or((0, 0))
}

/// カーネルのヒープ。カーネルのビルドでだけ、`alloc` クレートの割り当て先になる。
#[cfg_attr(target_os = "none", global_allocator)]
pub static HEAP: heap::LockedHeap = heap::LockedHeap::empty();
