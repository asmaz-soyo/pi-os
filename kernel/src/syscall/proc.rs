//! プロセス関係のシステムコール(exit、clone、execve、wait4)。

use super::Action;
use crate::Errno;
use crate::cred::Access;
use crate::mm::user::UserMemory;
use crate::process::{MMAP_BASE, PROCESSES, Process};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use hal::addr::VirtAddr;

/// exit / exit_group の引数を終了ステータスにする(下位 8 ビットだけが親に見える)。
pub fn exit_status(arg: u64) -> i32 {
    (arg & 0xff) as i32
}

const CSIGNAL: u64 = 0xff;
const CLONE_VM: u64 = 0x100;
const CLONE_FS: u64 = 0x200;
const CLONE_FILES: u64 = 0x400;
const CLONE_SIGHAND: u64 = 0x800;
const CLONE_VFORK: u64 = 0x4000;
const CLONE_THREAD: u64 = 0x10000;
const CLONE_SYSVSEM: u64 = 0x40000;
const CLONE_SETTLS: u64 = 0x80000;
const CLONE_PARENT_SETTID: u64 = 0x100000;
const CLONE_CHILD_CLEARTID: u64 = 0x200000;
const CLONE_DETACHED: u64 = 0x400000;
const CLONE_CHILD_SETTID: u64 = 0x1000000;
/// スレッドを作るときに受け付けるフラグ(CLONE_SYSVSEM は受け付けるだけ)
const THREAD_ALLOWED: u64 = CLONE_VM
    | CLONE_FS
    | CLONE_FILES
    | CLONE_SIGHAND
    | CLONE_THREAD
    | CLONE_SYSVSEM
    | CLONE_SETTLS
    | CLONE_PARENT_SETTID
    | CLONE_CHILD_CLEARTID
    | CLONE_DETACHED
    | CLONE_CHILD_SETTID;

/// clone(flags, newsp, …)。fork、vfork、スレッド。
/// `newsp` が 0 でなければ、子はそのスタックで動き出す。
/// clone(flags, newsp, parent_tid, tls, child_tid)(aarch64 の引数の順)
///
/// - CLONE_THREAD があればスレッド(メモリと fd の表を共有する。musl の pthread_create)
/// - CLONE_VM があれば vfork の子(メモリを共有し、fd の表などは写す。musl の posix_spawn)
/// - どちらもなければ fork(メモリを写す)
/// - CLONE_VFORK があれば、子が execve するか終わるまで親を待たせる
pub fn clone(p: &mut Process, flags: u64, newsp: u64, ptid: u64, tls: u64, ctid: u64) -> Action {
    let fail = |e: Errno| Action::Return(e.as_syscall_return());
    let sp = (newsp != 0).then_some(newsp);
    if flags & CLONE_THREAD != 0 {
        // スレッドはシグナルの扱いを、シグナルの扱いはメモリを共有する(Linux と同じ決まり)
        let needs = CLONE_VM | CLONE_SIGHAND | CLONE_FILES;
        if flags & needs != needs || flags & !THREAD_ALLOWED != 0 {
            return fail(Errno::EINVAL);
        }
        let mut child = p.thread();
        // CLONE_FS がなければ、今のディレクトリと umask は写し(あるなら共有のまま)
        if flags & CLONE_FS == 0 {
            child.unshare_fs();
        }
        if flags & CLONE_CHILD_CLEARTID != 0 {
            child.clear_child_tid = ctid;
        }
        let set_tid = if flags & CLONE_PARENT_SETTID != 0 {
            Some(ptid)
        } else {
            (flags & CLONE_CHILD_SETTID != 0).then_some(ctid)
        };
        return Action::Fork {
            child: Box::new(child),
            sp,
            tls: (flags & CLONE_SETTLS != 0).then_some(tls),
            set_tid,
            vfork: None,
        };
    }
    if flags & !(CSIGNAL | CLONE_VM | CLONE_VFORK) != 0 {
        return fail(Errno::EINVAL);
    }
    // CLONE_VM なら、メモリを写さずに共有する(vfork。大きなプログラムでも写すメモリが要らない)
    let mut child = if flags & CLONE_VM != 0 {
        p.vfork_child()
    } else {
        match p.fork() {
            Ok(child) => child,
            Err(e) => return fail(e),
        }
    };
    // CLONE_VFORK なら、子が execve するか終わるまで親を待たせる
    let vfork = (flags & CLONE_VFORK != 0).then(|| {
        let v = crate::process::Vfork::new();
        child.vfork_release = Some(crate::process::VforkRelease::new(v.clone()));
        v
    });
    Action::Fork {
        child: Box::new(child),
        sp,
        tls: None,
        set_tid: None,
        vfork,
    }
}

