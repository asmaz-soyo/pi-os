//! シグナルのシステムコール:rt_sigaction、rt_sigprocmask、rt_sigpending、kill、tkill、tgkill。
//! 配るのは、ユーザーに戻る直前(boot の before_return_to_user)。

use crate::Errno;
use crate::process::{PROCESSES, Pid, Process};
use crate::signal::{SigAction, valid};
use hal::addr::VirtAddr;

/// sigset_t の大きさ(カーネルの見方は 64 ビット)
const SIGSET_SIZE: u64 = 8;

/// rt_sigaction(sig, act, oldact, sigsetsize)
pub fn rt_sigaction(
    p: &mut Process,
    sig: u64,
    act: u64,
    old: u64,
    size: u64,
) -> Result<u64, Errno> {
    if !valid(sig) || size != SIGSET_SIZE {
        return Err(Errno::EINVAL);
    }
    let sig = sig as u32;
    let new = if act != 0 {
        let mut b = [0u8; 32];
        p.mem.copy_from_user(VirtAddr(act), &mut b)?;
        Some(SigAction::from_bytes(&b))
    } else {
        None
    };
    let prev = p.sig_actions.lock().get(sig);
    if let Some(a) = new {
        p.sig_actions.lock().set(sig, a)?;
    }
    if old != 0 {
        p.mem.copy_to_user(VirtAddr(old), &prev.to_bytes())?;
    }
    Ok(0)
}

/// rt_sigprocmask(how, set, oldset, sigsetsize)
pub fn rt_sigprocmask(
    p: &mut Process,
    how: u64,
    set: u64,
    old: u64,
    size: u64,
) -> Result<u64, Errno> {
    const SIG_BLOCK: u64 = 0;
    const SIG_UNBLOCK: u64 = 1;
    const SIG_SETMASK: u64 = 2;
    if size != SIGSET_SIZE {
        return Err(Errno::EINVAL);
    }
    let prev = p.sig_blocked;
    if set != 0 {
        let mut b = [0u8; 8];
        p.mem.copy_from_user(VirtAddr(set), &mut b)?;
        let m = u64::from_le_bytes(b);
        let blocked = match how {
            SIG_BLOCK => prev | m,
            SIG_UNBLOCK => prev & !m,
            SIG_SETMASK => m,
            _ => return Err(Errno::EINVAL),
        };
        p.set_sig_blocked(blocked);
    }
    if old != 0 {
        p.mem.copy_to_user(VirtAddr(old), &prev.to_le_bytes())?;
    }
    Ok(0)
}

/// rt_sigsuspend(mask, sigsetsize):マスクを一時的に `mask` にして、シグナルを待つ。
/// いつも EINTR で戻る(ハンドラが動いたあと、マスクは元に戻る)
pub fn rt_sigsuspend(p: &mut Process, mask: u64, size: u64) -> Result<u64, Errno> {
    if size != SIGSET_SIZE {
        return Err(Errno::EINVAL);
    }
    let mut b = [0u8; 8];
    p.mem.copy_from_user(VirtAddr(mask), &mut b)?;
    p.saved_mask = Some(p.sig_blocked);
    p.set_sig_blocked(u64::from_le_bytes(b));
    // 待ち行列には登録しない(シグナルを送る側が、スレッドを直接起こす)
    crate::wait::wait_event_intr(&[], || None::<()>)?;
    Err(Errno::EINTR)
}

/// rt_sigpending(set, sigsetsize):マスクされて保留になっているもの
pub fn rt_sigpending(p: &mut Process, set: u64, size: u64) -> Result<u64, Errno> {
    if size != SIGSET_SIZE {
        return Err(Errno::EINVAL);
    }
    let pending = PROCESSES.pending(p.pid) & p.sig_blocked;
    p.mem.copy_to_user(VirtAddr(set), &pending.to_le_bytes())?;
    Ok(0)
}

/// kill(pid, sig)。pid が 0 か負(プロセスのグループ)は、まだグループがないので自分のプロセス
pub fn kill(p: &mut Process, pid: i64, sig: u64) -> Result<u64, Errno> {
    if sig != 0 && !valid(sig) {
        return Err(Errno::EINVAL);
    }
    let pid = pid as i32;
    if pid > 0 {
        check_permission(p, pid as Pid, sig)?;
        PROCESSES.send_group(pid as Pid, sig as u32)?;
        return Ok(0);
    }
    // 0:自分のグループ、-1:自分と init(1)のほかの全部、それより小さい:グループ -pid
    let targets: alloc::vec::Vec<Pid> = match pid {
        -1 => PROCESSES
            .all_processes()
            .into_iter()
            .filter(|&t| t != 1 && t != p.tgid)
            .collect(),
        0 => {
            let (pgid, _) = PROCESSES.job_of(p.tgid).ok_or(Errno::ESRCH)?;
            PROCESSES.members_of(pgid)
        }
        _ => PROCESSES.members_of(pid.unsigned_abs() as Pid),
    };
    if targets.is_empty() {
        return Err(Errno::ESRCH);
    }
    // 送ってよい相手にだけ送る。1 つも送れなければ EPERM。グループにはまだ回収されていない
    // ゾンビもいる(ESRCH)。Linux と同じく、ゾンビへのシグナルは黙って捨てて、送れたことにする
    let mut sent = false;
    for t in targets {
        match check_permission(p, t, sig) {
            Ok(()) => match PROCESSES.send_group(t, sig as u32) {
                Ok(()) | Err(Errno::ESRCH) => sent = true,
                Err(e) => return Err(e),
            },
            Err(Errno::ESRCH) => sent = true,
            Err(_) => {}
        }
    }
    if sent { Ok(0) } else { Err(Errno::EPERM) }
}

