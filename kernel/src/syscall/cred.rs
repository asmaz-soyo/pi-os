//! ユーザーとグループを変えるシステムコール(ADR-0005)。規則は `crate::cred::Credentials` にある。
//!
//! スレッドはそれぞれ資格情報を持つ(Linux と同じ)。プロセス全体を変えるのは musl の仕事で、
//! 全部のスレッドにシグナルを送って、それぞれに同じシステムコールを呼ばせる(`__synccall`)。

use super::Process;
use crate::Errno;
use hal::addr::VirtAddr;

/// 引数の ID。-1(32 ビット)は「変えない」
fn id(a: u64) -> Option<u32> {
    (a as u32 != u32::MAX).then_some(a as u32)
}

/// 変えたあと、シグナルの権限の確認に使う ID をプロセスの表に知らせる
fn changed(p: &Process, r: Result<(), Errno>) -> Result<u64, Errno> {
    r?;
    crate::process::PROCESSES.set_ids(p.pid, p.cred.ids());
    Ok(0)
}

pub fn setuid(p: &mut Process, uid: u64) -> Result<u64, Errno> {
    let uid = id(uid).ok_or(Errno::EINVAL)?;
    let r = p.cred.set_uid(uid);
    changed(p, r)
}

pub fn setgid(p: &mut Process, gid: u64) -> Result<u64, Errno> {
    let gid = id(gid).ok_or(Errno::EINVAL)?;
    let r = p.cred.set_gid(gid);
    changed(p, r)
}

pub fn setreuid(p: &mut Process, r: u64, e: u64) -> Result<u64, Errno> {
    let res = p.cred.set_reuid(id(r), id(e));
    changed(p, res)
}

pub fn setregid(p: &mut Process, r: u64, e: u64) -> Result<u64, Errno> {
    let res = p.cred.set_regid(id(r), id(e));
    changed(p, res)
}

pub fn setresuid(p: &mut Process, r: u64, e: u64, s: u64) -> Result<u64, Errno> {
    let res = p.cred.set_resuid(id(r), id(e), id(s));
    changed(p, res)
}

pub fn setresgid(p: &mut Process, r: u64, e: u64, s: u64) -> Result<u64, Errno> {
    let res = p.cred.set_resgid(id(r), id(e), id(s));
    changed(p, res)
}

fn put_three(p: &mut Process, at: [u64; 3], ids: [u32; 3]) -> Result<u64, Errno> {
    for (va, v) in at.into_iter().zip(ids) {
        p.mem.copy_to_user(VirtAddr(va), &v.to_le_bytes())?;
    }
    Ok(0)
}

pub fn getresuid(p: &mut Process, r: u64, e: u64, s: u64) -> Result<u64, Errno> {
    let c = &p.cred;
    let ids = [c.uid, c.euid, c.suid];
    put_three(p, [r, e, s], ids)
}

pub fn getresgid(p: &mut Process, r: u64, e: u64, s: u64) -> Result<u64, Errno> {
    let c = &p.cred;
    let ids = [c.gid, c.egid, c.sgid];
    put_three(p, [r, e, s], ids)
}

/// setgroups(size, list):補助グループを入れ替える(root だけ)
pub fn setgroups(p: &mut Process, size: u64, list: u64) -> Result<u64, Errno> {
    const NGROUPS_MAX: u64 = 65536;
    if size > NGROUPS_MAX {
        return Err(Errno::EINVAL);
    }
    let mut bytes = alloc::vec![0u8; size as usize * 4];
    p.mem.copy_from_user(VirtAddr(list), &mut bytes)?;
    let groups = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| u32::from_le_bytes(*b))
        .collect();
    p.cred.set_groups(groups)?;
    Ok(0)
}
