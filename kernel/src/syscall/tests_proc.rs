//! fork(clone)、execve、wait4、getppid、シバンのテスト。

use super::tests::{SCRATCH, call, err, get, process, put};
use super::*;
use crate::Errno;
use crate::process::{ExitStatus, PROCESSES};
use hal::addr::VirtAddr;

const SIGCHLD: u64 = 17;

fn fork(p: &mut crate::process::Process) -> crate::process::Process {
    match dispatch(p, nr::CLONE, [SIGCHLD, 0, 0, 0, 0, 0]) {
        Action::Fork {
            child, sp: None, ..
        } => *child,
        other => panic!("expected fork, got {other:?}"),
    }
}

#[test]
fn fork_copies_memory_so_parent_and_child_are_independent() {
    let (mut parent, _) = process();
    parent.pid = 100;
    put(&mut parent, SCRATCH, b"before");
    let mut child = fork(&mut parent);
    assert_eq!(child.ppid, 100);
    assert_eq!(get(&mut child, SCRATCH, 6), b"before");
    put(&mut child, SCRATCH, b"child!");
    assert_eq!(
        get(&mut parent, SCRATCH, 6),
        b"before",
        "parent is unchanged"
    );
}

#[test]
fn fork_shares_open_files() {
    let (mut parent, _) = process();
    let fd = super::tests::open(&mut parent, b"/etc/motd", 0);
    let mut child = fork(&mut parent);
    // 開いたファイル(位置を含む)は共有される
    assert_eq!(call(&mut child, nr::READ, [fd, SCRATCH, 8, 0, 0, 0]), 8);
    assert_eq!(call(&mut parent, nr::READ, [fd, SCRATCH, 2, 0, 0, 0]), 2);
    assert_eq!(get(&mut parent, SCRATCH, 2), b"to");
}

#[test]
fn getpid_and_gettid_return_the_process_number() {
    // 以前は決め打ちで 1 を返していた(シェルの $$ がいつも 1 になった)
    let (mut p, _) = process();
    p.pid = 42;
    p.tgid = 42; // スレッドが 1 つのプロセスは、グループの番号 = スレッドの番号
    assert_eq!(call(&mut p, nr::GETPID, [0; 6]), 42);
    assert_eq!(call(&mut p, nr::GETTID, [0; 6]), 42);
    assert_eq!(
        call(&mut p, nr::SET_TID_ADDRESS, [SCRATCH, 0, 0, 0, 0, 0]),
        42
    );
}

#[test]
fn getppid_returns_the_parent() {
    let (mut p, _) = process();
    p.ppid = 7;
    assert_eq!(call(&mut p, nr::GETPPID, [0; 6]), 7);
}

fn exec(p: &mut crate::process::Process, path: &[u8], argv: &[&[u8]]) -> Action {
    // 文字列とポインタの配列を作業領域に置く
    let mut at = SCRATCH + 0x800;
    let mut ptrs = std::vec::Vec::new();
    for a in argv {
        put(p, at, a);
        put(p, at + a.len() as u64, b"\0");
        ptrs.push(at);
        at += a.len() as u64 + 1;
    }
    ptrs.push(0);
    let argv_ptr = SCRATCH + 0x700;
    let bytes: std::vec::Vec<u8> = ptrs.iter().flat_map(|w| w.to_le_bytes()).collect();
    put(p, argv_ptr, &bytes);
    put(p, SCRATCH + 0x600, path);
    put(p, SCRATCH + 0x600 + path.len() as u64, b"\0");
    put(p, SCRATCH + 0x6f8, &0u64.to_le_bytes());
    dispatch(
        p,
        nr::EXECVE,
        [SCRATCH + 0x600, argv_ptr, SCRATCH + 0x6f8, 0, 0, 0],
    )
}

