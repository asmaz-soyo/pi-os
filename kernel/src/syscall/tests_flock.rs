//! flock のテスト。ロックは「開いたファイル」(open で作ったもの。dup と fork で共有)に付く。

use super::tests::{call, err, open, process};
use super::*;
use crate::Errno;

const LOCK_SH: u64 = 1;
const LOCK_EX: u64 = 2;
const LOCK_NB: u64 = 4;
const LOCK_UN: u64 = 8;
const O_RDWR_CREAT: u64 = 0o2 | 0o100;

fn flock(p: &mut crate::process::Process, fd: u64, op: u64) -> u64 {
    call(p, nr::FLOCK, [fd, op, 0, 0, 0, 0])
}

#[test]
fn an_exclusive_lock_keeps_out_other_opens_of_the_same_file() {
    // uv はキャッシュの場所をロックして、同時に動く uv どうしがぶつからないようにする
    let (mut p, _) = process();
    let a = open(&mut p, b"/tmp/lock1", O_RDWR_CREAT);
    let b = open(&mut p, b"/tmp/lock1", O_RDWR_CREAT);
    assert_eq!(flock(&mut p, a, LOCK_EX), 0);
    // 同じプロセスでも、別に開いたものはぶつかる
    assert_eq!(flock(&mut p, b, LOCK_SH | LOCK_NB), err(Errno::EAGAIN));
    assert_eq!(flock(&mut p, b, LOCK_EX | LOCK_NB), err(Errno::EAGAIN));
    assert_eq!(flock(&mut p, a, LOCK_UN), 0);
    assert_eq!(flock(&mut p, b, LOCK_EX | LOCK_NB), 0);
    // ほかのファイルとはぶつからない
    let c = open(&mut p, b"/tmp/lock2", O_RDWR_CREAT);
    assert_eq!(flock(&mut p, c, LOCK_EX | LOCK_NB), 0);
}

#[test]
fn shared_locks_coexist_and_a_lock_can_be_converted() {
    let (mut p, _) = process();
    let a = open(&mut p, b"/tmp/lock3", O_RDWR_CREAT);
    let b = open(&mut p, b"/tmp/lock3", O_RDWR_CREAT);
    assert_eq!(flock(&mut p, a, LOCK_SH), 0);
    assert_eq!(flock(&mut p, b, LOCK_SH | LOCK_NB), 0);
    // b が共有で持っているので、a は排他に変えられない
    assert_eq!(flock(&mut p, a, LOCK_EX | LOCK_NB), err(Errno::EAGAIN));
    assert_eq!(flock(&mut p, b, LOCK_UN), 0);
    // ほかにいなければ、共有から排他に変えられる
    assert_eq!(flock(&mut p, a, LOCK_EX | LOCK_NB), 0);
    assert_eq!(flock(&mut p, b, LOCK_SH | LOCK_NB), err(Errno::EAGAIN));
}

#[test]
fn the_lock_belongs_to_the_open_file_and_ends_with_its_last_descriptor() {
    let (mut p, _) = process();
    let a = open(&mut p, b"/tmp/lock4", O_RDWR_CREAT);
    let b = open(&mut p, b"/tmp/lock4", O_RDWR_CREAT);
    let a2 = call(&mut p, nr::DUP, [a, 0, 0, 0, 0, 0]);
    assert_eq!(flock(&mut p, a, LOCK_EX), 0);
    // dup した fd は同じ開いたファイルなので、同じロックを持っている
    assert_eq!(flock(&mut p, a2, LOCK_EX | LOCK_NB), 0);
    // 片方を閉じても、もう片方が開いているあいだはロックが残る
    assert_eq!(call(&mut p, nr::CLOSE, [a, 0, 0, 0, 0, 0]), 0);
    assert_eq!(flock(&mut p, b, LOCK_EX | LOCK_NB), err(Errno::EAGAIN));
    // 最後の fd を閉じると外れる
    assert_eq!(call(&mut p, nr::CLOSE, [a2, 0, 0, 0, 0, 0]), 0);
    assert_eq!(flock(&mut p, b, LOCK_EX | LOCK_NB), 0);
}

#[test]
fn flock_rejects_bad_operations_and_descriptors() {
    let (mut p, _) = process();
    let a = open(&mut p, b"/tmp/lock5", O_RDWR_CREAT);
    assert_eq!(flock(&mut p, a, 0), err(Errno::EINVAL));
    assert_eq!(flock(&mut p, a, LOCK_SH | LOCK_EX), err(Errno::EINVAL));
    assert_eq!(flock(&mut p, a, LOCK_NB), err(Errno::EINVAL));
    assert_eq!(flock(&mut p, 99, LOCK_EX), err(Errno::EBADF));
    // 持っていないロックを外すのは、何もせずに 0
    assert_eq!(flock(&mut p, a, LOCK_UN), 0);
}
