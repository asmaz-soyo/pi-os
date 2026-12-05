//! 共有のマップ(MAP_SHARED)の中身。
//!
//! 共有のマップでは、同じ中身をマップしたアドレス空間(fork した親子、同じファイルをマップした
//! プロセス)が **同じフレーム** を見る。どちらかが書けば、もう片方にすぐ見える。そこで、
//! 「ページの番号 → フレーム」を持つものを、マップした全員で共有する。
//!
//! - 名前のない共有メモリ(`MAP_SHARED | MAP_ANONYMOUS`):[`AnonShared`]
//! - tmpfs と memfd のファイル:中身がもともとフレームにある(`fs::pages::Pages`)ので、そのまま
//!
//! フレームには参照の数がある。中身が 1 つ、マップしたページが 1 つにつき 1 つ持つので、
//! 中身が消えても(ファイルを縮めても)、マップしている間はフレームは残る。

use crate::Errno;
use crate::sync::SpinLock;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use hal::addr::PhysAddr;
use hal::mmu::PhysMemory;

/// 共有のマップの中身
pub trait SharedPages: Send + Sync {
    /// ページ `index` のフレーム。なければ 0 のページを用意する。
    /// マップする側が持つ参照を 1 つ足して返す(外すときに `release_frame` で返す)
    fn frame(&self, index: u64) -> Result<PhysAddr, Errno>;
}

/// 名前のない共有メモリ。fork した親子が同じものを持つ
pub struct AnonShared {
    phys: &'static dyn PhysMemory,
    frames: SpinLock<BTreeMap<u64, PhysAddr>>,
}

impl AnonShared {
    pub fn new(phys: &'static dyn PhysMemory) -> Arc<Self> {
        Arc::new(Self {
            phys,
            frames: SpinLock::new(BTreeMap::new()),
        })
    }
}

impl SharedPages for AnonShared {
    fn frame(&self, index: u64) -> Result<PhysAddr, Errno> {
        let mut frames = self.frames.lock();
        let pa = match frames.get(&index) {
            Some(&pa) => pa,
            None => {
                let pa = self.phys.alloc_frame().ok_or(Errno::ENOMEM)?;
                frames.insert(index, pa);
                pa
            }
        };
        self.phys.add_ref(pa);
        Ok(pa)
    }
}

impl Drop for AnonShared {
    fn drop(&mut self) {
        for (_, pa) in core::mem::take(self.frames.get_mut()) {
            self.phys.release_frame(pa);
        }
    }
}