fn stack_strings(p: &mut crate::process::Process, sp: u64) -> std::vec::Vec<std::vec::Vec<u8>> {
    let argc = u64::from_le_bytes(get(p, sp, 8).try_into().unwrap());
    (0..argc)
        .map(|i| {
            let ptr = u64::from_le_bytes(get(p, sp + 8 + i * 8, 8).try_into().unwrap());
            p.mem.read_cstr(VirtAddr(ptr), 256).unwrap()
        })
        .collect()
}

#[test]
fn execve_replaces_the_program_and_memory() {
    let (mut p, _) = process();
    let Action::Exec { entry, sp } = exec(&mut p, b"/bin/tiny", &[b"tiny", b"arg"]) else {
        panic!("exec failed")
    };
    assert_eq!(entry, 0x40_1000);
    assert_eq!(stack_strings(&mut p, sp), [&b"tiny"[..], b"arg"]);
    // 前のプログラムの作業領域は消えている(tiny は 0x40_0000 にコードを置く)
    assert_eq!(get(&mut p, 0x40_0000, 4), b"CODE");
}

#[test]
fn execve_errors_leave_the_process_untouched() {
    let (mut p, _) = process();
    put(&mut p, SCRATCH + 0x100, b"keep");
    assert_eq!(
        exec(&mut p, b"/nope", &[b"nope"]),
        Action::Return(err(Errno::ENOENT))
    );
    assert_eq!(
        exec(&mut p, b"/etc/motd", &[b"motd"]),
        Action::Return(err(Errno::EACCES))
    );
    assert_eq!(
        exec(&mut p, b"/bin/x", &[b"x"]),
        Action::Return(err(Errno::ENOEXEC))
    );
    assert_eq!(get(&mut p, SCRATCH + 0x100, 4), b"keep");
}

#[test]
fn shebang_scripts_run_their_interpreter() {
    let (mut p, _) = process();
    let Action::Exec { sp, .. } = exec(&mut p, b"/bin/script", &[b"script", b"one"]) else {
        panic!("exec failed")
    };
    // #!/bin/tiny -x → argv = [/bin/tiny, -x, /bin/script, one]
    assert_eq!(
        stack_strings(&mut p, sp),
        [&b"/bin/tiny"[..], b"-x", b"/bin/script", b"one"]
    );
}

#[test]
fn execve_records_the_program_file_for_proc_self_exe() {
    // /proc/self/exe は、実行したファイルの実体(リンクをたどり切ったパス)を指す。
    // シバンのスクリプトなら、実行されるのはインタプリタ
    // execve のあとはメモリが新しくなり、作業領域がなくなるので、ケースごとにプロセスを作る
    let exe_after = |path: &[u8], setup: fn(&mut crate::process::Process)| {
        let (mut p, _) = process();
        setup(&mut p);
        assert!(matches!(exec(&mut p, path, &[path]), Action::Exec { .. }));
        p
    };
    assert_eq!(exe_after(b"/bin/tiny", |_| {}).exe, "/bin/tiny");
    assert_eq!(exe_after(b"/bin/script", |_| {}).exe, "/bin/tiny");
    let mut p = exe_after(b"link", |p| {
        p.vfs.symlink("/bin/tiny", "/tmp/link").unwrap();
        p.set_cwd(std::string::String::from("/tmp"));
    });
    assert_eq!(p.exe, "/bin/tiny");
    // fork とスレッドは受け継ぐ
    assert_eq!(fork(&mut p).exe, "/bin/tiny");
    assert_eq!(p.thread().exe, "/bin/tiny");
}

#[test]
fn wait4_collects_a_zombie_child_with_linux_status_encoding() {
    let (mut p, _) = process();
    p.pid = 200;
    PROCESSES.add_zombie(201, 200, ExitStatus::Code(3));
    let status = SCRATCH;
    assert_eq!(call(&mut p, nr::WAIT4, [u64::MAX, status, 0, 0, 0, 0]), 201);
    assert_eq!(
        get(&mut p, status, 4),
        (3u32 << 8).to_le_bytes(),
        "exited with 3"
    );
    PROCESSES.add_zombie(202, 200, ExitStatus::Signal(9));
    assert_eq!(call(&mut p, nr::WAIT4, [202, status, 0, 0, 0, 0]), 202);
    assert_eq!(
        get(&mut p, status, 4),
        9u32.to_le_bytes(),
        "killed by signal 9"
    );
}

