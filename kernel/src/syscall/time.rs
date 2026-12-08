//! 待つ・時間に関するシステムコール(nanosleep、timerfd、epoll)。

use crate::Errno;
use crate::fs::epoll::{EPOLLIN, EPOLLOUT, Epoll, Interest};
use crate::fs::timerfd::TimerFd;
use crate::fs::vfs::{O_RDWR, OpenFile};
use crate::process::Process;
use alloc::sync::Arc;
use alloc::vec::Vec;
use hal::addr::VirtAddr;

pub(super) fn read_timespec(p: &mut Process, va: u64) -> Result<u64, Errno> {
    let mut b = [0u8; 16];
    p.mem.copy_from_user(VirtAddr(va), &mut b)?;
    let sec = u64::from_le_bytes(b[..8].try_into().unwrap());
    let nsec = u64::from_le_bytes(b[8..].try_into().unwrap());
    if nsec >= 1_000_000_000 {
        return Err(Errno::EINVAL);
    }
    Ok(sec.saturating_mul(1_000_000_000).saturating_add(nsec))
}

fn timespec_bytes(ns: u64) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&(ns / 1_000_000_000).to_le_bytes());
    b[8..].copy_from_slice(&(ns % 1_000_000_000).to_le_bytes());
    b
}

/// 期限まで眠る。マスクされていないシグナルが来たら EINTR(そのあと、ユーザーに戻る直前に配られる)
fn sleep_until(p: &Process, deadline: u64) -> Result<u64, Errno> {
    // スケジューラに眠らせてもらう(待つ間、ほかのタスクが CPU を使える)。
    // 待ち行列の「起こされた」印が残っていて早く起きても、期限まで眠り直す
    while crate::time::now_ns() < deadline {
        if crate::process::PROCESSES.has_signal(p.pid, p.sig_blocked) {
            return Err(Errno::EINTR);
        }
        crate::sched::sleep_until(deadline);
    }
    Ok(0)
}

/// nanosleep(req, rem)
pub fn nanosleep(p: &mut Process, req: u64) -> Result<u64, Errno> {
    let wait = read_timespec(p, req)?;
    sleep_until(p, crate::time::now_ns().saturating_add(wait))
}

const TIMER_ABSTIME: u64 = 1;

/// clock_nanosleep(clock, flags, req, rem)
pub fn clock_nanosleep(p: &mut Process, clock: u64, flags: u64, req: u64) -> Result<u64, Errno> {
    let t = read_timespec(p, req)?;
    let deadline = if flags & TIMER_ABSTIME != 0 {
        // 実時間の時計なら、起動からの時間に直す
        if clock == 0 {
            crate::time::realtime_to_boot(t)
        } else {
            t
        }
    } else {
        crate::time::now_ns().saturating_add(t)
    };
    sleep_until(p, deadline)
}

fn timerfd(p: &Process, fd: u64) -> Result<Arc<OpenFile>, Errno> {
    let f = p.fds.get(fd)?;
    if f.file.as_any().is_some_and(|a| a.is::<TimerFd>()) {
        Ok(f)
    } else {
        Err(Errno::EINVAL)
    }
}

/// timerfd_create(clockid, flags)
pub fn timerfd_create(p: &mut Process) -> Result<u64, Errno> {
    let fd = p
        .fds
        .insert(OpenFile::new(Arc::new(TimerFd::new()), O_RDWR))?;
    Ok(fd as u64)
}

/// timerfd_settime(fd, flags, new_value, old_value)
pub fn timerfd_settime(
    p: &mut Process,
    fd: u64,
    flags: u64,
    new: u64,
    old: u64,
) -> Result<u64, Errno> {
    let f = timerfd(p, fd)?;
    let t = f
        .file
        .as_any()
        .and_then(|a| a.downcast_ref::<TimerFd>())
        .expect("checked above");
    if old != 0 {
        let (interval, value) = t.get();
        let mut b = timespec_bytes(interval).to_vec();
        b.extend(timespec_bytes(value));
        p.mem.copy_to_user(VirtAddr(old), &b)?;
    }
    let interval = read_timespec(p, new)?;
    let value = read_timespec(p, new + 16)?;
    let first = match (value, flags & TIMER_ABSTIME != 0) {
        (0, _) => None, // 0 なら止める
        (v, true) => Some(v),
        (v, false) => Some(crate::time::now_ns().saturating_add(v)),
    };
    t.set(first, interval);
    Ok(0)
}

/// timerfd_gettime(fd, curr_value)
pub fn timerfd_gettime(p: &mut Process, fd: u64, curr: u64) -> Result<u64, Errno> {
    let f = timerfd(p, fd)?;
    let t = f
        .file
        .as_any()
        .and_then(|a| a.downcast_ref::<TimerFd>())
        .expect("checked above");
    let (interval, value) = t.get();
    let mut b = timespec_bytes(interval).to_vec();
    b.extend(timespec_bytes(value));
    p.mem.copy_to_user(VirtAddr(curr), &b)?;
    Ok(0)
}

