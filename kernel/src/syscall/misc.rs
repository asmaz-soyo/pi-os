//! 時刻、乱数、システムの情報などのシステムコール。

use crate::Errno;
use crate::process::Process;
use hal::addr::VirtAddr;

const CLOCK_REALTIME: u64 = 0;
const CLOCK_MONOTONIC: u64 = 1;
const CLOCK_PROCESS_CPUTIME_ID: u64 = 2;
const CLOCK_THREAD_CPUTIME_ID: u64 = 3;
const CLOCK_MONOTONIC_RAW: u64 = 4;
const CLOCK_REALTIME_COARSE: u64 = 5;
const CLOCK_MONOTONIC_COARSE: u64 = 6;
const CLOCK_BOOTTIME: u64 = 7;

/// clock_gettime(clock, timespec)
pub fn clock_gettime(p: &mut Process, clock: u64, ts: u64) -> Result<u64, Errno> {
    let now = crate::time::now_ns();
    let ns = match clock {
        CLOCK_REALTIME | CLOCK_REALTIME_COARSE => crate::time::REALTIME.at(now),
        CLOCK_MONOTONIC | CLOCK_MONOTONIC_RAW | CLOCK_MONOTONIC_COARSE | CLOCK_BOOTTIME => now,
        CLOCK_PROCESS_CPUTIME_ID => {
            let (u, s) = process_cpu_time(p);
            u + s
        }
        CLOCK_THREAD_CPUTIME_ID => {
            let (u, s) = crate::sched::cpu_time(crate::sched::current());
            u + s
        }
        _ => return Err(Errno::EINVAL),
    };
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&(ns / 1_000_000_000).to_le_bytes());
    b[8..].copy_from_slice(&(ns % 1_000_000_000).to_le_bytes());
    p.mem.copy_to_user(VirtAddr(ts), &b)?;
    Ok(0)
}

/// clock_settime(clock, timespec):時計を合わせる。合わせられるのは CLOCK_REALTIME だけで、
/// root(実効 uid 0。Linux の CAP_SYS_TIME)に限る。止まらない時計(MONOTONIC など)は EINVAL
pub fn clock_settime(p: &mut Process, clock: u64, ts: u64) -> Result<u64, Errno> {
    let ns = super::time::read_timespec(p, ts)?;
    if clock != CLOCK_REALTIME {
        return Err(Errno::EINVAL);
    }
    set_realtime(p, ns)
}

/// settimeofday(tv, tz):clock_settime の古い形。struct timeval は秒とマイクロ秒。
/// タイムゾーン(`tz`)は Linux でもほぼ使われないので読み捨てる。`tv` が NULL なら何もしない
pub fn settimeofday(p: &mut Process, tv: u64, _tz: u64) -> Result<u64, Errno> {
    if tv == 0 {
        return Ok(0);
    }
    let mut b = [0u8; 16];
    p.mem.copy_from_user(VirtAddr(tv), &mut b)?;
    let sec = u64::from_le_bytes(b[..8].try_into().unwrap());
    let usec = u64::from_le_bytes(b[8..].try_into().unwrap());
    if usec >= 1_000_000 {
        return Err(Errno::EINVAL);
    }
    set_realtime(p, sec.saturating_mul(1_000_000_000) + usec * 1000)
}

fn set_realtime(p: &Process, ns: u64) -> Result<u64, Errno> {
    if p.cred.euid != 0 {
        return Err(Errno::EPERM);
    }
    crate::time::set_realtime(ns);
    Ok(0)
}

/// reboot(magic1, magic2, cmd, arg):止める・電源を切る・再起動する。root だけ(Linux の
/// CAP_SYS_BOOT。マジックを見る前に EPERM)。止める前に、ファイルシステムの変更をディスクに書く
/// (Linux の reboot(2) は書かない。`reboot -f` の前に sync するのはユーザーの仕事だが、
/// init のいない Pi-OS では、ここで書いておく)
pub fn reboot(p: &mut Process, magic1: u64, magic2: u64, cmd: u64) -> Result<u64, Errno> {
    if p.cred.euid != 0 {
        return Err(Errno::EPERM);
    }
    let Some(action) = crate::power::decode(magic1 as u32, magic2 as u32, cmd as u32)? else {
        return Ok(0);
    };
    p.vfs.commit()?;
    p.vfs.sync()?;
    crate::block::sync_all()?;
    match crate::power::perform(action)? {}
}