/// NULL で終わるポインタの配列が指す文字列を読む(argv、envp)。
fn string_array(p: &mut Process, ptr: u64) -> Result<Vec<Vec<u8>>, Errno> {
    let mut out = Vec::new();
    if ptr == 0 {
        return Ok(out);
    }
    for i in 0..1024u64 {
        let mut b = [0u8; 8];
        p.mem.copy_from_user(VirtAddr(ptr + i * 8), &mut b)?;
        let s = u64::from_le_bytes(b);
        if s == 0 {
            return Ok(out);
        }
        out.push(p.mem.read_cstr(VirtAddr(s), 4096)?);
    }
    Err(Errno::E2BIG)
}

/// シバン(`#!インタプリタ 引数`)の行を読む。
fn shebang(image: &[u8]) -> Option<(String, Option<String>)> {
    let rest = image.strip_prefix(b"#!")?;
    let line = rest.split(|&b| b == b'\n').next()?;
    let line = core::str::from_utf8(line).ok()?.trim();
    let mut parts = line.splitn(2, char::is_whitespace);
    let interp = String::from(parts.next()?);
    let arg = parts
        .next()
        .map(|a| String::from(a.trim()))
        .filter(|a| !a.is_empty());
    Some((interp, arg))
}

fn exec_inner(p: &mut Process, path: u64, argv: u64, envp: u64) -> Result<(u64, u64), Errno> {
    let raw = p.mem.read_cstr(VirtAddr(path), 4096)?;
    let mut path = crate::fs::vfs::normalize(
        &p.cwd(),
        core::str::from_utf8(&raw).map_err(|_| Errno::EINVAL)?,
    );
    let mut argv = string_array(p, argv)?;
    let envp = string_array(p, envp)?;
    // シバンのスクリプトなら、インタプリタを実行する(入れ子は 1 段まで)
    let mut image = None;
    for _ in 0..2 {
        let file = p.vfs.lookup(&path)?;
        p.cred.check(&file.stat(), Access::EXEC)?;
        if file.stat().kind != crate::fs::vfs::FileKind::Regular {
            return Err(Errno::EACCES);
        }
        // 先頭の 1 行だけを見る(シバンの行は 256 バイトまで)
        let mut head = [0u8; 256];
        let n = file.read(0, &mut head)?;
        match shebang(&head[..n]) {
            Some((interp, arg)) => {
                let mut new_argv = alloc::vec![interp.clone().into_bytes()];
                if let Some(arg) = arg {
                    new_argv.push(arg.into_bytes());
                }
                new_argv.push(path.clone().into_bytes());
                new_argv.extend(argv.into_iter().skip(1));
                argv = new_argv;
                path = interp;
            }
            None => {
                image = Some(file);
                break;
            }
        }
    }
    let image = image.ok_or(Errno::ELOOP)?;
    // /proc/self/exe が指す先:実行するファイルの実体(リンクをたどり切ったパス)
    let exe = p.vfs.resolve_path(&path, true)?;
    // 新しいユーザー空間に読み込む。失敗しても今のプロセスはそのまま
    let mut mem = UserMemory::new((p.new_space)()?, p.mem.phys());
    let argv_refs: Vec<&[u8]> = argv.iter().map(Vec::as_slice).collect();
    let envp_refs: Vec<&[u8]> = envp.iter().map(Vec::as_slice).collect();
    let mut random = [0u8; 16];
    super::misc::fill_random(&mut random);
    // 動的リンクなら、動的リンカ(PT_INTERP のパス)も読み込む
    let interp = match crate::exec::interpreter(&*image)? {
        Some(path) => Some(p.vfs.lookup(&path)?),
        None => None,
    };
    // setuid / setgid ビットのファイルなら、そのファイルの所有者として動く
    let mut cred = p.cred.clone();
    cred.exec_file(&image.stat());
    // ファイルから少しずつ読んで読み込む(全体をカーネルのヒープに置かない)
    let loaded = crate::exec::load_with_interp(
        &mut mem,
        &*image,
        interp.as_deref(),
        &argv_refs,
        &envp_refs,
        random,
        crate::exec::AuxIds::of(&cred),
    )?;
    // ここからは戻れない(失敗しても今のプロセスはそのまま、はここまで)
    p.mem = mem;
    p.cred = cred;
    PROCESSES.set_ids(p.pid, p.cred.ids());
    // vfork の子なら、もう親のメモリを使わないので、親を起こす
    p.vfork_release = None;
    p.fds.close_on_exec();
    // ハンドラは新しいプログラムにないので既定に戻す(ほかのスレッドとは、もう共有しない)
    let mut actions = p.sig_actions.lock().clone();
    actions.reset_for_exec();
    p.sig_actions = alloc::sync::Arc::new(crate::sync::SpinLock::new(actions));
    p.name = String::from(path.rsplit('/').next().unwrap_or(&path));
    PROCESSES.rename(p.pid, &p.name);
    PROCESSES.set_exe(p.pid, &exe);
    PROCESSES.mark_execed(p.tgid);
    p.exe = exe;
    p.entry = loaded;
    p.mem.set_brk(loaded.brk);
    p.mem.set_mmap_next(MMAP_BASE);
    // POSIX タイマは新しいプログラムに引き継がない(区間タイマは残る)
    crate::itimer::forget_posix(p.process_id());
    Ok((loaded.entry, loaded.sp))
}

