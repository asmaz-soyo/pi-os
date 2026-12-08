//! ptrace:ほかのプロセスを止めて、レジスタとメモリを覗く(strace や gdb の土台)。
//!
//! 作ったのは、strace のような道具に要る最小限。
//! - 子が `PTRACE_TRACEME` で、親に見張ってもらう
//! - 見張られているプロセスは、execve のあとに SIGTRAP で止まる。`PTRACE_SYSCALL` で続けると、
//!   次のシステムコールの入口と出口でも止まる(`PTRACE_O_TRACESYSGOOD` なら SIGTRAP | 0x80)
//! - 止まると、親の wait4 が「止まった」(WIFSTOPPED)を返す。WUNTRACED がなくても返す
//! - 止まっている間、親はレジスタ(`PTRACE_GETREGSET`)とメモリ(`PTRACE_PEEKDATA`)を読み、
//!   `PTRACE_CONT` / `PTRACE_SYSCALL` で続け、`PTRACE_KILL` で終わらせる
//!
//! シグナルを配るたびに止まる動き(signal-delivery-stop)と、PTRACE_ATTACH はまだない。
//!
//! 表(誰が誰を見張っているか、止まっているか)はハードウェアを知らないので、ホストで確かめる。
//! 止まって眠るのは `stop`、表だけを変えるのは `enter_stop` / `resume`。

use crate::Errno;
use crate::mm::user::UserMemory;
use crate::process::Pid;
use crate::sync::SpinLock;
use crate::wait::WaitQueue;
use alloc::collections::BTreeMap;
use core::sync::atomic::{AtomicUsize, Ordering};

/// 止まったときのレジスタ(Linux の user_pt_regs:x0〜x30、sp、pc、pstate)
pub type Regs = [u64; 34];

/// PTRACE_O_TRACESYSGOOD:システムコールで止まったときのシグナルを SIGTRAP | 0x80 にする
pub const O_TRACESYSGOOD: u64 = 1;

/// 止まった理由
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// システムコールの入口か出口(PTRACE_SYSCALL で続けたとき)
    Syscall,
    /// execve が終わった
    Exec,
}

struct Trace {
    /// 見張っているプロセス(tgid)
    tracer: Pid,
    options: u64,
    /// 次のシステムコールでも止まる(PTRACE_SYSCALL で続けた)
    syscalls: bool,
    /// 止まっている:(親に知らせるシグナル, まだ wait4 で報告していない)
    stopped: Option<(u32, bool)>,
    regs: Regs,
    /// 止まっているプロセスのメモリ(PEEKDATA で読む)
    mem: Option<UserMemory>,
}

static TRACES: SpinLock<BTreeMap<Pid, Trace>> = SpinLock::new(BTreeMap::new());
/// 表にいる数。システムコールのたびに調べるので、誰も見張られていなければロックを取らずに済ませる
static TRACED: AtomicUsize = AtomicUsize::new(0);
/// 止まっているプロセスが、続けられるのを待つ
pub static PTRACE_WQ: WaitQueue = WaitQueue::new();

/// `tid` を `tracer` に見張ってもらう(PTRACE_TRACEME)。もう見張られていれば EPERM
pub fn traceme(tid: Pid, tracer: Pid) -> Result<(), Errno> {
    let mut t = TRACES.lock();
    if t.contains_key(&tid) {
        return Err(Errno::EPERM);
    }
    TRACED.fetch_add(1, Ordering::Relaxed);
    t.insert(
        tid,
        Trace {
            tracer,
            options: 0,
            syscalls: false,
            stopped: None,
            regs: [0; 34],
            mem: None,
        },
    );
    Ok(())
}

pub fn is_traced(tid: Pid) -> bool {
    TRACED.load(Ordering::Relaxed) != 0 && TRACES.lock().contains_key(&tid)
}

/// システムコールの入口と出口で止まるか
pub fn stops_at_syscalls(tid: Pid) -> bool {
    TRACED.load(Ordering::Relaxed) != 0 && TRACES.lock().get(&tid).is_some_and(|t| t.syscalls)
}