/// clock_getres(clock, res):時計の細かさ。どの時計もカウンタから作るので 1ns。`res` は NULL でもよい
pub fn clock_getres(p: &mut Process, clock: u64, res: u64) -> Result<u64, Errno> {
    match clock {
        CLOCK_REALTIME
        | CLOCK_REALTIME_COARSE
        | CLOCK_MONOTONIC
        | CLOCK_MONOTONIC_RAW
        | CLOCK_MONOTONIC_COARSE
        | CLOCK_BOOTTIME
        | CLOCK_PROCESS_CPUTIME_ID
        | CLOCK_THREAD_CPUTIME_ID => {}
        _ => return Err(Errno::EINVAL),
    }
    if res != 0 {
        let b = [0u64.to_le_bytes(), 1u64.to_le_bytes()].concat();
        p.mem.copy_to_user(VirtAddr(res), &b)?;
    }
    Ok(0)
}

/// 起きているコア(ビット)。ホストのテストのようにまだ数えていなければ、コア 0 だけ
fn online_cpus() -> u64 {
    (crate::percpu::ONLINE.mask() as u64).max(1)
}

/// sched_getaffinity(pid, size, mask):動いてよいコアのうち、起きているもの。
/// 書いたバイト数(cpu_set_t のうち使う 8 バイト)を返す
pub fn sched_getaffinity(p: &mut Process, pid: u64, size: u64, mask: u64) -> Result<u64, Errno> {
    sched_target(p, pid)?;
    if size < 8 {
        return Err(Errno::EINVAL);
    }
    let set = p.cpu_affinity & online_cpus();
    p.mem.copy_to_user(VirtAddr(mask), &set.to_le_bytes())?;
    Ok(8)
}

/// getcpu(cpu, node, cache):今動いているコアの番号(NUMA のノードはいつも 0)。
/// 戻った時にはもうほかのコアにいるかもしれない(Linux と同じく、目安)
pub fn getcpu(p: &mut Process, cpu: u64, node: u64) -> Result<u64, Errno> {
    if cpu != 0 {
        p.mem.copy_to_user(
            VirtAddr(cpu),
            &(crate::percpu::cpu_id() as u32).to_le_bytes(),
        )?;
    }
    if node != 0 {
        p.mem.copy_to_user(VirtAddr(node), &0u32.to_le_bytes())?;
    }
    Ok(0)
}

/// sched_setaffinity(pid, size, mask):動いてよいコアを決める。起きているコアが 1 つも
/// 入っていなければ EINVAL。今のコアが外れたら、すぐほかのコアへ移る
pub fn sched_setaffinity(p: &mut Process, pid: u64, size: u64, mask: u64) -> Result<u64, Errno> {
    sched_target(p, pid)?;
    let mut b = [0u8; 8];
    let n = (size as usize).min(8);
    p.mem.copy_from_user(VirtAddr(mask), &mut b[..n])?;
    let set = u64::from_le_bytes(b) & online_cpus();
    if set == 0 {
        return Err(Errno::EINVAL);
    }
    p.cpu_affinity = set;
    if crate::sched::set_affinity(crate::sched::current(), set)
        && set & (1 << crate::percpu::cpu_id()) == 0
    {
        crate::sched::yield_now();
    }
    Ok(0)
}

const SCHED_OTHER: u64 = 0;
const SCHED_FIFO: u64 = 1;

/// 対象のプロセス:0 か自分の番号だけ(他のプロセスはまだ扱わない)
fn sched_target(p: &Process, pid: u64) -> Result<(), Errno> {
    if pid == 0 || pid == p.pid as u64 {
        Ok(())
    } else {
        Err(Errno::ESRCH)
    }
}

/// sched_setscheduler(pid, policy, param):SCHED_OTHER(優先度 0)と SCHED_FIFO(1〜99)。
/// リアルタイムにできるのは root だけ。
pub fn sched_setscheduler(
    p: &mut Process,
    pid: u64,
    policy: u64,
    param: u64,
) -> Result<u64, Errno> {
    sched_target(p, pid)?;
    let mut b = [0u8; 4];
    p.mem.copy_from_user(VirtAddr(param), &mut b)?;
    let prio = i32::from_le_bytes(b);
    let prio = match policy {
        SCHED_OTHER if prio == 0 => 0,
        SCHED_FIFO if (1..=99).contains(&prio) => prio as u8,
        _ => return Err(Errno::EINVAL),
    };
    if prio > 0 && p.cred.euid != 0 {
        return Err(Errno::EPERM);
    }
    p.rt_priority = prio;
    crate::sched::set_priority(p.pid, prio);
    Ok(0)
}

/// sched_getscheduler(pid)
pub fn sched_getscheduler(p: &mut Process, pid: u64) -> Result<u64, Errno> {
    sched_target(p, pid)?;
    Ok(if p.rt_priority > 0 {
        SCHED_FIFO
    } else {
        SCHED_OTHER
    })
}