/// execve(path, argv, envp)
pub fn execve(p: &mut Process, path: u64, argv: u64, envp: u64) -> Action {
    match exec_inner(p, path, argv, envp) {
        Ok((entry, sp)) => Action::Exec { entry, sp },
        Err(e) => Action::Return(e.as_syscall_return()),
    }
}

const WNOHANG: u64 = 1;

/// wait4(pid, status, options, rusage):`rusage` には回収した子(と子孫)の CPU 時間を書く
pub fn wait4(
    p: &mut Process,
    pid: i64,
    status: u64,
    options: u64,
    rusage: u64,
) -> Result<u64, Errno> {
    let filter = if pid > 0 { Some(pid as u32) } else { None };
    const WUNTRACED: u64 = 2;
    const WCONTINUED: u64 = 8;
    let want = crate::process::WaitFor {
        stopped: options & WUNTRACED != 0,
        continued: options & WCONTINUED != 0,
    };
    let found = if options & WNOHANG != 0 {
        PROCESSES.wait_child(p.process_id(), filter, want)?
    } else {
        // 子が終わるのを眠って待つ(終わった子があれば、すぐ返る)。子はプロセスのもので、
        // どのスレッドからでも待てる
        let me = p.process_id();
        Some(crate::wait::wait_event_intr(
            &[&crate::process::CHILD_WQ],
            || PROCESSES.wait_child(me, filter, want).transpose(),
        )??)
    };
    let Some((child, st, (user, sys))) = found else {
        return Ok(0);
    };
    if status != 0 {
        p.mem
            .copy_to_user(VirtAddr(status), &st.wait_status().to_le_bytes())?;
    }
    if rusage != 0 {
        p.mem
            .copy_to_user(VirtAddr(rusage), &super::rusage_bytes(user, sys))?;
    }
    Ok(child as u64)
}

/// setpgid(pid, pgid)。pid が 0 なら自分、pgid が 0 なら pid と同じ番号(新しいグループ)
pub fn setpgid(p: &mut Process, pid: u64, pgid: u64) -> Result<u64, Errno> {
    let (pid, pgid) = (pid as i32, pgid as i32);
    if pid < 0 || pgid < 0 {
        return Err(Errno::EINVAL);
    }
    let target = if pid == 0 {
        p.tgid
    } else {
        pid as crate::process::Pid
    };
    let pgid = if pgid == 0 {
        target
    } else {
        pgid as crate::process::Pid
    };
    PROCESSES.setpgid(p.tgid, target, pgid)?;
    Ok(0)
}

/// getpgid(pid)。pid が 0 なら自分(getpgrp と同じ)
pub fn getpgid(p: &mut Process, pid: u64) -> Result<u64, Errno> {
    let target = if pid as i32 == 0 {
        p.tgid
    } else {
        pid as i32 as crate::process::Pid
    };
    Ok(PROCESSES.job_of(target).ok_or(Errno::ESRCH)?.0 as u64)
}