/// スレッド `target` にシグナル `sig` を送ってよいか(ADR-0005)。SIGCONT は同じセッションなら
/// いつでも送れる(シェルが、su などで別のユーザーになったジョブを続けさせるため。Linux と同じ)
fn check_permission(p: &Process, target: Pid, sig: u64) -> Result<(), Errno> {
    let ids = PROCESSES.ids_of(target).ok_or(Errno::ESRCH)?;
    let same_session = || {
        let mine = PROCESSES.job_of(p.tgid).map(|(_, sid)| sid);
        let theirs = PROCESSES.job_of(target).map(|(_, sid)| sid);
        mine.is_some() && mine == theirs
    };
    if p.cred.may_signal(ids) || (sig == crate::signal::SIGCONT as u64 && same_session()) {
        Ok(())
    } else {
        Err(Errno::EPERM)
    }
}

/// tgkill(tgid, tid, sig) / tkill(tid, sig):スレッドを指して送る
pub fn tgkill(p: &mut Process, tgid: Option<u64>, tid: u64, sig: u64) -> Result<u64, Errno> {
    if sig != 0 && !valid(sig) {
        return Err(Errno::EINVAL);
    }
    let tid = tid as Pid;
    if PROCESSES.group_of(tid).is_some() {
        check_permission(p, tid, sig)?;
    }
    match PROCESSES.group_of(tid) {
        Some(g) if tgid.is_none_or(|t| t as Pid == g) => {
            if sig != 0 {
                PROCESSES.send(tid, sig as u32);
            }
            Ok(0)
        }
        _ => Err(Errno::ESRCH),
    }
}

/// siginfo_t(128 バイト)を書く。添えた情報がなければ si_code = SI_USER(0)
fn write_siginfo(
    p: &mut Process,
    at: u64,
    sig: u32,
    detail: Option<crate::signal::SigDetail>,
) -> Result<(), Errno> {
    let d = detail.unwrap_or_default();
    let mut b = [0u8; 128];
    b[..4].copy_from_slice(&(sig as i32).to_le_bytes());
    b[8..12].copy_from_slice(&d.code.to_le_bytes());
    b[16..20].copy_from_slice(&d.pid.to_le_bytes());
    b[20..24].copy_from_slice(&d.uid.to_le_bytes());
    b[24..32].copy_from_slice(&d.value.to_le_bytes());
    p.mem.copy_to_user(VirtAddr(at), &b)
}

/// rt_sigtimedwait(set, info, timeout, sigsetsize):`set` のシグナルのどれかが来るまで待ち、
/// 取り出して番号を返す(ハンドラは呼ばない。ふつうは前もってブロックしておく)。
/// 待ち時間が過ぎたら EAGAIN、`set` にないシグナル(ブロックしていないもの)が来たら EINTR
pub fn rt_sigtimedwait(
    p: &mut Process,
    set: u64,
    info: u64,
    timeout: u64,
    size: u64,
) -> Result<u64, Errno> {
    use crate::signal::{SIGKILL, SIGSTOP, bit};
    if size != 8 {
        return Err(Errno::EINVAL);
    }
    let mut b = [0u8; 8];
    p.mem.copy_from_user(VirtAddr(set), &mut b)?;
    let wanted = u64::from_le_bytes(b) & !(bit(SIGKILL) | bit(SIGSTOP));
    let deadline = if timeout == 0 {
        None
    } else {
        Some(crate::time::now_ns().saturating_add(super::time::read_timespec(p, timeout)?))
    };
    loop {
        if let Some((sig, detail)) = PROCESSES.take_signal_detail(p.pid, !wanted) {
            if info != 0 {
                write_siginfo(p, info, sig, detail)?;
            }
            return Ok(sig as u64);
        }
        if PROCESSES.has_signal(p.pid, p.sig_blocked) {
            return Err(Errno::EINTR);
        }
        if deadline.is_some_and(|d| crate::time::now_ns() >= d) {
            return Err(Errno::EAGAIN);
        }
        // 送られると起こされる(PROCESSES.send が sched::wake する)
        crate::sched::sleep_until(deadline.unwrap_or(u64::MAX));
    }
}