/// sched_getparam(pid, param):`struct sched_param { int priority }` に、今の優先度(SCHED_OTHER は 0)
pub fn sched_getparam(p: &mut Process, pid: u64, param: u64) -> Result<u64, Errno> {
    if param == 0 {
        return Err(Errno::EINVAL);
    }
    sched_target(p, pid)?;
    p.mem
        .copy_to_user(VirtAddr(param), &(p.rt_priority as i32).to_le_bytes())?;
    Ok(0)
}

/// sched_setparam(pid, param):方針はそのままで、優先度を変える
pub fn sched_setparam(p: &mut Process, pid: u64, param: u64) -> Result<u64, Errno> {
    let policy = sched_getscheduler(p, pid)?;
    sched_setscheduler(p, pid, policy, param)
}

/// capget(header, data):能力(capability)の組。Pi-OS の権限は uid で決まるので(ADR-0005)、
/// root なら全部、ほかは何もない。版 1(32 ビット × 1 組)と版 2・3(× 2 組)を受け付ける。
/// 知らない版なら、使える版(3)を header に書き戻して EINVAL(Linux と同じ:版を知るための呼び方)
pub fn capget(p: &mut Process, header: u64, data: u64) -> Result<u64, Errno> {
    const V1: u32 = 0x1998_0330;
    const V2: u32 = 0x2007_1026;
    const V3: u32 = 0x2008_0522;
    let mut h = [0u8; 8];
    p.mem.copy_from_user(VirtAddr(header), &mut h)?;
    let version = u32::from_le_bytes(h[..4].try_into().expect("4 bytes"));
    let sets = match version {
        V1 => 1,
        V2 | V3 => 2,
        _ => {
            p.mem.copy_to_user(VirtAddr(header), &V3.to_le_bytes())?;
            return Err(Errno::EINVAL);
        }
    };
    if data == 0 {
        return Ok(0);
    }
    let all = if p.cred.euid == 0 { u32::MAX } else { 0 };
    let mut out = alloc::vec::Vec::new();
    for _ in 0..sets {
        // { effective, permitted, inheritable }
        out.extend(all.to_le_bytes());
        out.extend(all.to_le_bytes());
        out.extend(0u32.to_le_bytes());
    }
    p.mem.copy_to_user(VirtAddr(data), &out)?;
    Ok(0)
}

/// getgroups(size, list):補助グループ。`size` が 0 なら数だけ返す。入りきらなければ EINVAL
pub fn getgroups(p: &mut Process, size: u64, list: u64) -> Result<u64, Errno> {
    let n = p.cred.groups.len() as u64;
    if size == 0 {
        return Ok(n);
    }
    if size < n {
        return Err(Errno::EINVAL);
    }
    let bytes: alloc::vec::Vec<u8> = p.cred.groups.iter().flat_map(|g| g.to_le_bytes()).collect();
    p.mem.copy_to_user(VirtAddr(list), &bytes)?;
    Ok(n)
}

/// getrusage(who, usage):`struct rusage`(144 バイト)。ユーザーとシステムの CPU 時間を入れる(ほかの数は 0)
pub fn getrusage(p: &mut Process, who: u64, usage: u64) -> Result<u64, Errno> {
    const RUSAGE_SELF: i64 = 0;
    const RUSAGE_CHILDREN: i64 = -1;
    const RUSAGE_THREAD: i64 = 1;
    if ![RUSAGE_SELF, RUSAGE_CHILDREN, RUSAGE_THREAD].contains(&(who as i32 as i64)) {
        return Err(Errno::EINVAL);
    }
    let (user, sys) = match who as i32 as i64 {
        RUSAGE_SELF => process_cpu_time(p),
        RUSAGE_THREAD => crate::sched::cpu_time(crate::sched::current()),
        _ => crate::process::PROCESSES.children_cpu_time(p.tgid),
    };
    p.mem
        .copy_to_user(VirtAddr(usage), &super::rusage_bytes(user, sys))?;
    Ok(0)
}

/// プロセス(スレッドのグループ)の CPU 時間:今いるスレッドと、終わったスレッドの和
fn process_cpu_time(p: &Process) -> (u64, u64) {
    crate::process::PROCESSES.cpu_time(p.tgid)
}

