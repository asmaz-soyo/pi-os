//! inotify のシステムコールのテスト。出来事は全部の inotify に配られるので、
//! ほかのテストと重ならないディレクトリの名前を使う

use super::tests::{AT_FDCWD, SCRATCH, call, err, get, open, process, put};
use super::*;
use crate::Errno;
use crate::fs::inotify::*;
use crate::process::Process;
use alloc::string::String;
use alloc::vec::Vec;

const IN_NONBLOCK: u64 = 0o4000;
const O_WRONLY: u64 = 1;
const O_CREAT: u64 = 0o100;
const AT_REMOVEDIR: u64 = 0x200;
const PATH: u64 = SCRATCH + 0x2000;
const PATH2: u64 = SCRATCH + 0x2800;
const BUF: u64 = SCRATCH + 0x100;

fn path(p: &mut Process, at: u64, s: &str) -> u64 {
    put(p, at, s.as_bytes());
    put(p, at + s.len() as u64, b"\0");
    at
}

fn add_watch(p: &mut Process, fd: u64, s: &str, mask: u32) -> u64 {
    let at = path(p, PATH, s);
    call(p, nr::INOTIFY_ADD_WATCH, [fd, at, mask as u64, 0, 0, 0])
}

/// 読める出来事の (wd, mask, 名前)。cookie は MOVED のときだけ見る
fn read_events(p: &mut Process, fd: u64) -> Vec<(i32, u32, String)> {
    let n = call(p, nr::READ, [fd, BUF, 1024, 0, 0, 0]);
    if n as i64 == err(Errno::EAGAIN) as i64 {
        return Vec::new();
    }
    let raw = get(p, BUF, n as usize);
    let mut out = Vec::new();
    let mut at = 0;
    while at < raw.len() {
        let w = |k: usize| u32::from_le_bytes(raw[at + k..at + k + 4].try_into().unwrap());
        let len = w(12) as usize;
        let name = core::str::from_utf8(&raw[at + 16..at + 16 + len])
            .unwrap()
            .trim_end_matches('\0');
        out.push((w(0) as i32, w(4), alloc::string::String::from(name)));
        at += 16 + len;
    }
    out
}

fn e(wd: u64, mask: u32, name: &str) -> (i32, u32, String) {
    (wd as i32, mask, alloc::string::String::from(name))
}

#[test]
fn a_directory_watch_sees_create_write_rename_attrib_and_delete() {
    let (mut p, _) = process();
    let fd = call(&mut p, nr::INOTIFY_INIT1, [IN_NONBLOCK, 0, 0, 0, 0, 0]);
    assert!((fd as i64) >= 0);
    let d = path(&mut p, PATH2, "/tmp/ino1");
    assert_eq!(call(&mut p, nr::MKDIRAT, [AT_FDCWD, d, 0o755, 0, 0, 0]), 0);
    let wd = add_watch(&mut p, fd, "/tmp/ino1", IN_ALL_EVENTS);
    assert_eq!(wd, 1);
    // 作って、書いて、閉じる
    let f = open(&mut p, b"/tmp/ino1/a", O_WRONLY | O_CREAT);
    put(&mut p, SCRATCH, b"hi");
    assert_eq!(call(&mut p, nr::WRITE, [f, SCRATCH, 2, 0, 0, 0]), 2);
    assert_eq!(call(&mut p, nr::CLOSE, [f, 0, 0, 0, 0, 0]), 0);
    assert_eq!(
        read_events(&mut p, fd),
        [
            e(wd, IN_CREATE, "a"),
            e(wd, IN_OPEN, "a"),
            e(wd, IN_MODIFY, "a"),
            e(wd, IN_CLOSE_WRITE, "a"),
        ]
    );
    // 名前を変える:MOVED_FROM と MOVED_TO は同じ cookie
    let a = path(&mut p, PATH, "/tmp/ino1/a");
    let b = path(&mut p, PATH2, "/tmp/ino1/b");
    assert_eq!(
        call(&mut p, nr::RENAMEAT, [AT_FDCWD, a, AT_FDCWD, b, 0, 0]),
        0
    );
    let n = call(&mut p, nr::READ, [fd, BUF, 1024, 0, 0, 0]) as usize;
    assert_eq!(n, 64);
    let raw = get(&mut p, BUF, 64);
    assert_eq!(&raw[4..8], &IN_MOVED_FROM.to_le_bytes());
    assert_eq!(&raw[36..40], &IN_MOVED_TO.to_le_bytes());
    assert_ne!(&raw[8..12], &[0; 4], "cookie");
    assert_eq!(&raw[8..12], &raw[40..44], "the same cookie");
    assert_eq!(&raw[48..50], b"b\0");
    // 属性を変えて、消す
    assert_eq!(call(&mut p, nr::FCHMODAT, [AT_FDCWD, b, 0o600, 0, 0, 0]), 0);
    assert_eq!(call(&mut p, nr::UNLINKAT, [AT_FDCWD, b, 0, 0, 0, 0]), 0);
    let sub = path(&mut p, PATH2, "/tmp/ino1/d");
    assert_eq!(
        call(&mut p, nr::MKDIRAT, [AT_FDCWD, sub, 0o755, 0, 0, 0]),
        0
    );
    assert_eq!(
        call(&mut p, nr::UNLINKAT, [AT_FDCWD, sub, AT_REMOVEDIR, 0, 0, 0]),
        0
    );
    assert_eq!(
        read_events(&mut p, fd),
        [
            e(wd, IN_ATTRIB, "b"),
            e(wd, IN_DELETE, "b"),
            e(wd, IN_CREATE | IN_ISDIR, "d"),
            e(wd, IN_DELETE | IN_ISDIR, "d"),
        ]
    );
    assert_eq!(call(&mut p, nr::INOTIFY_RM_WATCH, [fd, wd, 0, 0, 0, 0]), 0);
    assert_eq!(read_events(&mut p, fd), [e(wd, IN_IGNORED, "")]);
    assert_eq!(
        call(&mut p, nr::INOTIFY_RM_WATCH, [fd, wd, 0, 0, 0, 0]),
        err(Errno::EINVAL)
    );
}