/// epoll_create1(flags)
pub fn epoll_create1(p: &mut Process) -> Result<u64, Errno> {
    let fd = p
        .fds
        .insert(OpenFile::new(Arc::new(Epoll::new()), O_RDWR))?;
    Ok(fd as u64)
}

fn epoll(p: &Process, fd: u64) -> Result<Arc<OpenFile>, Errno> {
    let f = p.fds.get(fd)?;
    if f.file.as_any().is_some_and(|a| a.is::<Epoll>()) {
        Ok(f)
    } else {
        Err(Errno::EINVAL)
    }
}

const EPOLL_CTL_ADD: u64 = 1;
const EPOLL_CTL_DEL: u64 = 2;
const EPOLL_CTL_MOD: u64 = 3;

/// epoll_ctl(epfd, op, fd, event)
pub fn epoll_ctl(p: &mut Process, epfd: u64, op: u64, fd: u64, event: u64) -> Result<u64, Errno> {
    let ep = epoll(p, epfd)?;
    p.fds.get(fd)?;
    let e = ep
        .file
        .as_any()
        .and_then(|a| a.downcast_ref::<Epoll>())
        .expect("checked above");
    let read_event = |p: &mut Process| -> Result<(u32, u64), Errno> {
        let mut b = [0u8; 16];
        p.mem.copy_from_user(VirtAddr(event), &mut b)?;
        Ok((
            u32::from_le_bytes(b[..4].try_into().unwrap()),
            u64::from_le_bytes(b[8..].try_into().unwrap()),
        ))
    };
    match op {
        EPOLL_CTL_ADD => {
            let ev = read_event(p)?;
            let mut interest = e.interest.lock();
            if interest.contains_key(&fd) {
                return Err(Errno::EEXIST);
            }
            interest.insert(fd, Interest::new(ev.0, ev.1));
        }
        EPOLL_CTL_MOD => {
            let ev = read_event(p)?;
            *e.interest.lock().get_mut(&fd).ok_or(Errno::ENOENT)? = Interest::new(ev.0, ev.1);
        }
        EPOLL_CTL_DEL => {
            e.interest.lock().remove(&fd).ok_or(Errno::ENOENT)?;
        }
        _ => return Err(Errno::EINVAL),
    }
    Ok(0)
}

/// epoll_pwait(epfd, events, maxevents, timeout(ミリ秒、-1 なら無期限), sigmask)
pub fn epoll_pwait(
    p: &mut Process,
    epfd: u64,
    events: u64,
    max: u64,
    timeout: i32,
) -> Result<u64, Errno> {
    if max == 0 {
        return Err(Errno::EINVAL);
    }
    let ep = epoll(p, epfd)?;
    let e = ep
        .file
        .as_any()
        .and_then(|a| a.downcast_ref::<Epoll>())
        .expect("checked above");
    let deadline = (timeout >= 0).then(|| crate::time::now_ns() + timeout as u64 * 1_000_000);
    loop {
        // 登録してから見る(見たあと、眠る前に読めるようになっても、起こしてもらえる)
        let reg = crate::wait::register_poll();
        // 見る前の出来事の回数(見ている間に起きた出来事は、次に見るときに分かる)
        let now = crate::wait::poll_events();
        let mut wake_at = deadline;
        let fds: Vec<u64> = e.interest.lock().keys().copied().collect();
        let mut out = Vec::new();
        for fd in fds {
            let Ok(f) = p.fds.get(fd) else { continue };
            wake_at = crate::wait::earliest(wake_at, f.file.next_event_at());
            let Some(want) = e.interest.lock().get(&fd).map(|i| i.events) else {
                continue;
            };
            let mut ready = 0;
            if want & EPOLLIN != 0 && f.file.poll_readable() {
                ready |= EPOLLIN;
            }
            if want & EPOLLOUT != 0 && f.file.poll_writable() {
                ready |= EPOLLOUT;
            }
            let (got, data) = match e.interest.lock().get_mut(&fd) {
                Some(i) => (i.report(ready, now), i.data),
                None => continue,
            };
            if got != 0 {
                out.extend_from_slice(&got.to_le_bytes());
                out.extend_from_slice(&[0u8; 4]);
                out.extend_from_slice(&data.to_le_bytes());
                if out.len() / 16 == max as usize {
                    break;
                }
            }
        }
        if !out.is_empty() || deadline.is_some_and(|d| crate::time::now_ns() >= d) {
            p.mem.copy_to_user(VirtAddr(events), &out)?;
            return Ok(out.len() as u64 / 16);
        }
        if crate::process::PROCESSES.has_signal(p.pid, p.sig_blocked) {
            return Err(Errno::EINTR);
        }
        reg.sleep(wake_at);
    }
}

const SIGEV_SIGNAL: i32 = 0;
const SIGEV_NONE: i32 = 1;
const SIGEV_THREAD_ID: i32 = 4;
const CLOCK_REALTIME: u64 = 0;
const CLOCK_MONOTONIC: u64 = 1;
const CLOCK_BOOTTIME: u64 = 7;