/// prctl(option, arg2, ...):今は PR_SET_NAME(プロセスの名前を変える。/proc の Name に出る)だけ。
pub fn prctl(p: &mut Process, option: u64, arg: u64) -> Result<u64, Errno> {
    const PR_SET_NAME: u64 = 15;
    match option {
        PR_SET_NAME => {
            // 名前は最大 16 バイト(終わりの 0 を含む)
            let raw = p.mem.read_cstr(VirtAddr(arg), 64)?;
            p.name = alloc::string::String::from_utf8_lossy(&raw[..raw.len().min(15)]).into_owned();
            crate::process::PROCESSES.rename(p.pid, &p.name);
            Ok(0)
        }
        _ => Err(Errno::EINVAL),
    }
}

/// sigaltstack(new, old):シグナルのハンドラを動かす別のスタック(SA_ONSTACK のとき使う)。
/// `stack_t { void *ss_sp; int ss_flags; size_t ss_size; }`(24 バイト)
pub fn sigaltstack(p: &mut Process, new: u64, old: u64) -> Result<u64, Errno> {
    const SS_DISABLE: i32 = 2;
    const MINSIGSTKSZ: u64 = 5120; // arm64
    let prev = p.sig_altstack;
    if new != 0 {
        let mut b = [0u8; 24];
        p.mem.copy_from_user(VirtAddr(new), &mut b)?;
        let sp = u64::from_le_bytes(b[0..8].try_into().unwrap());
        let flags = i32::from_le_bytes(b[8..12].try_into().unwrap());
        let size = u64::from_le_bytes(b[16..24].try_into().unwrap());
        p.sig_altstack = if flags & SS_DISABLE != 0 {
            (0, SS_DISABLE, 0)
        } else if size < MINSIGSTKSZ {
            return Err(Errno::ENOMEM);
        } else {
            (sp, 0, size)
        };
    }
    if old != 0 {
        let (sp, flags, size) = prev;
        let flags = if size == 0 { SS_DISABLE } else { flags };
        let mut b = [0u8; 24];
        b[0..8].copy_from_slice(&sp.to_le_bytes());
        b[8..12].copy_from_slice(&flags.to_le_bytes());
        b[16..24].copy_from_slice(&size.to_le_bytes());
        p.mem.copy_to_user(VirtAddr(old), &b)?;
    }
    Ok(0)
}

/// sysinfo(info):起動からの秒数と、メモリの量(`struct sysinfo`、112 バイト)
pub fn sysinfo(p: &mut Process, info: u64) -> Result<u64, Errno> {
    let (free, total) = crate::mm::frame_stats();
    let page = hal::addr::PAGE_SIZE;
    let mut b = [0u8; 112];
    b[0..8].copy_from_slice(&(crate::time::now_ns() / 1_000_000_000).to_le_bytes());
    b[32..40].copy_from_slice(&(total as u64 * page).to_le_bytes()); // totalram
    b[40..48].copy_from_slice(&(free as u64 * page).to_le_bytes()); // freeram
    let procs = crate::process::PROCESSES.infos().len() as u16;
    b[80..82].copy_from_slice(&procs.to_le_bytes());
    b[104..108].copy_from_slice(&1u32.to_le_bytes()); // mem_unit:上の値はバイト単位
    p.mem.copy_to_user(VirtAddr(info), &b)?;
    Ok(0)
}

/// uname(buf):`struct utsname`(65 バイトの文字列 × 6)
pub fn uname(p: &mut Process, buf: u64) -> Result<u64, Errno> {
    // sysname は Linux:Linux の ABI と互換なので、プログラム(Python の sysconfig、uv、Node.js など)が
    // Linux として扱えるように(gVisor や WSL1 と同じ。ADR-0011)。release は互換にしている版の目安。
    // Pi-OS であることは version と /proc/version に残す
    let fields: [&[u8]; 6] = [
        b"Linux",
        b"pi",
        b"6.1.0-pios",
        b"#1 Pi-OS 0.1.0",
        b"aarch64",
        b"",
    ];
    let mut b = [0u8; 65 * 6];
    for (i, f) in fields.iter().enumerate() {
        b[i * 65..i * 65 + f.len()].copy_from_slice(f);
    }
    p.mem.copy_to_user(VirtAddr(buf), &b)?;
    Ok(0)
}

/// getrandom(buf, len, flags):乱数(kernel::random の ChaCha20)で埋める。flags(GRND_RANDOM、
/// GRND_NONBLOCK)は見ない(種は起動時にもらっているので、待つことはない)。
/// Linux と同じく、一度に返すのは 32MiB - 1 バイトまで。大きな要求は 4KiB ずつ写す
pub fn getrandom(p: &mut Process, buf: u64, len: u64) -> Result<u64, Errno> {
    const MAX: u64 = (1 << 25) - 1;
    let len = len.min(MAX);
    let mut chunk = [0u8; 4096];
    let mut done = 0;
    while done < len {
        let n = ((len - done) as usize).min(chunk.len());
        crate::random::fill(&mut chunk[..n]);
        p.mem.copy_to_user(VirtAddr(buf + done), &chunk[..n])?;
        done += n as u64;
    }
    Ok(len)
}