#[test]
fn a_file_watch_sees_open_access_close_and_its_own_deletion() {
    let (mut p, _) = process();
    let fd = call(&mut p, nr::INOTIFY_INIT1, [IN_NONBLOCK, 0, 0, 0, 0, 0]);
    let f = open(&mut p, b"/tmp/ino2", O_WRONLY | O_CREAT);
    put(&mut p, SCRATCH, b"x");
    call(&mut p, nr::WRITE, [f, SCRATCH, 1, 0, 0, 0]);
    call(&mut p, nr::CLOSE, [f, 0, 0, 0, 0, 0]);
    let wd = add_watch(&mut p, fd, "/tmp/ino2", IN_ALL_EVENTS);
    let f = open(&mut p, b"/tmp/ino2", 0);
    assert_eq!(call(&mut p, nr::READ, [f, SCRATCH, 8, 0, 0, 0]), 1);
    call(&mut p, nr::CLOSE, [f, 0, 0, 0, 0, 0]);
    let at = path(&mut p, PATH, "/tmp/ino2");
    assert_eq!(call(&mut p, nr::UNLINKAT, [AT_FDCWD, at, 0, 0, 0, 0]), 0);
    assert_eq!(
        read_events(&mut p, fd),
        [
            e(wd, IN_OPEN, ""),
            e(wd, IN_ACCESS, ""),
            e(wd, IN_CLOSE_NOWRITE, ""),
            e(wd, IN_ATTRIB, ""),
            e(wd, IN_DELETE_SELF, ""),
            e(wd, IN_IGNORED, ""),
        ]
    );
}

#[test]
fn inotify_add_watch_checks_its_arguments() {
    let (mut p, _) = process();
    let fd = call(&mut p, nr::INOTIFY_INIT1, [0, 0, 0, 0, 0, 0]);
    assert_eq!(
        call(&mut p, nr::INOTIFY_INIT1, [1, 0, 0, 0, 0, 0]),
        err(Errno::EINVAL)
    );
    assert_eq!(
        add_watch(&mut p, fd, "/tmp/nothing-here", IN_CREATE),
        err(Errno::ENOENT)
    );
    assert_eq!(
        add_watch(&mut p, fd, "/etc/motd", IN_CREATE | IN_ONLYDIR),
        err(Errno::ENOTDIR)
    );
    assert_eq!(add_watch(&mut p, fd, "/etc/motd", 0), err(Errno::EINVAL));
    assert_eq!(
        add_watch(&mut p, 1, "/etc", IN_CREATE),
        err(Errno::EINVAL),
        "not inotify"
    );
    // 読めないファイルは見張れない
    p.cred = crate::cred::Credentials::user(1000, 1000);
    assert_eq!(
        add_watch(&mut p, fd, "/etc/secret", IN_MODIFY),
        err(Errno::EACCES)
    );
    assert_eq!(add_watch(&mut p, fd, "/etc/motd", IN_MODIFY), 1);
    // FIONREAD:読めるバイト数
    const FIONREAD: u64 = 0x541b;
    assert_eq!(call(&mut p, nr::IOCTL, [fd, FIONREAD, SCRATCH, 0, 0, 0]), 0);
    assert_eq!(get(&mut p, SCRATCH, 4), [0; 4]);
}
