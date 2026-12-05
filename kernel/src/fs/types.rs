//! ファイルシステムの種類の登録表(Linux の `register_filesystem`)。
//!
//! mount(2) は種類の名前(`-t tmpfs`)でここを引き、ファイルシステムを開く関数を呼ぶ。
//! カーネルが最初から持つ種類に、起動時に BSP の配線(boot)が足したり置き換えたりする
//! (たとえば tmpfs は、中身を物理ページに置く版に置き換える)。`/proc/filesystems` もここから作る。

use crate::Errno;
use crate::fs::vfs::FileSystem;
use crate::sync::SpinLock;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// ファイルシステムを開く関数。引数は mount の `source`(ブロックデバイスなら `/dev/vda2`)
pub type Opener = fn(&str) -> Result<Arc<dyn FileSystem>, Errno>;

/// ファイルシステムの種類
#[derive(Clone, Copy)]
pub struct FsType {
    pub name: &'static str,
    /// ブロックデバイスを使わない(tmpfs、proc など)。/proc/filesystems の `nodev`
    pub nodev: bool,
    pub open: Opener,
}

/// 最初から入っている種類
static BUILTIN: &[FsType] = &[
    // tmpfs は中身を物理ページに置くので、ページの割り当てを知っている boot が登録する
    // (ホストのテストではヒープに置く版)
    #[cfg(test)]
    FsType {
        name: "tmpfs",
        nodev: true,
        open: |_| Ok(Arc::new(crate::fs::tmpfs::Tmpfs::new())),
    },
    FsType {
        name: "proc",
        nodev: true,
        open: |_| Ok(Arc::new(crate::fs::procfs::Procfs::new())),
    },
    FsType {
        name: "ext2",
        nodev: false,
        open: open_ext2,
    },
    // ジャーナル(jbd)も読み書きできるので、ext3 も同じ実装で開く
    FsType {
        name: "ext3",
        nodev: false,
        open: open_ext2,
    },
    #[cfg(feature = "fat32")]
    FsType {
        name: "vfat",
        nodev: false,
        open: |source| {
            Ok(Arc::new(crate::fs::fat32::Fat32::new(block_device(
                source,
            )?)?))
        },
    },
];

/// あとから登録した種類(同じ名前は、後から登録したものが勝つ)
static REGISTERED: SpinLock<Vec<FsType>> = SpinLock::new(Vec::new());

/// 種類を登録する
pub fn register(t: FsType) {
    let mut r = REGISTERED.lock();
    r.retain(|x| x.name != t.name);
    r.push(t);
}

/// 名前から種類を引く。知らない名前は ENODEV(Linux と同じ)
pub fn find(name: &str) -> Result<FsType, Errno> {
    let registered = REGISTERED.lock().iter().find(|t| t.name == name).copied();
    registered
        .or_else(|| BUILTIN.iter().find(|t| t.name == name).copied())
        .ok_or(Errno::ENODEV)
}

/// すべての種類(/proc/filesystems の順:最初から入っているもの、登録したもの)
pub fn all() -> Vec<FsType> {
    let registered = REGISTERED.lock().clone();
    let mut out: Vec<FsType> = BUILTIN
        .iter()
        .filter(|t| !registered.iter().any(|r| r.name == t.name))
        .copied()
        .collect();
    out.extend(registered);
    out
}

/// `/dev/vda2` のようなパスから、登録されたブロックデバイスを引く
pub fn block_device(source: &str) -> Result<crate::block::SharedDisk, Errno> {
    let name = source.strip_prefix("/dev/").ok_or(Errno::ENOENT)?;
    crate::block::find(name).ok_or(Errno::ENOENT)
}

fn open_ext2(source: &str) -> Result<Arc<dyn FileSystem>, Errno> {
    Ok(Arc::new(crate::fs::ext2::Ext2::new(block_device(source)?)?))
}

/// /proc/filesystems の中身:1 行に 1 つ、「nodev」か空、タブ、名前
pub fn filesystems_text() -> String {
    let mut text = String::new();
    for t in all() {
        text.push_str(if t.nodev { "nodev" } else { "" });
        text.push('\t');
        text.push_str(t.name);
        text.push('\n');
    }
    text
}