/// getsid(pid)
pub fn getsid(p: &mut Process, pid: u64) -> Result<u64, Errno> {
    let target = if pid as i32 == 0 {
        p.tgid
    } else {
        pid as i32 as crate::process::Pid
    };
    Ok(PROCESSES.job_of(target).ok_or(Errno::ESRCH)?.1 as u64)
}

/// setsid()
pub fn setsid(p: &mut Process) -> Result<u64, Errno> {
    Ok(PROCESSES.setsid(p.tgid)? as u64)
}

/// pidfd_open(pid, flags):プロセス `pid` を指す fd を作る。いつも close-on-exec
pub fn pidfd_open(p: &mut Process, pid: u64, flags: u64) -> Result<u64, Errno> {
    const PIDFD_NONBLOCK: u64 = 0o4000; // O_NONBLOCK と同じ
    let pid = pid as i32;
    if flags & !PIDFD_NONBLOCK != 0 || pid <= 0 {
        return Err(Errno::EINVAL);
    }
    let pid = pid as crate::process::Pid;
    match PROCESSES.group_of(pid) {
        None => return Err(Errno::ESRCH),
        // スレッドの番号は指せない(プロセスの最初のスレッドだけ)
        Some(tgid) if tgid != pid => return Err(Errno::EINVAL),
        Some(_) => {}
    }
    let file = alloc::sync::Arc::new(crate::fs::pidfd::PidFd::new(pid));
    let status = crate::fs::vfs::O_RDWR | flags as u32;
    let fd = p.fds.insert(crate::fs::vfs::OpenFile::new(file, status))?;
    p.fds.set_cloexec(fd as u64, true)?;
    Ok(fd as u64)
}

/// ptrace(request, pid, addr, data)。作ったのは strace に要る分だけ(`crate::ptrace` を見る)
pub fn ptrace(p: &mut Process, request: u64, pid: u64, addr: u64, data: u64) -> Result<u64, Errno> {
    use crate::ptrace;
    const TRACEME: u64 = 0;
    const PEEKTEXT: u64 = 1;
    const PEEKDATA: u64 = 2;
    const CONT: u64 = 7;
    const KILL: u64 = 8;
    const SYSCALL: u64 = 24;
    const SETOPTIONS: u64 = 0x4200;
    const GETREGSET: u64 = 0x4204;
    const NT_PRSTATUS: u64 = 1;
    let me = p.tgid;
    let pid = pid as u32 as crate::process::Pid;
    match request {
        TRACEME => ptrace::traceme(p.pid, p.ppid)?,
        // カーネルは、読んだ 8 バイトを data の指す所に書く(libc の ptrace() がそれを返す)
        PEEKTEXT | PEEKDATA => {
            let word = ptrace::peek(me, pid, addr)?;
            p.mem.copy_to_user(VirtAddr(data), &word.to_le_bytes())?;
        }
        CONT | SYSCALL => {
            ptrace::resume(me, pid, request == SYSCALL)?;
            // data が 0 でなければ、そのシグナルを送ってから続ける
            if data != 0 {
                PROCESSES.send(pid, data as u32);
            }
        }
        KILL => {
            PROCESSES.send(pid, crate::signal::SIGKILL);
            let _ = ptrace::resume(me, pid, false);
        }
        SETOPTIONS => ptrace::set_options(me, pid, data)?,
        GETREGSET => {
            if addr != NT_PRSTATUS {
                return Err(Errno::EINVAL);
            }
            let regs = ptrace::regs(me, pid)?;
            // data は iovec(置き場所と長さ)。書けた長さを iov_len に戻す
            let mut iov = [0u8; 16];
            p.mem.copy_from_user(VirtAddr(data), &mut iov)?;
            let base = u64::from_le_bytes(iov[..8].try_into().unwrap());
            let len = u64::from_le_bytes(iov[8..].try_into().unwrap());
            let bytes: Vec<u8> = regs.iter().flat_map(|r| r.to_le_bytes()).collect();
            let n = (len as usize).min(bytes.len());
            p.mem.copy_to_user(VirtAddr(base), &bytes[..n])?;
            p.mem
                .copy_to_user(VirtAddr(data + 8), &(n as u64).to_le_bytes())?;
        }
        _ => return Err(Errno::EIO),
    }
    Ok(0)
}
