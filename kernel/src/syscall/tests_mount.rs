//! mount、umount2、/proc/filesystems のテスト。

use super::tests::{AT_FDCWD, SCRATCH, call, err, open, process, put};
use super::*;
use crate::Errno;

/// 文字列を NUL 付きで置き、そのアドレスを返す
fn cstr(p: &mut crate::process::Process, at: u64, s: &str) -> u64 {
    put(p, at, s.as_bytes());
    put(p, at + s.len() as u64, b"\0");
    at
}

fn mount(
    p: &mut crate::process::Process,
    source: &str,
    target: &str,
    fstype: &str,
    flags: u64,
) -> u64 {
    let s = cstr(p, SCRATCH, source);
    let t = cstr(p, SCRATCH + 0x100, target);
    let f = cstr(p, SCRATCH + 0x200, fstype);
    call(p, nr::MOUNT, [s, t, f, flags, 0, 0])
}

fn umount(p: &mut crate::process::Process, target: &str) -> u64 {
    let t = cstr(p, SCRATCH + 0x100, target);
    call(p, nr::UMOUNT2, [t, 0, 0, 0, 0, 0])
}

fn mkdir(p: &mut crate::process::Process, path: &str) {
    let d = cstr(p, SCRATCH + 0x300, path);
    assert_eq!(call(p, nr::MKDIRAT, [AT_FDCWD, d, 0o755, 0, 0, 0]), 0);
}

fn mounts_text(_p: &mut crate::process::Process) -> std::string::String {
    crate::fs::procfs::mounts_text()
}

#[test]
fn a_tmpfs_mounted_while_running_is_used_and_then_removed() {
    let (mut p, _) = process();
    mkdir(&mut p, "/tmp/mnt-a");
    assert_eq!(mount(&mut p, "scratch", "/tmp/mnt-a", "tmpfs", 0), 0);
    assert!(mounts_text(&mut p).contains("scratch /tmp/mnt-a tmpfs rw 0 0\n"));
    // マウントしたものに作れる
    let fd = open(&mut p, b"/tmp/mnt-a/file", 0o100 | 1); // O_CREAT | O_WRONLY
    assert!((fd as i64) >= 0);
    assert_eq!(call(&mut p, nr::CLOSE, [fd, 0, 0, 0, 0, 0]), 0);
    // 外すと、作ったものは見えなくなり、/proc/mounts からも消える
    assert_eq!(umount(&mut p, "/tmp/mnt-a"), 0);
    assert_eq!(open(&mut p, b"/tmp/mnt-a/file", 0), err(Errno::ENOENT));
    assert!(!mounts_text(&mut p).contains("/tmp/mnt-a"));
    assert_eq!(umount(&mut p, "/tmp/mnt-a"), err(Errno::EINVAL));
}

#[test]
fn mount_checks_the_caller_the_type_and_the_target() {
    const MS_REMOUNT: u64 = 32;
    let (mut p, _) = process();
    mkdir(&mut p, "/tmp/mnt-b");
    assert_eq!(
        mount(&mut p, "x", "/tmp/mnt-b", "nosuchfs", 0),
        err(Errno::ENODEV)
    );
    assert_eq!(
        mount(&mut p, "x", "/tmp/nope-b", "tmpfs", 0),
        err(Errno::ENOENT)
    );
    let fd = open(&mut p, b"/tmp/file-b", 0o100 | 1);
    call(&mut p, nr::CLOSE, [fd, 0, 0, 0, 0, 0]);
    assert_eq!(
        mount(&mut p, "x", "/tmp/file-b", "tmpfs", 0),
        err(Errno::ENOTDIR)
    );
    // 無いブロックデバイス
    assert_eq!(
        mount(&mut p, "/dev/nodisk9", "/tmp/mnt-b", "ext2", 0),
        err(Errno::ENOENT)
    );
    // 設定のつけ直し(mount -o remount)は受け付ける(何も変えない)
    assert_eq!(mount(&mut p, "", "/", "", MS_REMOUNT), 0);
    // ルートは外せない
    assert_eq!(umount(&mut p, "/"), err(Errno::EBUSY));
    // root でなければ EPERM
    p.cred.set_uid(1000).unwrap();
    assert_eq!(
        mount(&mut p, "x", "/tmp/mnt-b", "tmpfs", 0),
        err(Errno::EPERM)
    );
    assert_eq!(umount(&mut p, "/tmp"), err(Errno::EPERM));
}

#[test]
fn proc_filesystems_lists_the_registered_types() {
    // BusyBox の mount は -t がないと、これを読んで順に試す
    let text = crate::fs::types::filesystems_text();
    assert!(text.contains("nodev\ttmpfs\n"), "{text}");
    assert!(text.contains("nodev\tproc\n"), "{text}");
    assert!(text.contains("\text2\n"), "{text}");
    assert!(!text.contains("nodev\text2"), "{text}");
}

#[test]
fn reboot_is_root_only_and_checks_the_magic() {
    const MAGIC1: u64 = 0xfee1_dead;
    const MAGIC2: u64 = 672274793;
    const CAD_OFF: u64 = 0;
    let (mut p, _) = process();
    // Ctrl-Alt-Del の設定は受け付ける(止めはしない)。マジックが違えば EINVAL
    assert_eq!(
        call(&mut p, nr::REBOOT, [MAGIC1, MAGIC2, CAD_OFF, 0, 0, 0]),
        0
    );
    assert_eq!(
        call(&mut p, nr::REBOOT, [1, MAGIC2, CAD_OFF, 0, 0, 0]),
        err(Errno::EINVAL)
    );
    // root でなければ、マジックを見る前に EPERM
    p.cred.set_uid(1000).unwrap();
    assert_eq!(
        call(&mut p, nr::REBOOT, [1, 2, 3, 0, 0, 0]),
        err(Errno::EPERM)
    );
}
