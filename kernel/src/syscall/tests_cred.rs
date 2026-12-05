//! ユーザーとグループを変えるシステムコールのテスト(ADR-0005)。

use super::tests::{SCRATCH, call, err, get, process, put};
use super::*;
use crate::Errno;

const KEEP: u64 = u32::MAX as u64; // -1:変えない

fn resuid(p: &mut Process) -> [u32; 3] {
    assert_eq!(
        call(
            p,
            nr::GETRESUID,
            [SCRATCH, SCRATCH + 4, SCRATCH + 8, 0, 0, 0]
        ),
        0
    );
    let b = get(p, SCRATCH, 12);
    core::array::from_fn(|i| u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap()))
}

fn resgid(p: &mut Process) -> [u32; 3] {
    assert_eq!(
        call(
            p,
            nr::GETRESGID,
            [SCRATCH, SCRATCH + 4, SCRATCH + 8, 0, 0, 0]
        ),
        0
    );
    let b = get(p, SCRATCH, 12);
    core::array::from_fn(|i| u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap()))
}

#[test]
fn root_drops_to_a_user_like_a_login_program() {
    // login や su の順番:グループを先に変え、最後にユーザーを変える(先に変えると戻れない)
    let (mut p, _) = process();
    put(
        &mut p,
        SCRATCH + 0x100,
        &[10u32.to_le_bytes(), 20u32.to_le_bytes()].concat(),
    );
    assert_eq!(
        call(&mut p, nr::SETGROUPS, [2, SCRATCH + 0x100, 0, 0, 0, 0]),
        0
    );
    assert_eq!(call(&mut p, nr::SETGID, [100, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(&mut p, nr::SETUID, [1000, 0, 0, 0, 0, 0]), 0);
    assert_eq!(resuid(&mut p), [1000, 1000, 1000]);
    assert_eq!(resgid(&mut p), [100, 100, 100]);
    assert_eq!(call(&mut p, nr::GETGROUPS, [0, 0, 0, 0, 0, 0]), 2);
    // もう root には戻れない
    assert_eq!(
        call(&mut p, nr::SETUID, [0, 0, 0, 0, 0, 0]),
        err(Errno::EPERM)
    );
    assert_eq!(
        call(&mut p, nr::SETGROUPS, [0, 0, 0, 0, 0, 0]),
        err(Errno::EPERM)
    );
}

#[test]
fn setresuid_and_setreuid_keep_ids_given_as_minus_one() {
    let (mut p, _) = process();
    assert_eq!(call(&mut p, nr::SETRESUID, [1, 2, 3, 0, 0, 0]), 0);
    assert_eq!(resuid(&mut p), [1, 2, 3]);
    // 一般ユーザーは持っている ID の間で入れ替えるだけ
    assert_eq!(call(&mut p, nr::SETRESUID, [KEEP, 3, 1, 0, 0, 0]), 0);
    assert_eq!(resuid(&mut p), [1, 3, 1]);
    assert_eq!(
        call(&mut p, nr::SETREUID, [KEEP, 7, 0, 0, 0, 0]),
        err(Errno::EPERM)
    );
    assert_eq!(call(&mut p, nr::SETREUID, [3, KEEP, 0, 0, 0, 0]), 0);
    assert_eq!(resuid(&mut p), [3, 3, 3]);
    assert_eq!(call(&mut p, nr::GETUID, [0; 6]), 3);
}

#[test]
fn group_ids_change_with_setregid_and_setresgid() {
    let (mut p, _) = process();
    assert_eq!(call(&mut p, nr::SETREGID, [5, 6, 0, 0, 0, 0]), 0);
    assert_eq!(resgid(&mut p), [5, 6, 6]);
    assert_eq!(call(&mut p, nr::SETRESGID, [KEEP, KEEP, 9, 0, 0, 0]), 0);
    assert_eq!(resgid(&mut p), [5, 6, 9]);
    assert_eq!(call(&mut p, nr::GETEGID, [0; 6]), 6);
}

#[test]
fn setfsuid_reports_the_effective_id() {
    // ファイルシステム用の ID は実効 ID と同じものとして扱う(別には持たない)。古い値を返す
    let (mut p, _) = process();
    assert_eq!(call(&mut p, nr::SETUID, [1000, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(&mut p, nr::SETFSUID, [KEEP, 0, 0, 0, 0, 0]), 1000);
    assert_eq!(call(&mut p, nr::SETFSGID, [KEEP, 0, 0, 0, 0, 0]), 0);
}