/// timer_t の番号(int)。負なら EINVAL
fn timer_id(id: u64) -> Result<u32, Errno> {
    u32::try_from(id as i32).map_err(|_| Errno::EINVAL)
}

/// timer_create(clockid, sevp, timerid):POSIX タイマを作る(止まった状態で)。
/// 時計は REALTIME、MONOTONIC、BOOTTIME(CPU 時間の時計はまだない)。
/// sevp が NULL なら、期限に SIGALRM をプロセスへ(値はタイマの番号)
pub fn timer_create(p: &mut Process, clock: u64, sevp: u64, idp: u64) -> Result<u64, Errno> {
    use crate::itimer::Notify;
    if !matches!(clock, CLOCK_REALTIME | CLOCK_MONOTONIC | CLOCK_BOOTTIME) {
        return Err(Errno::EINVAL);
    }
    let (notify, value) = if sevp == 0 {
        (Notify::Group(crate::signal::SIGALRM), None)
    } else {
        // struct sigevent { sigval value; int signo; int notify; int tid; ... }
        let mut b = [0u8; 20];
        p.mem.copy_from_user(VirtAddr(sevp), &mut b)?;
        let value = u64::from_le_bytes(b[..8].try_into().unwrap());
        let signo = i32::from_le_bytes(b[8..12].try_into().unwrap());
        let how = i32::from_le_bytes(b[12..16].try_into().unwrap());
        let tid = i32::from_le_bytes(b[16..20].try_into().unwrap());
        let sig = || {
            u32::try_from(signo)
                .ok()
                .filter(|&s| crate::signal::valid(s as u64))
                .ok_or(Errno::EINVAL)
        };
        let notify = match how {
            SIGEV_NONE => Notify::None,
            SIGEV_SIGNAL => Notify::Group(sig()?),
            // 自分のプロセスのスレッドだけ
            SIGEV_THREAD_ID => {
                let tid = u32::try_from(tid).map_err(|_| Errno::EINVAL)?;
                if crate::process::PROCESSES.group_of(tid) != Some(p.process_id()) {
                    return Err(Errno::EINVAL);
                }
                Notify::Thread(tid, sig()?)
            }
            // SIGEV_THREAD はライブラリ(musl)が SIGEV_THREAD_ID で作る
            _ => return Err(Errno::EINVAL),
        };
        (notify, Some(value))
    };
    let pid = p.process_id();
    let id = crate::itimer::create(pid, notify, value, clock == CLOCK_REALTIME)?;
    if let Err(e) = p
        .mem
        .copy_to_user(VirtAddr(idp), &(id as i32).to_le_bytes())
    {
        let _ = crate::itimer::delete(pid, id);
        return Err(e);
    }
    Ok(0)
}

fn write_itimerspec(p: &mut Process, at: u64, (rest, interval): (u64, u64)) -> Result<(), Errno> {
    let mut b = timespec_bytes(interval).to_vec();
    b.extend(timespec_bytes(rest));
    p.mem.copy_to_user(VirtAddr(at), &b)
}

/// timer_settime(id, flags, new, old):値 0 なら止める。TIMER_ABSTIME なら値は時計の時刻
pub fn timer_settime(
    p: &mut Process,
    id: u64,
    flags: u64,
    new: u64,
    old: u64,
) -> Result<u64, Errno> {
    let id = timer_id(id)?;
    let pid = p.process_id();
    let interval = read_timespec(p, new)?;
    let value = read_timespec(p, new + 16)?;
    let deadline = match (value, flags & TIMER_ABSTIME != 0) {
        (0, _) => None,
        (v, true) if crate::itimer::is_realtime(pid, id)? => Some(crate::time::realtime_to_boot(v)),
        (v, true) => Some(v),
        (v, false) => Some(crate::time::now_ns().saturating_add(v)),
    };
    let before = crate::itimer::arm(pid, id, deadline, interval)?;
    crate::process::PROCESSES.cancel_timer_signal(pid, id);
    if old != 0 {
        write_itimerspec(p, old, before)?;
    }
    Ok(0)
}

/// timer_gettime(id, curr):(間隔, 残り)
pub fn timer_gettime(p: &mut Process, id: u64, curr: u64) -> Result<u64, Errno> {
    let now = crate::itimer::query(p.process_id(), timer_id(id)?)?;
    write_itimerspec(p, curr, now)?;
    Ok(0)
}

/// timer_getoverrun(id):最後に届いたシグナルのときに、取りこぼしていた回数
pub fn timer_getoverrun(p: &mut Process, id: u64) -> Result<u64, Errno> {
    Ok(crate::itimer::overrun(p.process_id(), timer_id(id)?)? as u64)
}

/// timer_delete(id)
pub fn timer_delete(p: &mut Process, id: u64) -> Result<u64, Errno> {
    let id = timer_id(id)?;
    crate::itimer::delete(p.process_id(), id)?;
    crate::process::PROCESSES.cancel_timer_signal(p.process_id(), id);
    Ok(0)
}