/// カーネルの中で使う乱数(execve の AT_RANDOM など)。
pub fn fill_random(buf: &mut [u8]) {
    crate::random::fill(buf);
}

/// prlimit64(pid, resource, new, old):資源の上限を読み(old が 0 でなければ)、変える(new が 0 で
/// なければ)。getrlimit と setrlimit もこれで済ませる。`struct rlimit { rlim_cur, rlim_max }`。
/// 対象は自分のプロセスだけ(pid が 0 か自分。ほかのプロセスはまだ扱わないので ESRCH)
pub fn prlimit64(
    p: &mut Process,
    pid: u64,
    resource: u64,
    new: u64,
    old: u64,
) -> Result<u64, Errno> {
    use crate::rlimit::{Limit, RLIMIT_NOFILE};
    if pid != 0 && pid != p.tgid as u64 {
        return Err(Errno::ESRCH);
    }
    let resource = usize::try_from(resource).map_err(|_| Errno::EINVAL)?;
    let current = p.rlimits.lock().get(resource)?;
    let wanted = if new != 0 {
        let mut b = [0u8; 16];
        p.mem.copy_from_user(VirtAddr(new), &mut b)?;
        let word = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
        Some(Limit {
            cur: word(0),
            max: word(8),
        })
    } else {
        None
    };
    if old != 0 {
        let mut b = [0u8; 16];
        b[..8].copy_from_slice(&current.cur.to_le_bytes());
        b[8..].copy_from_slice(&current.max.to_le_bytes());
        p.mem.copy_to_user(VirtAddr(old), &b)?;
    }
    if let Some(limit) = wanted {
        p.rlimits.lock().set(resource, limit, p.cred.euid == 0)?;
        if resource == RLIMIT_NOFILE {
            p.fds.set_limit(limit.cur as usize);
        }
    }
    Ok(0)
}

/// struct itimerval { it_interval, it_value }(どちらも timeval:秒 8 バイト、マイクロ秒 8 バイト)を読む。
/// (間隔, 値) をナノ秒で
fn read_itimerval(p: &mut Process, ptr: u64) -> Result<(u64, u64), Errno> {
    let mut b = [0u8; 32];
    p.mem.copy_from_user(VirtAddr(ptr), &mut b)?;
    let w = |i: usize| i64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().expect("8 bytes"));
    let ns = |sec: i64, usec: i64| -> Result<u64, Errno> {
        if sec < 0 || !(0..1_000_000).contains(&usec) {
            return Err(Errno::EINVAL);
        }
        Ok(sec as u64 * 1_000_000_000 + usec as u64 * 1000)
    };
    Ok((ns(w(0), w(1))?, ns(w(2), w(3))?))
}

/// (間隔, 残り)(ナノ秒)を struct itimerval にして書く。マイクロ秒に切り上げる(0 でない残りが 0 に見えないように)
fn write_itimerval(p: &mut Process, ptr: u64, (interval, value): (u64, u64)) -> Result<(), Errno> {
    let tv = |ns: u64| {
        let us = ns.div_ceil(1000);
        [(us / 1_000_000) as i64, (us % 1_000_000) as i64]
    };
    let words = [tv(interval), tv(value)].concat();
    let bytes: alloc::vec::Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    p.mem.copy_to_user(VirtAddr(ptr), &bytes)
}

const ITIMER_REAL: u64 = 0;

/// setitimer(which, new, old)。ITIMER_REAL だけ(期限で SIGALRM)。musl の alarm もこれを使う
pub fn setitimer(p: &mut Process, which: u64, new: u64, old: u64) -> Result<u64, Errno> {
    if which != ITIMER_REAL {
        return Err(Errno::EINVAL);
    }
    let (interval, value) = if new == 0 {
        (0, 0)
    } else {
        read_itimerval(p, new)?
    };
    let (rest, old_interval) = crate::itimer::set(p.process_id(), value, interval);
    if old != 0 {
        write_itimerval(p, old, (old_interval, rest))?;
    }
    Ok(0)
}

/// getitimer(which, cur)
pub fn getitimer(p: &mut Process, which: u64, cur: u64) -> Result<u64, Errno> {
    if which != ITIMER_REAL {
        return Err(Errno::EINVAL);
    }
    let (rest, interval) = crate::itimer::get(p.process_id());
    write_itimerval(p, cur, (interval, rest))?;
    Ok(0)
}