/// 止まった印を付ける(眠らない)。親に知らせるシグナルを返す。見張られていなければ None
pub fn enter_stop(tid: Pid, why: Why, regs: Regs, mem: Option<UserMemory>) -> Option<u32> {
    let mut traces = TRACES.lock();
    let t = traces.get_mut(&tid)?;
    let mut sig = crate::signal::SIGTRAP;
    if why == Why::Syscall && t.options & O_TRACESYSGOOD != 0 {
        sig |= 0x80;
    }
    t.stopped = Some((sig, true));
    t.regs = regs;
    t.mem = mem;
    Some(sig)
}

/// 止まって、見張っている親が続けるまで(か SIGKILL が来るまで)眠る。見張られていなければすぐ返る
pub fn stop(tid: Pid, why: Why, regs: Regs, mem: Option<UserMemory>) {
    if enter_stop(tid, why, regs, mem).is_none() {
        return;
    }
    // 親の wait4 を起こし、SIGCHLD を送る
    crate::process::PROCESSES.child_changed(tid);
    let kill = crate::signal::bit(crate::signal::SIGKILL);
    crate::wait::wait_event(&[&PTRACE_WQ], None, || {
        let running = TRACES.lock().get(&tid).is_none_or(|t| t.stopped.is_none());
        (running || crate::process::PROCESSES.pending(tid) & kill != 0).then_some(())
    });
}

/// `tracer` の子のうち、止まってまだ報告していないものを 1 つ(wait4 が使う)。報告済みにする
pub fn take_report(tracer: Pid, pid: Option<Pid>) -> Option<(Pid, u32)> {
    let mut traces = TRACES.lock();
    let (tid, t) = traces.iter_mut().find(|(tid, t)| {
        t.tracer == tracer && pid.is_none_or(|p| p == **tid) && matches!(t.stopped, Some((_, true)))
    })?;
    let (sig, _) = t.stopped.as_mut()?;
    let sig = *sig;
    t.stopped = Some((sig, false));
    Some((*tid, sig))
}

/// `tracer` が見張っていて、止まっている `tid` に `f` をする。そうでなければ ESRCH(Linux と同じ)
fn with_stopped<R>(tracer: Pid, tid: Pid, f: impl FnOnce(&mut Trace) -> R) -> Result<R, Errno> {
    let mut traces = TRACES.lock();
    match traces.get_mut(&tid) {
        Some(t) if t.tracer == tracer && t.stopped.is_some() => Ok(f(t)),
        _ => Err(Errno::ESRCH),
    }
}

/// 続ける(PTRACE_CONT は `syscalls` = false、PTRACE_SYSCALL は true)
pub fn resume(tracer: Pid, tid: Pid, syscalls: bool) -> Result<(), Errno> {
    with_stopped(tracer, tid, |t| {
        t.syscalls = syscalls;
        t.stopped = None;
        t.mem = None;
    })?;
    PTRACE_WQ.wake_all();
    Ok(())
}

pub fn set_options(tracer: Pid, tid: Pid, options: u64) -> Result<(), Errno> {
    if options & !O_TRACESYSGOOD != 0 {
        return Err(Errno::EINVAL);
    }
    with_stopped(tracer, tid, |t| t.options = options)
}

/// 止まったときのレジスタ
pub fn regs(tracer: Pid, tid: Pid) -> Result<Regs, Errno> {
    with_stopped(tracer, tid, |t| t.regs)
}

/// 止まっているプロセスのメモリの `addr` から 8 バイト
pub fn peek(tracer: Pid, tid: Pid, addr: u64) -> Result<u64, Errno> {
    let mut mem =
        with_stopped(tracer, tid, |t| t.mem.as_ref().map(UserMemory::share))?.ok_or(Errno::EIO)?;
    let mut word = [0u8; 8];
    mem.copy_from_user(hal::addr::VirtAddr(addr), &mut word)
        .map_err(|_| Errno::EIO)?;
    Ok(u64::from_le_bytes(word))
}

