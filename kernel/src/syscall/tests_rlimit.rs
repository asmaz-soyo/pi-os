//! getrlimit / setrlimit / prlimit64 のテスト。

use super::tests::{SCRATCH, call, err, get, open, process, put};
use super::*;
use crate::Errno;

const RLIMIT_STACK: u64 = 3;
const RLIMIT_CORE: u64 = 4;
const RLIMIT_NOFILE: u64 = 7;
const RLIMIT_AS: u64 = 9;
const INFINITY: u64 = u64::MAX;

/// struct rlimit { rlim_cur, rlim_max } を `at` に置く
fn put_limit(p: &mut crate::process::Process, at: u64, cur: u64, max: u64) {
    let bytes: std::vec::Vec<u8> = [cur, max].iter().flat_map(|w| w.to_le_bytes()).collect();
    put(p, at, &bytes);
}

fn get_limit(p: &mut crate::process::Process, resource: u64) -> (u64, u64) {
    assert_eq!(call(p, nr::GETRLIMIT, [resource, SCRATCH, 0, 0, 0, 0]), 0);
    let b = get(p, SCRATCH, 16);
    (
        u64::from_le_bytes(b[..8].try_into().unwrap()),
        u64::from_le_bytes(b[8..].try_into().unwrap()),
    )
}

#[test]
fn the_defaults_are_like_linux_with_the_fd_table_size_for_nofile() {
    let (mut p, _) = process();
    assert_eq!(get_limit(&mut p, RLIMIT_NOFILE), (256, 256));
    assert_eq!(get_limit(&mut p, RLIMIT_STACK), (8 << 20, INFINITY));
    assert_eq!(get_limit(&mut p, RLIMIT_CORE), (0, INFINITY));
    assert_eq!(get_limit(&mut p, RLIMIT_AS), (INFINITY, INFINITY));
}

#[test]
fn a_lower_nofile_limit_stops_new_descriptors() {
    // uv は上限を調べて soft を hard まで上げる。下げると、そこから先の番号は使えない
    let (mut p, _) = process();
    put_limit(&mut p, SCRATCH + 0x100, 5, 256);
    assert_eq!(
        call(
            &mut p,
            nr::SETRLIMIT,
            [RLIMIT_NOFILE, SCRATCH + 0x100, 0, 0, 0, 0]
        ),
        0
    );
    // 0, 1, 2 は使用中。3 と 4 は開ける
    assert_eq!(open(&mut p, b"/etc/motd", 0), 3);
    assert_eq!(open(&mut p, b"/etc/motd", 0), 4);
    put(&mut p, SCRATCH + 0x200, b"/etc/motd\0");
    assert_eq!(
        call(
            &mut p,
            nr::OPENAT,
            [-100i64 as u64, SCRATCH + 0x200, 0, 0, 0, 0]
        ),
        err(Errno::EMFILE)
    );
    // dup3 の行き先も上限の内側だけ。上限から先を探す F_DUPFD は EINVAL
    assert_eq!(
        call(&mut p, nr::DUP3, [3, 5, 0, 0, 0, 0]),
        err(Errno::EBADF)
    );
    const F_DUPFD: u64 = 0;
    assert_eq!(
        call(&mut p, nr::FCNTL, [3, F_DUPFD, 5, 0, 0, 0]),
        err(Errno::EINVAL)
    );
    // 上げ直せば、また開ける
    put_limit(&mut p, SCRATCH + 0x100, 256, 256);
    call(
        &mut p,
        nr::SETRLIMIT,
        [RLIMIT_NOFILE, SCRATCH + 0x100, 0, 0, 0, 0],
    );
    assert_eq!(
        call(
            &mut p,
            nr::OPENAT,
            [-100i64 as u64, SCRATCH + 0x200, 0, 0, 0, 0]
        ),
        5
    );
}