#[test]
fn wait4_without_children_is_echild_and_wnohang_does_not_block() {
    let (mut p, _) = process();
    p.pid = 300;
    assert_eq!(
        call(&mut p, nr::WAIT4, [u64::MAX, 0, 0, 0, 0, 0]),
        err(Errno::ECHILD)
    );
    let (mut child, _) = process();
    child.ppid = 300;
    PROCESSES.insert(301, child);
    assert_eq!(
        call(&mut p, nr::WAIT4, [u64::MAX, 0, 1, 0, 0, 0]),
        0,
        "WNOHANG"
    );
    PROCESSES.exit(301, ExitStatus::Code(0));
    assert_eq!(call(&mut p, nr::WAIT4, [301, 0, 0, 0, 0, 0]), 301);
}

#[test]
fn chdir_changes_the_working_directory_for_relative_paths() {
    let (mut p, _) = process();
    put(&mut p, SCRATCH + 0x200, b"/etc\0");
    assert_eq!(call(&mut p, nr::CHDIR, [SCRATCH + 0x200, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(&mut p, nr::GETCWD, [SCRATCH, 64, 0, 0, 0, 0]), 5);
    assert_eq!(get(&mut p, SCRATCH, 5), b"/etc\0");
    assert_eq!(
        super::tests::open(&mut p, b"motd", 0),
        3,
        "relative to /etc"
    );
    put(&mut p, SCRATCH + 0x200, b"..\0");
    assert_eq!(call(&mut p, nr::CHDIR, [SCRATCH + 0x200, 0, 0, 0, 0, 0]), 0);
    assert_eq!(p.cwd(), "/");
}

#[test]
fn chdir_errors() {
    let (mut p, _) = process();
    put(&mut p, SCRATCH + 0x200, b"/nope\0");
    assert_eq!(
        call(&mut p, nr::CHDIR, [SCRATCH + 0x200, 0, 0, 0, 0, 0]),
        err(Errno::ENOENT)
    );
    put(&mut p, SCRATCH + 0x200, b"/etc/motd\0");
    assert_eq!(
        call(&mut p, nr::CHDIR, [SCRATCH + 0x200, 0, 0, 0, 0, 0]),
        err(Errno::ENOTDIR)
    );
}

#[test]
fn execve_runs_programs_that_are_not_in_memory() {
    // tmpfs(や ext2)のファイルは中身を直接見せないので、読んでから読み込む
    let (mut p, _) = process();
    let tiny = p
        .vfs
        .lookup("/bin/tiny")
        .unwrap()
        .contents()
        .unwrap()
        .to_vec();
    p.vfs
        .create("/tmp/tiny", 0o755)
        .unwrap()
        .write(0, &tiny)
        .unwrap();
    let Action::Exec { entry, .. } = exec(&mut p, b"/tmp/tiny", &[b"tiny"]) else {
        panic!("exec from tmpfs failed")
    };
    assert_eq!(entry, 0x40_1000);
    assert_eq!(p.name, "tiny");
}

#[test]
fn prctl_set_name_renames_the_process() {
    const PR_SET_NAME: u64 = 15;
    let (mut p, _) = process();
    put(&mut p, SCRATCH, b"worker\0");
    assert_eq!(
        call(&mut p, nr::PRCTL, [PR_SET_NAME, SCRATCH, 0, 0, 0, 0]),
        0
    );
    assert_eq!(p.name, "worker");
    // ほかの操作はまだない
    assert_eq!(
        call(&mut p, nr::PRCTL, [9999, 0, 0, 0, 0, 0]),
        err(Errno::EINVAL)
    );
}

#[test]
fn clone_with_a_new_stack_starts_the_child_on_it() {
    // musl の posix_spawn(Rust の std::process::Command も使う)は
    // clone(CLONE_VM | CLONE_VFORK | SIGCHLD, 新しいスタック) で子を作り、子はそのスタックで動き出す
    const CLONE_VM: u64 = 0x100;
    const CLONE_VFORK: u64 = 0x4000;
    let (mut p, _) = process();
    match dispatch(
        &mut p,
        nr::CLONE,
        [CLONE_VM | CLONE_VFORK | SIGCHLD, 0x7000_0000, 0, 0, 0, 0],
    ) {
        Action::Fork { sp, .. } => assert_eq!(sp, Some(0x7000_0000)),
        other => panic!("expected fork, got {other:?}"),
    }
}

/// clone(CLONE_VM | CLONE_VFORK | SIGCHLD) の子と、親が待つための印
fn vfork(
    p: &mut crate::process::Process,
) -> (
    crate::process::Process,
    Option<alloc::sync::Arc<crate::process::Vfork>>,
) {
    const CLONE_VM: u64 = 0x100;
    const CLONE_VFORK: u64 = 0x4000;
    match dispatch(
        p,
        nr::CLONE,
        [CLONE_VM | CLONE_VFORK | SIGCHLD, 0x7000_0000, 0, 0, 0, 0],
    ) {
        Action::Fork { child, vfork, .. } => (*child, vfork),
        other => panic!("expected fork, got {other:?}"),
    }
}

#[test]
fn a_vfork_child_shares_the_memory_instead_of_copying_it() {
    // uv(36MB)のような大きなプログラムが posix_spawn で子を作るとき、メモリを写すと足りなくなる。
    // vfork の子は親のメモリをそのまま使う(子の書いたものは親にも見える。Linux と同じ)
    let (mut p, _) = process();
    put(&mut p, SCRATCH, b"parent");
    let (mut child, done) = vfork(&mut p);
    assert_eq!(get(&mut child, SCRATCH, 6), b"parent");
    put(&mut child, SCRATCH, b"child!");
    assert_eq!(get(&mut p, SCRATCH, 6), b"child!");
    // ファイルの表は fork と同じく写す(子が閉じても親は開いたまま)
    assert_eq!(call(&mut child, nr::CLOSE, [1, 0, 0, 0, 0, 0]), 0);
    assert!(p.fds.get(1).is_ok());
    assert!(!done.expect("CLONE_VFORK makes the parent wait").is_done());
}

#[test]
fn the_vfork_parent_may_go_on_when_the_child_execs_or_exits() {
    let (mut p, _) = process();
    // 子が execve すると、子は新しいメモリに移るので、親は続きを動かしてよい
    let (mut child, done) = vfork(&mut p);
    let done = done.unwrap();
    assert!(matches!(
        exec(&mut child, b"/bin/tiny", &[b"tiny"]),
        Action::Exec { .. }
    ));
    assert!(done.is_done());
    put(&mut p, SCRATCH, b"still mine");
    assert_eq!(get(&mut p, SCRATCH, 10), b"still mine");
    // 子が(exec せずに)終わっても
    let (child, done) = vfork(&mut p);
    let done = done.unwrap();
    assert!(!done.is_done());
    drop(child);
    assert!(done.is_done());
}

#[test]
fn clone_vm_without_vfork_shares_memory_and_does_not_wait() {
    const CLONE_VM: u64 = 0x100;
    let (mut p, _) = process();
    match dispatch(
        &mut p,
        nr::CLONE,
        [CLONE_VM | SIGCHLD, 0x7000_0000, 0, 0, 0, 0],
    ) {
        Action::Fork {
            mut child, vfork, ..
        } => {
            assert!(vfork.is_none());
            put(&mut child, SCRATCH, b"shared");
            assert_eq!(get(&mut p, SCRATCH, 6), b"shared");
        }
        other => panic!("expected fork, got {other:?}"),
    }
}

/// musl の pthread_create が clone に渡すフラグ
const THREAD_FLAGS: u64 = 0x100 // CLONE_VM
    | 0x200 // CLONE_FS
    | 0x400 // CLONE_FILES
    | 0x800 // CLONE_SIGHAND
    | 0x10000 // CLONE_THREAD
    | 0x40000 // CLONE_SYSVSEM
    | 0x80000 // CLONE_SETTLS
    | 0x100000 // CLONE_PARENT_SETTID
    | 0x200000 // CLONE_CHILD_CLEARTID
    | 0x400000; // CLONE_DETACHED

#[test]
fn clone_with_thread_flags_makes_a_thread_that_shares_memory_and_files() {
    let (mut p, _) = process();
    p.pid = 50;
    p.tgid = 50;
    // clone(flags, newsp, parent_tid, tls, child_tid)
    let action = dispatch(
        &mut p,
        nr::CLONE,
        [
            THREAD_FLAGS,
            0x7000_0000,
            SCRATCH + 0x10,
            0x7100_0000,
            SCRATCH + 0x20,
            0,
        ],
    );
    let Action::Fork {
        child,
        sp,
        tls,
        set_tid,
        vfork,
    } = action
    else {
        panic!("expected a new task, got {action:?}");
    };
    assert_eq!(sp, Some(0x7000_0000));
    assert_eq!(tls, Some(0x7100_0000), "CLONE_SETTLS");
    assert!(vfork.is_none(), "a thread does not make the parent wait");
    // 番号はまだ決まっていない。決まったら parent_tid に書く(同じメモリ)
    assert_eq!(set_tid, Some(SCRATCH + 0x10));
    assert_eq!(child.tgid, 50, "同じスレッドのグループ");
    assert_eq!(child.mem.id(), p.mem.id(), "CLONE_VM");
    assert_eq!(
        child.clear_child_tid,
        SCRATCH + 0x20,
        "CLONE_CHILD_CLEARTID"
    );
    // fd 表も共有(CLONE_FILES):親が開いたものが子に見える
    let fd = call(&mut p, nr::DUP, [1, 0, 0, 0, 0, 0]);
    assert!(child.fds.get(fd).is_ok());
}

#[test]
fn a_thread_without_shared_memory_is_rejected() {
    // CLONE_THREAD には CLONE_SIGHAND が、CLONE_SIGHAND には CLONE_VM が要る(Linux と同じ)
    let (mut p, _) = process();
    assert_eq!(
        call(&mut p, nr::CLONE, [0x10000 | 0x800, 0, 0, 0, 0, 0]),
        err(Errno::EINVAL)
    );
    assert_eq!(
        call(&mut p, nr::CLONE, [0x10000, 0, 0, 0, 0, 0]),
        err(Errno::EINVAL)
    );
}

#[test]
fn getpid_is_the_thread_group_and_gettid_the_thread() {
    let (mut p, _) = process();
    p.pid = 43;
    p.tgid = 42;
    assert_eq!(call(&mut p, nr::GETPID, [0; 6]), 42);
    assert_eq!(call(&mut p, nr::GETTID, [0; 6]), 43);
    // set_tid_address:終わるときに 0 を書いて futex で起こす場所。返すのはスレッドの番号
    assert_eq!(
        call(&mut p, nr::SET_TID_ADDRESS, [SCRATCH + 8, 0, 0, 0, 0, 0]),
        43
    );
    assert_eq!(p.clear_child_tid, SCRATCH + 8);
}

#[test]
fn exit_ends_the_thread_and_exit_group_the_whole_group() {
    let (mut p, _) = process();
    assert_eq!(
        dispatch(&mut p, nr::EXIT, [3, 0, 0, 0, 0, 0]),
        Action::Exit(3)
    );
    assert_eq!(
        dispatch(&mut p, nr::EXIT_GROUP, [4, 0, 0, 0, 0, 0]),
        Action::ExitGroup(4)
    );
}

#[test]
fn process_groups_follow_linux_rules() {
    // 親 400(init が動かしたもの:自分のグループとセッションの長)と、その子 401・402
    let (mut parent, _) = process();
    parent.pid = 400;
    parent.tgid = 400;
    PROCESSES.insert(400, process().0);
    let child = |pid| {
        let (mut c, _) = process();
        c.ppid = 400;
        c.tgid = pid;
        PROCESSES.insert(pid, c);
    };
    child(401);
    child(402);
    assert_eq!(call(&mut parent, nr::GETPGID, [0, 0, 0, 0, 0, 0]), 400);
    assert_eq!(call(&mut parent, nr::GETSID, [0, 0, 0, 0, 0, 0]), 400);
    // 子は親のグループとセッションを受け継ぐ
    assert_eq!(call(&mut parent, nr::GETPGID, [401, 0, 0, 0, 0, 0]), 400);
    assert_eq!(call(&mut parent, nr::GETSID, [402, 0, 0, 0, 0, 0]), 400);
    // 子を自分のグループの長に、もう 1 人の子をそのグループに
    assert_eq!(call(&mut parent, nr::SETPGID, [401, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(&mut parent, nr::GETPGID, [401, 0, 0, 0, 0, 0]), 401);
    assert_eq!(call(&mut parent, nr::SETPGID, [402, 401, 0, 0, 0, 0]), 0);
    assert_eq!(call(&mut parent, nr::GETPGID, [402, 0, 0, 0, 0, 0]), 401);
    // ないグループには入れない、セッションの長は変えられない、負の番号は EINVAL
    assert_eq!(
        call(&mut parent, nr::SETPGID, [402, 499, 0, 0, 0, 0]),
        err(Errno::EPERM)
    );
    assert_eq!(
        call(&mut parent, nr::SETPGID, [0, 401, 0, 0, 0, 0]),
        err(Errno::EPERM)
    );
    assert_eq!(
        call(&mut parent, nr::SETPGID, [0, -1i64 as u64, 0, 0, 0, 0]),
        err(Errno::EINVAL)
    );
    // 自分の子でなければ ESRCH、exec したあとの子は EACCES
    assert_eq!(
        call(&mut parent, nr::SETPGID, [1, 0, 0, 0, 0, 0]),
        err(Errno::ESRCH)
    );
    PROCESSES.mark_execed(402);
    assert_eq!(
        call(&mut parent, nr::SETPGID, [402, 0, 0, 0, 0, 0]),
        err(Errno::EACCES)
    );
    // グループの長(400 は自分のグループの長)は setsid できない
    assert_eq!(
        call(&mut parent, nr::SETSID, [0, 0, 0, 0, 0, 0]),
        err(Errno::EPERM)
    );
    assert_eq!(
        call(&mut parent, nr::GETPGID, [499, 0, 0, 0, 0, 0]),
        err(Errno::ESRCH)
    );
    // グループあての kill:401 と 402 に届く
    assert_eq!(
        call(&mut parent, nr::KILL, [-401i64 as u64, 15, 0, 0, 0, 0]),
        0
    );
    assert_ne!(PROCESSES.pending(401), 0);
    assert_ne!(PROCESSES.pending(402), 0);
    assert_eq!(
        call(&mut parent, nr::KILL, [-499i64 as u64, 0, 0, 0, 0, 0]),
        err(Errno::ESRCH)
    );
    for pid in [400, 401, 402] {
        PROCESSES.exit(pid, ExitStatus::Code(0));
    }
}

#[test]
fn a_child_forked_by_a_thread_belongs_to_the_process() {
    // Linux と同じ:スレッドが fork した子の親はプロセス(tgid)。ほかのスレッドも wait4 で待てる
    let (mut leader, _) = process();
    leader.pid = 500;
    leader.tgid = 500;
    let mut worker = leader.thread();
    worker.pid = 501;
    let child = fork(&mut worker);
    assert_eq!(child.ppid, 500);
    PROCESSES.insert(502, child);
    PROCESSES.exit(502, ExitStatus::Code(4));
    let status = SCRATCH + 0x100;
    assert_eq!(call(&mut leader, nr::WAIT4, [502, status, 0, 0, 0, 0]), 502);
    assert_eq!(get(&mut leader, status, 4), (4u32 << 8).to_le_bytes());
}

/// clone で作った子(スレッドか fork)を取り出す
fn clone_with(p: &mut crate::process::Process, flags: u64) -> crate::process::Process {
    match dispatch(p, nr::CLONE, [flags, 0x7000_0000, 0, 0, 0, 0]) {
        Action::Fork { child, .. } => *child,
        other => panic!("expected a child, got {other:?}"),
    }
}

fn cwd_of(p: &mut crate::process::Process) -> std::vec::Vec<u8> {
    let n = call(p, nr::GETCWD, [SCRATCH + 0x600, 64, 0, 0, 0, 0]) as usize;
    get(p, SCRATCH + 0x600, n - 1)
}

#[test]
fn clone_fs_threads_share_the_working_directory_and_umask() {
    // pthread_create は CLONE_FS を付ける:どのスレッドが chdir しても、プロセス全体の cwd が変わる
    const THREAD: u64 = 0x100 | 0x400 | 0x800 | 0x10000; // VM | FILES | SIGHAND | THREAD
    const CLONE_FS: u64 = 0x200;
    let (mut a, _) = process();
    let mut b = clone_with(&mut a, THREAD | CLONE_FS);
    put(&mut b, SCRATCH + 0x200, b"/etc\0");
    assert_eq!(call(&mut b, nr::CHDIR, [SCRATCH + 0x200, 0, 0, 0, 0, 0]), 0);
    assert_eq!(cwd_of(&mut a), b"/etc");
    call(&mut a, nr::UMASK, [0o077, 0, 0, 0, 0, 0]);
    assert_eq!(call(&mut b, nr::UMASK, [0o022, 0, 0, 0, 0, 0]), 0o077);
    // CLONE_FS なしのスレッドは、作ったときの写しを持つ
    let mut c = clone_with(&mut a, THREAD);
    put(&mut c, SCRATCH + 0x200, b"/\0");
    call(&mut c, nr::CHDIR, [SCRATCH + 0x200, 0, 0, 0, 0, 0]);
    assert_eq!(cwd_of(&mut a), b"/etc");
    // fork した子も別
    let mut d = fork(&mut a);
    call(&mut d, nr::CHDIR, [SCRATCH + 0x200, 0, 0, 0, 0, 0]);
    assert_eq!(cwd_of(&mut a), b"/etc");
    assert_eq!(cwd_of(&mut b), b"/etc");
}

#[test]
fn wait4_reports_the_childs_cpu_time_and_adds_it_to_rusage_children() {
    // 子(と、子が回収した孫)の CPU 時間は、親が回収したときに親の「子の合計」に入る
    let (mut p, _) = process();
    p.pid = 400;
    p.tgid = 400;
    PROCESSES.add_thread_time(402, (5_000_000_000, 0)); // 孫(子 401 が回収する)
    PROCESSES.add_zombie(402, 401, ExitStatus::Code(0));
    assert!(matches!(
        PROCESSES.wait_child(401, Some(402), Default::default()),
        Ok(Some(_))
    ));
    PROCESSES.add_thread_time(401, (1_500_000_000, 250_000_000)); // 子自身(終わったスレッド)
    PROCESSES.add_zombie(401, 400, ExitStatus::Code(0));
    let ru = SCRATCH + 0x100;
    assert_eq!(call(&mut p, nr::WAIT4, [401, 0, 0, ru, 0, 0]), 401);
    // ru_utime = 子 1.5 秒 + 孫 5 秒、ru_stime = 0.25 秒
    assert_eq!(
        get(&mut p, ru, 32),
        crate::syscall::rusage_bytes(6_500_000_000, 250_000_000)[..32]
    );
    const RUSAGE_CHILDREN: u64 = -1i64 as u64;
    assert_eq!(
        call(&mut p, nr::GETRUSAGE, [RUSAGE_CHILDREN, ru, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        get(&mut p, ru, 32),
        crate::syscall::rusage_bytes(6_500_000_000, 250_000_000)[..32]
    );
}