/// 終わったプロセスを表から外す。見張っていた子がいれば見張りを外し、止まっていれば続けさせる
/// (Linux と同じ。外さないと、止まった子が永久に眠る)
pub fn forget(tid: Pid) {
    let mut traces = TRACES.lock();
    let before = traces.len();
    traces.retain(|tracee, t| *tracee != tid && t.tracer != tid);
    if traces.len() != before {
        TRACED.fetch_sub(before - traces.len(), Ordering::Relaxed);
        drop(traces);
        PTRACE_WQ.wake_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mm::user::tests::memory;
    use crate::signal::SIGTRAP;

    #[test]
    fn a_stopped_tracee_is_reported_once_and_resumed_by_its_tracer() {
        // 番号はほかのテストと重ならないように大きく
        let (tracee, tracer) = (9001, 9000);
        assert_eq!(
            enter_stop(tracee, Why::Exec, [0; 34], None),
            None,
            "not traced"
        );
        traceme(tracee, tracer).unwrap();
        assert_eq!(traceme(tracee, tracer), Err(Errno::EPERM));
        let mut regs = [0u64; 34];
        regs[8] = 64; // x8 はシステムコールの番号
        assert_eq!(enter_stop(tracee, Why::Exec, regs, None), Some(SIGTRAP));
        assert_eq!(take_report(tracer, None), Some((tracee, SIGTRAP)));
        assert_eq!(take_report(tracer, None), None, "reported once");
        assert_eq!(regs_of(tracer, tracee)[8], 64);
        // ほかのプロセスからは見えない
        assert_eq!(super::regs(1, tracee), Err(Errno::ESRCH));
        assert_eq!(resume(1, tracee, true), Err(Errno::ESRCH));
        resume(tracer, tracee, true).unwrap();
        assert!(stops_at_syscalls(tracee));
        assert_eq!(super::regs(tracer, tracee), Err(Errno::ESRCH), "running");
        forget(tracee);
        assert!(!is_traced(tracee));
    }

    fn regs_of(tracer: Pid, tid: Pid) -> Regs {
        super::regs(tracer, tid).unwrap()
    }

    #[test]
    fn a_tracer_that_exits_lets_its_stopped_tracee_go() {
        let (tracee, tracer) = (9031, 9030);
        traceme(tracee, tracer).unwrap();
        enter_stop(tracee, Why::Exec, [0; 34], None);
        forget(tracer);
        assert!(!is_traced(tracee));
        assert!(!stops_at_syscalls(tracee));
    }

    #[test]
    fn tracesysgood_marks_syscall_stops() {
        let (tracee, tracer) = (9011, 9010);
        traceme(tracee, tracer).unwrap();
        enter_stop(tracee, Why::Exec, [0; 34], None);
        set_options(tracer, tracee, O_TRACESYSGOOD).unwrap();
        assert_eq!(set_options(tracer, tracee, 0x100), Err(Errno::EINVAL));
        resume(tracer, tracee, true).unwrap();
        assert_eq!(
            enter_stop(tracee, Why::Syscall, [0; 34], None),
            Some(SIGTRAP | 0x80)
        );
        // exec の止まり方は、ただの SIGTRAP のまま
        resume(tracer, tracee, true).unwrap();
        assert_eq!(enter_stop(tracee, Why::Exec, [0; 34], None), Some(SIGTRAP));
        forget(tracee);
    }

    #[test]
    fn the_tracer_reads_the_stopped_process_memory() {
        let (tracee, tracer) = (9021, 9020);
        let (mut mem, _) = memory();
        let at = hal::addr::VirtAddr(0x40_0000);
        mem.map_zeroed(at, 4096, hal::mmu::MapFlags::USER_RW)
            .unwrap();
        mem.copy_to_user(at, b"peekaboo").unwrap();
        traceme(tracee, tracer).unwrap();
        assert_eq!(peek(tracer, tracee, at.0), Err(Errno::ESRCH), "not stopped");
        enter_stop(tracee, Why::Syscall, [0; 34], Some(mem.share()));
        assert_eq!(
            peek(tracer, tracee, at.0),
            Ok(u64::from_le_bytes(*b"peekaboo"))
        );
        assert_eq!(peek(tracer, tracee, 0x10), Err(Errno::EIO));
        forget(tracee);
    }
}
