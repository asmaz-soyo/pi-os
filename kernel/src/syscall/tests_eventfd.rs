//! eventfd のテスト。

use super::tests::{SCRATCH, call, err, get, process, put};
use super::*;
use crate::Errno;

const EFD_SEMAPHORE: u64 = 1;
const EFD_NONBLOCK: u64 = 0o4000;
const EFD_CLOEXEC: u64 = 0o2000000;

fn eventfd(p: &mut crate::process::Process, init: u64, flags: u64) -> u64 {
    call(p, nr::EVENTFD2, [init, flags, 0, 0, 0, 0])
}

/// 8 バイトを読み、数として返す
fn read_count(p: &mut crate::process::Process, fd: u64) -> u64 {
    assert_eq!(call(p, nr::READ, [fd, SCRATCH, 8, 0, 0, 0]), 8);
    u64::from_le_bytes(get(p, SCRATCH, 8).try_into().unwrap())
}

fn write_count(p: &mut crate::process::Process, fd: u64, n: u64) -> u64 {
    put(p, SCRATCH + 0x100, &n.to_le_bytes());
    call(p, nr::WRITE, [fd, SCRATCH + 0x100, 8, 0, 0, 0])
}

#[test]
fn eventfd_adds_writes_and_a_read_takes_the_whole_count() {
    // tokio は、epoll で待っているスレッドを起こすのに eventfd に書く
    let (mut p, _) = process();
    let fd = eventfd(&mut p, 3, 0);
    assert_eq!(read_count(&mut p, fd), 3);
    assert_eq!(write_count(&mut p, fd, 5), 8);
    assert_eq!(write_count(&mut p, fd, 2), 8);
    assert_eq!(read_count(&mut p, fd), 7);
}

#[test]
fn a_semaphore_eventfd_gives_one_at_a_time() {
    let (mut p, _) = process();
    let fd = eventfd(&mut p, 2, EFD_SEMAPHORE | EFD_NONBLOCK);
    assert_eq!(read_count(&mut p, fd), 1);
    assert_eq!(read_count(&mut p, fd), 1);
    assert_eq!(
        call(&mut p, nr::READ, [fd, SCRATCH, 8, 0, 0, 0]),
        err(Errno::EAGAIN)
    );
}

#[test]
fn a_nonblocking_eventfd_says_eagain_instead_of_waiting() {
    let (mut p, _) = process();
    let fd = eventfd(&mut p, 0, EFD_NONBLOCK);
    assert_eq!(
        call(&mut p, nr::READ, [fd, SCRATCH, 8, 0, 0, 0]),
        err(Errno::EAGAIN)
    );
    // 数えは u64::MAX - 1 まで。あふれる書き込みは待つ(待たないなら EAGAIN)
    assert_eq!(write_count(&mut p, fd, u64::MAX - 1), 8);
    assert_eq!(write_count(&mut p, fd, 1), err(Errno::EAGAIN));
    assert_eq!(read_count(&mut p, fd), u64::MAX - 1);
}

#[test]
fn eventfd_rejects_short_buffers_the_largest_value_and_unknown_flags() {
    let (mut p, _) = process();
    let fd = eventfd(&mut p, 1, EFD_NONBLOCK);
    assert_eq!(
        call(&mut p, nr::READ, [fd, SCRATCH, 7, 0, 0, 0]),
        err(Errno::EINVAL)
    );
    assert_eq!(write_count(&mut p, fd, u64::MAX), err(Errno::EINVAL));
    assert_eq!(eventfd(&mut p, 0, 0o10), err(Errno::EINVAL));
}

#[test]
fn eventfd_is_readable_for_poll_only_when_the_count_is_not_zero() {
    let (mut p, _) = process();
    let fd = eventfd(&mut p, 0, EFD_NONBLOCK);
    assert!(!p.fds.get(fd).unwrap().file.poll_readable());
    write_count(&mut p, fd, 1);
    assert!(p.fds.get(fd).unwrap().file.poll_readable());
    read_count(&mut p, fd);
    assert!(!p.fds.get(fd).unwrap().file.poll_readable());
}

#[test]
fn eventfd_cloexec_marks_the_descriptor() {
    let (mut p, _) = process();
    let a = eventfd(&mut p, 0, 0);
    let b = eventfd(&mut p, 0, EFD_CLOEXEC);
    assert!(!p.fds.is_cloexec(a));
    assert!(p.fds.is_cloexec(b));
}
