//! POSIX タイマ(timer_create など)と rt_sigtimedwait のテスト。
//! 期限を見るスレッドはホストにないので、`itimer::fire_due` を直接呼ぶ

use super::tests::{SCRATCH, call, err, get, process, put};
use super::*;
use crate::Errno;
use crate::process::{PROCESSES, Process};
use crate::signal::*;

const CLOCK_MONOTONIC: u64 = 1;
const SIGEV_SIGNAL: i32 = 0;
const SIGEV_NONE: i32 = 1;
const SIGEV_THREAD: i32 = 2;
const SIGEV_THREAD_ID: i32 = 4;
const SEV: u64 = SCRATCH;
const ID: u64 = SCRATCH + 64;
const SPEC: u64 = SCRATCH + 128;
const INFO: u64 = SCRATCH + 256;
const SET: u64 = SCRATCH + 512;

/// 番号 `pid` の、表に載ったプロセス
fn process_as(pid: u32) -> Process {
    let (mut p, _) = process();
    p.pid = pid;
    p.tgid = pid;
    PROCESSES.add_info(pid, 1, "timer");
    p
}

fn sigevent(p: &mut Process, value: u64, signo: i32, notify: i32, tid: i32) {
    let mut b = [0u8; 64];
    b[..8].copy_from_slice(&value.to_le_bytes());
    b[8..12].copy_from_slice(&signo.to_le_bytes());
    b[12..16].copy_from_slice(&notify.to_le_bytes());
    b[16..20].copy_from_slice(&tid.to_le_bytes());
    put(p, SEV, &b);
}

/// itimerspec { interval, value }(ナノ秒で)
fn itimerspec(p: &mut Process, interval: u64, value: u64) {
    let mut b = [0u8; 32];
    for (i, ns) in [interval, value].into_iter().enumerate() {
        b[i * 16..i * 16 + 8].copy_from_slice(&(ns / 1_000_000_000).to_le_bytes());
        b[i * 16 + 8..i * 16 + 16].copy_from_slice(&(ns % 1_000_000_000).to_le_bytes());
    }
    put(p, SPEC, &b);
}

fn read_ns(p: &mut Process, at: u64) -> u64 {
    let b = get(p, at, 16);
    let sec = u64::from_le_bytes(b[..8].try_into().unwrap());
    let nsec = u64::from_le_bytes(b[8..].try_into().unwrap());
    sec * 1_000_000_000 + nsec
}

fn create(p: &mut Process, sev: u64) -> u64 {
    call(p, nr::TIMER_CREATE, [CLOCK_MONOTONIC, sev, ID, 0, 0, 0])
}

fn timer_id(p: &mut Process) -> u64 {
    i32::from_le_bytes(get(p, ID, 4).try_into().unwrap()) as u64
}