#[test]
fn setrlimit_checks_the_new_values_like_linux() {
    let (mut p, _) = process();
    let at = SCRATCH + 0x100;
    let set =
        |p: &mut crate::process::Process, res: u64| call(p, nr::SETRLIMIT, [res, at, 0, 0, 0, 0]);
    // soft が hard を超えると EINVAL
    put_limit(&mut p, at, 300, 200);
    assert_eq!(set(&mut p, RLIMIT_STACK), err(Errno::EINVAL));
    // 知らない資源は EINVAL
    put_limit(&mut p, at, 1, 1);
    assert_eq!(set(&mut p, 16), err(Errno::EINVAL));
    // NOFILE は fd の表より大きくできない(Linux の nr_open と同じく EPERM)
    put_limit(&mut p, at, 1024, 1024);
    assert_eq!(set(&mut p, RLIMIT_NOFILE), err(Errno::EPERM));
    // hard を下げるのはだれでもできる。上げ直せるのは root だけ
    p.cred = crate::cred::Credentials::user(1000, 1000);
    put_limit(&mut p, at, 1 << 20, 2 << 20);
    assert_eq!(set(&mut p, RLIMIT_STACK), 0);
    assert_eq!(get_limit(&mut p, RLIMIT_STACK), (1 << 20, 2 << 20));
    put_limit(&mut p, at, 1 << 20, INFINITY);
    assert_eq!(set(&mut p, RLIMIT_STACK), err(Errno::EPERM));
}

#[test]
fn prlimit64_reads_the_old_value_and_sets_the_new_one_for_this_process() {
    let (mut p, _) = process();
    let (new, old) = (SCRATCH + 0x100, SCRATCH + 0x200);
    put_limit(&mut p, new, 100, 256);
    assert_eq!(
        call(&mut p, nr::PRLIMIT64, [0, RLIMIT_NOFILE, new, old, 0, 0]),
        0
    );
    let b = get(&mut p, old, 16);
    assert_eq!(u64::from_le_bytes(b[..8].try_into().unwrap()), 256);
    assert_eq!(get_limit(&mut p, RLIMIT_NOFILE), (100, 256));
    // 新しい値なしなら、読むだけ
    assert_eq!(
        call(&mut p, nr::PRLIMIT64, [0, RLIMIT_NOFILE, 0, old, 0, 0]),
        0
    );
    assert_eq!(
        u64::from_le_bytes(get(&mut p, old, 8).try_into().unwrap()),
        100
    );
    // 自分の番号でもよい。ほかのプロセスはまだ扱わない
    let me = p.tgid as u64;
    assert_eq!(
        call(&mut p, nr::PRLIMIT64, [me, RLIMIT_NOFILE, 0, old, 0, 0]),
        0
    );
    assert_eq!(
        call(
            &mut p,
            nr::PRLIMIT64,
            [999_999, RLIMIT_NOFILE, 0, old, 0, 0]
        ),
        err(Errno::ESRCH)
    );
}

#[test]
fn limits_are_inherited_by_fork_and_shared_with_threads() {
    let (mut p, _) = process();
    put_limit(&mut p, SCRATCH + 0x100, 1 << 20, INFINITY);
    call(
        &mut p,
        nr::SETRLIMIT,
        [RLIMIT_STACK, SCRATCH + 0x100, 0, 0, 0, 0],
    );
    let mut child = p.fork().unwrap();
    child
        .mem
        .map_zeroed(
            hal::addr::VirtAddr(SCRATCH),
            0x1000,
            hal::mmu::MapFlags::USER_RW,
        )
        .unwrap();
    assert_eq!(get_limit(&mut child, RLIMIT_STACK).0, 1 << 20);
    let mut thread = p.thread();
    put_limit(&mut thread, SCRATCH + 0x100, 2 << 20, INFINITY);
    call(
        &mut thread,
        nr::SETRLIMIT,
        [RLIMIT_STACK, SCRATCH + 0x100, 0, 0, 0, 0],
    );
    assert_eq!(get_limit(&mut p, RLIMIT_STACK).0, 2 << 20);
    assert_eq!(
        get_limit(&mut child, RLIMIT_STACK).0,
        1 << 20,
        "fork copies"
    );
}
