//! flock のロック。ファイルごとに「共有で持っている人たち」か「排他で持っている 1 人」を覚える。
//!
//! 持ち主は fd でもプロセスでもなく、開いたファイル(`OpenFile`。open で作られ、dup と fork で
//! 共有される)。同じファイルを別々に open すれば、同じプロセスの中でもぶつかる。
//! 開いたファイルが捨てられる(最後の fd が閉じられる)と、ロックは外れる。

use crate::Errno;
use crate::sync::SpinLock;
use crate::wait::WaitQueue;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// どのファイルか:(ファイルシステムの番号, inode の番号)。パスのないもの(パイプなど)は
/// (u64::MAX, 実体の場所)
pub type Key = (u64, u64);

/// 持ち主(開いたファイルの場所。生きているあいだは変わらない)
pub type Owner = usize;

#[derive(Default)]
struct Held {
    exclusive: bool,
    owners: Vec<Owner>,
}

static LOCKS: SpinLock<BTreeMap<Key, Held>> = SpinLock::new(BTreeMap::new());
/// ロックが外れるのを待つタスク
static WQ: WaitQueue = WaitQueue::new();

/// 取れるなら取る(ほかの持ち主とぶつかるなら false)
fn try_lock(key: Key, owner: Owner, exclusive: bool) -> bool {
    let mut locks = LOCKS.lock();
    let held = locks.entry(key).or_default();
    let others = held.owners.iter().any(|&o| o != owner);
    if others && (exclusive || held.exclusive) {
        return false;
    }
    if !held.owners.contains(&owner) {
        held.owners.push(owner);
    }
    held.exclusive = exclusive;
    true
}

/// ロックを取る。もう持っていれば、種類を変える(Linux と同じく、いったん外してから取り直すので、
/// あいだにほかの人が取ることがある)。`nonblock` なら待たずに EWOULDBLOCK(= EAGAIN)
pub fn lock(key: Key, owner: Owner, exclusive: bool, nonblock: bool) -> Result<(), Errno> {
    if !try_lock(key, owner, exclusive) {
        unlock(key, owner);
        if nonblock {
            return Err(Errno::EAGAIN);
        }
        crate::wait::wait_event_intr(&[&WQ], || try_lock(key, owner, exclusive).then_some(()))?;
    }
    Ok(())
}

/// ロックを外す(持っていなければ何もしない)
pub fn unlock(key: Key, owner: Owner) {
    let mut locks = LOCKS.lock();
    let Some(held) = locks.get_mut(&key) else {
        return;
    };
    let before = held.owners.len();
    held.owners.retain(|&o| o != owner);
    if held.owners.len() == before {
        return;
    }
    if held.owners.is_empty() {
        locks.remove(&key);
    }
    drop(locks);
    WQ.wake_all();
}