#[test]
fn timers_are_created_armed_read_and_deleted() {
    let mut p = process_as(9300);
    sigevent(&mut p, 0x77, SIGUSR1 as i32, SIGEV_SIGNAL, 0);
    assert_eq!(create(&mut p, SEV), 0);
    let id = timer_id(&mut p);
    assert_eq!(id, 0, "the first timer of a process is 0");
    assert_eq!(create(&mut p, 0), 0, "no sigevent: SIGALRM");
    assert_eq!(timer_id(&mut p), 1);
    // 10 秒後、間隔 1 秒
    itimerspec(&mut p, 1_000_000_000, 10_000_000_000);
    assert_eq!(call(&mut p, nr::TIMER_SETTIME, [id, 0, SPEC, 0, 0, 0]), 0);
    assert_eq!(
        call(&mut p, nr::TIMER_GETTIME, [id, SPEC + 32, 0, 0, 0, 0]),
        0
    );
    assert_eq!(read_ns(&mut p, SPEC + 32), 1_000_000_000, "interval");
    let rest = read_ns(&mut p, SPEC + 48);
    assert!(rest > 9_000_000_000 && rest <= 10_000_000_000, "{rest}");
    // 止めると、前の設定が返る
    itimerspec(&mut p, 0, 0);
    assert_eq!(
        call(&mut p, nr::TIMER_SETTIME, [id, 0, SPEC, SPEC + 32, 0, 0]),
        0
    );
    assert_eq!(read_ns(&mut p, SPEC + 32), 1_000_000_000);
    assert_eq!(
        call(&mut p, nr::TIMER_GETTIME, [id, SPEC + 32, 0, 0, 0, 0]),
        0
    );
    assert_eq!(read_ns(&mut p, SPEC + 48), 0, "stopped");
    assert_eq!(call(&mut p, nr::TIMER_GETOVERRUN, [id, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(&mut p, nr::TIMER_DELETE, [id, 0, 0, 0, 0, 0]), 0);
    assert_eq!(
        call(&mut p, nr::TIMER_DELETE, [id, 0, 0, 0, 0, 0]),
        err(Errno::EINVAL)
    );
    assert_eq!(
        call(&mut p, nr::TIMER_GETTIME, [id, SPEC, 0, 0, 0, 0]),
        err(Errno::EINVAL)
    );
    crate::itimer::forget(9300);
    PROCESSES.exit(9300, crate::process::ExitStatus::Code(0));
}

#[test]
fn timer_create_checks_the_clock_and_the_sigevent() {
    let mut p = process_as(9301);
    sigevent(&mut p, 0, SIGUSR1 as i32, SIGEV_SIGNAL, 0);
    assert_eq!(
        call(&mut p, nr::TIMER_CREATE, [99, SEV, ID, 0, 0, 0]),
        err(Errno::EINVAL)
    );
    sigevent(&mut p, 0, SIGUSR1 as i32, SIGEV_THREAD, 0);
    assert_eq!(
        create(&mut p, SEV),
        err(Errno::EINVAL),
        "SIGEV_THREAD is for libc"
    );
    sigevent(&mut p, 0, 65, SIGEV_SIGNAL, 0);
    assert_eq!(create(&mut p, SEV), err(Errno::EINVAL));
    sigevent(&mut p, 0, SIGUSR1 as i32, SIGEV_THREAD_ID, 4242);
    assert_eq!(
        create(&mut p, SEV),
        err(Errno::EINVAL),
        "not a thread of ours"
    );
    sigevent(&mut p, 0, SIGUSR1 as i32, SIGEV_THREAD_ID, 9301);
    assert_eq!(create(&mut p, SEV), 0);
    sigevent(&mut p, 0, 0, SIGEV_NONE, 0);
    assert_eq!(create(&mut p, SEV), 0);
    crate::itimer::forget(9301);
    PROCESSES.exit(9301, crate::process::ExitStatus::Code(0));
}

#[test]
fn a_timer_signal_carries_si_timer_its_value_and_overruns() {
    let mut p = process_as(9302);
    sigevent(&mut p, 0x77, SIGUSR1 as i32, SIGEV_SIGNAL, 0);
    assert_eq!(create(&mut p, SEV), 0);
    let id = timer_id(&mut p);
    put(&mut p, SET, &bit(SIGUSR1).to_le_bytes());
    // 何も来ていなければ、待ち時間 0 で EAGAIN
    put(&mut p, SPEC, &[0; 16]);
    assert_eq!(
        call(&mut p, nr::RT_SIGTIMEDWAIT, [SET, INFO, SPEC, 8, 0, 0]),
        err(Errno::EAGAIN)
    );
    // 1 ナノ秒後から 1 ミリ秒ごと
    itimerspec(&mut p, 1_000_000, 1);
    assert_eq!(call(&mut p, nr::TIMER_SETTIME, [id, 0, SPEC, 0, 0, 0]), 0);
    crate::itimer::fire_due();
    assert_eq!(PROCESSES.pending(9302), bit(SIGUSR1));
    // 受け取る前にもう一度期限が来る:新しいシグナルにはならず、取りこぼしに数える
    std::thread::sleep(std::time::Duration::from_millis(3));
    crate::itimer::fire_due();
    assert_eq!(
        call(&mut p, nr::RT_SIGTIMEDWAIT, [SET, INFO, 0, 8, 0, 0]),
        SIGUSR1 as u64
    );
    let info = get(&mut p, INFO, 32);
    assert_eq!(&info[..4], &(SIGUSR1 as i32).to_le_bytes(), "si_signo");
    assert_eq!(&info[8..12], &SI_TIMER.to_le_bytes(), "si_code");
    assert_eq!(&info[16..20], &(id as i32).to_le_bytes(), "si_timerid");
    let overrun = i32::from_le_bytes(info[20..24].try_into().unwrap());
    assert!(overrun >= 1, "si_overrun {overrun}");
    assert_eq!(&info[24..32], &0x77u64.to_le_bytes(), "si_value");
    assert_eq!(
        call(&mut p, nr::TIMER_GETOVERRUN, [id, 0, 0, 0, 0, 0]),
        overrun as u64
    );
    assert_eq!(PROCESSES.pending(9302), 0);
    itimerspec(&mut p, 0, 0);
    assert_eq!(call(&mut p, nr::TIMER_SETTIME, [id, 0, SPEC, 0, 0, 0]), 0);
    assert_eq!(
        call(&mut p, nr::TIMER_GETOVERRUN, [id, 0, 0, 0, 0, 0]),
        0,
        "settime resets it"
    );
    crate::itimer::forget(9302);
    PROCESSES.exit(9302, crate::process::ExitStatus::Code(0));
}

#[test]
fn setting_or_deleting_a_timer_drops_its_pending_signal() {
    let mut p = process_as(9304);
    sigevent(&mut p, 0, SIGUSR1 as i32, SIGEV_SIGNAL, 0);
    assert_eq!(create(&mut p, SEV), 0);
    let id = timer_id(&mut p);
    itimerspec(&mut p, 0, 1);
    assert_eq!(call(&mut p, nr::TIMER_SETTIME, [id, 0, SPEC, 0, 0, 0]), 0);
    crate::itimer::fire_due();
    assert_eq!(PROCESSES.pending(9304), bit(SIGUSR1));
    itimerspec(&mut p, 0, 0);
    assert_eq!(call(&mut p, nr::TIMER_SETTIME, [id, 0, SPEC, 0, 0, 0]), 0);
    assert_eq!(PROCESSES.pending(9304), 0, "settime drops it");
    itimerspec(&mut p, 0, 1);
    assert_eq!(call(&mut p, nr::TIMER_SETTIME, [id, 0, SPEC, 0, 0, 0]), 0);
    crate::itimer::fire_due();
    assert_eq!(call(&mut p, nr::TIMER_DELETE, [id, 0, 0, 0, 0, 0]), 0);
    assert_eq!(PROCESSES.pending(9304), 0, "delete drops it");
    PROCESSES.exit(9304, crate::process::ExitStatus::Code(0));
}

#[test]
fn sigtimedwait_takes_an_ordinary_signal_and_checks_its_arguments() {
    let mut p = process_as(9303);
    PROCESSES.send(9303, SIGUSR2);
    put(&mut p, SET, &bit(SIGUSR2).to_le_bytes());
    assert_eq!(
        call(&mut p, nr::RT_SIGTIMEDWAIT, [SET, INFO, 0, 8, 0, 0]),
        SIGUSR2 as u64
    );
    let info = get(&mut p, INFO, 12);
    assert_eq!(&info[8..12], &0i32.to_le_bytes(), "SI_USER");
    assert_eq!(
        call(&mut p, nr::RT_SIGTIMEDWAIT, [SET, INFO, 0, 4, 0, 0]),
        err(Errno::EINVAL)
    );
    PROCESSES.exit(9303, crate::process::ExitStatus::Code(0));
}
