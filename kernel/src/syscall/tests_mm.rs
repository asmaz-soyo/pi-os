//! メモリ関係とその他のシステムコールのテスト。

use super::tests::{SCRATCH, call, err, get, open, process, put};
use super::*;
use crate::Errno;
use hal::addr::VirtAddr;
use hal::mmu::MapFlags;

const PROT_READ: u64 = 1;
const PROT_WRITE: u64 = 2;
const MAP_PRIVATE: u64 = 0x02;
const MAP_FIXED: u64 = 0x10;
const MAP_ANONYMOUS: u64 = 0x20;
const NO_FD: u64 = -1i64 as u64;

#[test]
fn brk_does_not_grow_over_another_mapping() {
    let (mut p, _) = process();
    let start = call(&mut p, nr::BRK, [0; 6]);
    // ヒープのすぐ上(2 ページ目)に別のマップがある
    p.mem
        .map_zeroed(VirtAddr(start + 0x1000), 0x1000, MapFlags::USER_RW)
        .unwrap();
    p.mem
        .copy_to_user(VirtAddr(start + 0x1000), b"mine")
        .unwrap();
    assert_eq!(
        call(&mut p, nr::BRK, [start + 0x800, 0, 0, 0, 0, 0]),
        start + 0x800
    );
    assert_eq!(
        call(&mut p, nr::BRK, [start + 0x3000, 0, 0, 0, 0, 0]),
        start + 0x800,
        "the old break: the range is taken"
    );
    // 縮めても、上のマップは外さない
    assert_eq!(call(&mut p, nr::BRK, [start, 0, 0, 0, 0, 0]), start);
    let mut b = [0u8; 4];
    p.mem
        .copy_from_user(VirtAddr(start + 0x1000), &mut b)
        .unwrap();
    assert_eq!(&b, b"mine");
}

#[test]
fn brk_grows_and_shrinks_the_heap() {
    let (mut p, _) = process();
    let start = call(&mut p, nr::BRK, [0; 6]);
    assert_eq!(start, 0x50_0000);
    assert_eq!(
        call(&mut p, nr::BRK, [start + 0x2345, 0, 0, 0, 0, 0]),
        start + 0x2345
    );
    p.mem
        .copy_to_user(VirtAddr(start + 0x2000), b"heap")
        .unwrap();
    assert_eq!(call(&mut p, nr::BRK, [start, 0, 0, 0, 0, 0]), start);
    assert_eq!(
        p.mem.copy_to_user(VirtAddr(start + 0x2000), b"x"),
        Err(Errno::EFAULT)
    );
    // 始まりより下には縮められない(今の値が返る)
    assert_eq!(
        call(&mut p, nr::BRK, [start - 0x1000, 0, 0, 0, 0, 0]),
        start
    );
}

#[test]
fn anonymous_mmap_returns_fresh_zeroed_writable_pages() {
    let (mut p, _) = process();
    let flags = MAP_PRIVATE | MAP_ANONYMOUS;
    let a = call(
        &mut p,
        nr::MMAP,
        [0, 0x3000, PROT_READ | PROT_WRITE, flags, NO_FD, 0],
    );
    let b = call(
        &mut p,
        nr::MMAP,
        [0, 0x1000, PROT_READ | PROT_WRITE, flags, NO_FD, 0],
    );
    assert_eq!(a % 4096, 0);
    assert!(b >= a + 0x3000 || b + 0x1000 <= a, "no overlap");
    assert_eq!(get(&mut p, a + 0x2ff8, 8), [0; 8]);
    put(&mut p, a + 0x2ff8, b"mmapped!");
}

#[test]
fn file_mmap_copies_the_contents() {
    let (mut p, _) = process();
    let fd = open(&mut p, b"/etc/motd", 0);
    let a = call(&mut p, nr::MMAP, [0, 100, PROT_READ, MAP_PRIVATE, fd, 0]);
    assert_eq!(get(&mut p, a, 18), b"Welcome to Pi-OS!\n");
    assert_eq!(
        get(&mut p, a + 18, 4),
        [0; 4],
        "the rest of the page is zero"
    );
}

#[test]
fn fixed_mmap_replaces_the_given_range() {
    let (mut p, _) = process();
    let flags = MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED;
    put(&mut p, SCRATCH, b"old");
    let a = call(
        &mut p,
        nr::MMAP,
        [SCRATCH, 0x1000, PROT_READ | PROT_WRITE, flags, NO_FD, 0],
    );
    assert_eq!(a, SCRATCH);
    assert_eq!(get(&mut p, SCRATCH, 3), [0; 3]);
}

#[test]
fn mmap_rejects_zero_length() {
    let (mut p, _) = process();
    let flags = MAP_PRIVATE | MAP_ANONYMOUS;
    assert_eq!(
        call(&mut p, nr::MMAP, [0, 0, PROT_READ, flags, NO_FD, 0]),
        err(Errno::EINVAL)
    );
}

#[test]
fn munmap_removes_pages_and_mprotect_changes_permissions() {
    let (mut p, _) = process();
    let flags = MAP_PRIVATE | MAP_ANONYMOUS;
    let a = call(
        &mut p,
        nr::MMAP,
        [0, 0x2000, PROT_READ | PROT_WRITE, flags, NO_FD, 0],
    );
    put(&mut p, a, b"keep");
    assert_eq!(
        call(&mut p, nr::MPROTECT, [a, 0x1000, PROT_READ, 0, 0, 0]),
        0
    );
    assert_eq!(p.mem.copy_to_user(VirtAddr(a), b"x"), Err(Errno::EFAULT));
    assert_eq!(get(&mut p, a, 4), b"keep", "contents survive mprotect");
    assert_eq!(
        call(&mut p, nr::MUNMAP, [a + 0x1000, 0x1000, 0, 0, 0, 0]),
        0
    );
    let mut b = [0u8; 1];
    assert_eq!(
        p.mem.copy_from_user(VirtAddr(a + 0x1000), &mut b),
        Err(Errno::EFAULT)
    );
    assert_eq!(call(&mut p, nr::MADVISE, [a, 0x1000, 4, 0, 0, 0]), 0);
}

const MADV_DONTNEED: u64 = 4;
const MADV_FREE: u64 = 8;
const PROT_NONE: u64 = 0;

#[test]
fn madvise_dontneed_gives_back_zeroed_pages() {
    // jemalloc(uv が使う)は、DONTNEED のあとのページが 0 に戻ることを当てにして使い回す
    let (mut p, _) = process();
    let flags = MAP_PRIVATE | MAP_ANONYMOUS;
    let a = call(
        &mut p,
        nr::MMAP,
        [0, 0x3000, PROT_READ | PROT_WRITE, flags, NO_FD, 0],
    );
    put(&mut p, a + 0x0ff0, b"first page");
    put(&mut p, a + 0x1ff0, b"second page");
    put(&mut p, a + 0x2000, b"third page");
    // 長さはページの単位に切り上げる(0x1001 → 2 ページ)
    assert_eq!(
        call(&mut p, nr::MADVISE, [a, 0x1001, MADV_DONTNEED, 0, 0, 0]),
        0
    );
    assert_eq!(get(&mut p, a + 0x0ff0, 10), [0; 10]);
    assert_eq!(get(&mut p, a + 0x1ff0, 11), [0; 11]);
    assert_eq!(get(&mut p, a + 0x2000, 10), b"third page");
    // 捨てたあとも、同じ権限で使える
    put(&mut p, a, b"reused");
    assert_eq!(get(&mut p, a, 6), b"reused");
}

#[test]
fn madvise_dontneed_checks_the_range_like_linux() {
    let (mut p, _) = process();
    let flags = MAP_PRIVATE | MAP_ANONYMOUS;
    let a = call(
        &mut p,
        nr::MMAP,
        [0, 0x1000, PROT_READ | PROT_WRITE, flags, NO_FD, 0],
    );
    put(&mut p, a, b"data");
    // 境界にないアドレスは EINVAL
    assert_eq!(
        call(&mut p, nr::MADVISE, [a + 1, 0x1000, MADV_DONTNEED, 0, 0, 0]),
        err(Errno::EINVAL)
    );
    // マップされていないページを含めば ENOMEM(mmap は隣を 1 ページ空けている)。
    // Linux はマップされている部分には助言を当ててから ENOMEM を返す(madvise_walk_vmas)。
    // qemu-user は ENOMEM にしないので、ここは互換テストでなくこのテストで確かめる
    assert_eq!(
        call(&mut p, nr::MADVISE, [a, 0x2000, MADV_DONTNEED, 0, 0, 0]),
        err(Errno::ENOMEM)
    );
    assert_eq!(get(&mut p, a, 4), [0; 4], "the mapped part is discarded");
    // 長さ 0 は何もせずに 0
    assert_eq!(call(&mut p, nr::MADVISE, [a, 0, MADV_DONTNEED, 0, 0, 0]), 0);
    // PROT_NONE で取っておいただけの場所は、捨てるものがないだけ
    let r = call(&mut p, nr::MMAP, [0, 0x1000, PROT_NONE, flags, NO_FD, 0]);
    assert_eq!(
        call(&mut p, nr::MADVISE, [r, 0x1000, MADV_DONTNEED, 0, 0, 0]),
        0
    );
}

#[test]
fn madvise_free_and_other_hints_keep_the_contents() {
    // MADV_FREE は「捨ててもよい」。すぐに捨てなくてもよいので、中身を残す
    let (mut p, _) = process();
    let flags = MAP_PRIVATE | MAP_ANONYMOUS;
    let a = call(
        &mut p,
        nr::MMAP,
        [0, 0x1000, PROT_READ | PROT_WRITE, flags, NO_FD, 0],
    );
    put(&mut p, a, b"kept");
    for advice in [0, 1, 2, 3, MADV_FREE] {
        assert_eq!(call(&mut p, nr::MADVISE, [a, 0x1000, advice, 0, 0, 0]), 0);
    }
    assert_eq!(get(&mut p, a, 4), b"kept");
}

#[test]
fn mremap_moves_or_grows_and_says_efault_for_unmapped_memory() {
    let (mut p, _) = process();
    put(&mut p, SCRATCH, b"move me");
    // SCRATCH の後ろはふさがっている:MAYMOVE で動かすと、中身もついてくる
    let to = call(&mut p, nr::MREMAP, [SCRATCH, 0x1000, 0x2000, 1, 0, 0]);
    assert!((to as i64) > 0 && to != SCRATCH);
    assert_eq!(get(&mut p, to, 7), b"move me");
    // 動かしたので、古い場所はもうない(musl はこの EFAULT でスタックの終わりを見つける)
    assert_eq!(
        call(&mut p, nr::MREMAP, [SCRATCH, 0x1000, 0x2000, 0, 0, 0]),
        err(Errno::EFAULT)
    );
    assert_eq!(
        call(&mut p, nr::MREMAP, [to, 0x2000, 0x1000, 0x80, 0, 0]),
        err(Errno::EINVAL)
    );
}

#[test]
fn identity_syscalls_describe_a_single_root_process() {
    let (mut p, _) = process();
    let pid = p.pid as u64;
    assert_eq!(
        call(&mut p, nr::SET_TID_ADDRESS, [SCRATCH, 0, 0, 0, 0, 0]),
        pid
    );
    assert_eq!(call(&mut p, nr::GETPID, [0; 6]), pid);
    assert_eq!(call(&mut p, nr::GETTID, [0; 6]), pid);
    assert_eq!(call(&mut p, nr::GETUID, [0; 6]), 0);
    assert_eq!(call(&mut p, nr::GETEUID, [0; 6]), 0);
    assert_eq!(call(&mut p, nr::GETGID, [0; 6]), 0);
    assert_eq!(call(&mut p, nr::GETEGID, [0; 6]), 0);
}

#[test]
fn signal_setup_is_accepted_but_does_nothing_yet() {
    let (mut p, _) = process();
    assert_eq!(call(&mut p, nr::RT_SIGACTION, [2, SCRATCH, 0, 8, 0, 0]), 0);
    assert_eq!(
        call(
            &mut p,
            nr::RT_SIGPROCMASK,
            [0, SCRATCH, SCRATCH + 8, 8, 0, 0]
        ),
        0
    );
}

#[test]
fn sched_getaffinity_reports_the_online_cpus() {
    // ホストのテストではコアが起きていない:コア 0 だけと数える
    let (mut p, _) = process();
    assert_eq!(
        call(&mut p, nr::SCHED_GETAFFINITY, [0, 128, SCRATCH, 0, 0, 0]),
        8
    );
    assert_eq!(get(&mut p, SCRATCH, 8), [1, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(
        call(&mut p, nr::SCHED_GETAFFINITY, [0, 4, SCRATCH, 0, 0, 0]),
        err(Errno::EINVAL)
    );
}

#[test]
fn getcpu_names_the_current_cpu() {
    let (mut p, _) = process();
    put(&mut p, SCRATCH, &[0xff; 8]);
    assert_eq!(
        call(&mut p, nr::GETCPU, [SCRATCH, SCRATCH + 4, 0, 0, 0, 0]),
        0
    );
    assert_eq!(get(&mut p, SCRATCH, 8), [0; 8], "cpu 0, node 0");
    assert_eq!(call(&mut p, nr::GETCPU, [0, 0, 0, 0, 0, 0]), 0);
}

#[test]
fn sched_setaffinity_needs_an_online_cpu() {
    let (mut p, _) = process();
    put(&mut p, SCRATCH, &0b10u64.to_le_bytes());
    assert_eq!(
        call(&mut p, nr::SCHED_SETAFFINITY, [0, 8, SCRATCH, 0, 0, 0]),
        err(Errno::EINVAL),
        "only CPU 1, which is not online"
    );
    put(&mut p, SCRATCH, &0b11u64.to_le_bytes());
    assert_eq!(
        call(&mut p, nr::SCHED_SETAFFINITY, [0, 8, SCRATCH, 0, 0, 0]),
        0
    );
    assert_eq!(
        call(&mut p, nr::SCHED_GETAFFINITY, [0, 8, SCRATCH + 8, 0, 0, 0]),
        8
    );
    assert_eq!(get(&mut p, SCRATCH + 8, 8), [1, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(
        call(&mut p, nr::SCHED_SETAFFINITY, [12345, 8, SCRATCH, 0, 0, 0]),
        err(Errno::ESRCH)
    );
}

#[test]
fn clock_gettime_writes_a_timespec() {
    let (mut p, _) = process();
    assert_eq!(call(&mut p, nr::CLOCK_GETTIME, [1, SCRATCH, 0, 0, 0, 0]), 0);
    let nsec = u64::from_le_bytes(get(&mut p, SCRATCH + 8, 8).try_into().unwrap());
    assert!(nsec < 1_000_000_000);
    assert_eq!(call(&mut p, nr::CLOCK_GETTIME, [0, SCRATCH, 0, 0, 0, 0]), 0);
    let sec = u64::from_le_bytes(get(&mut p, SCRATCH, 8).try_into().unwrap());
    assert!(
        sec >= crate::time::BOOT_EPOCH,
        "realtime starts at the build time"
    );
    assert_eq!(
        call(&mut p, nr::CLOCK_GETTIME, [99, SCRATCH, 0, 0, 0, 0]),
        err(Errno::EINVAL)
    );
}

#[test]
fn clock_getres_reports_one_nanosecond_for_the_clocks_it_knows() {
    // Pi-OS の時計はどれもカウンタから作るので、細かさは 1ns(Linux の高分解能の時計と同じ)
    let (mut p, _) = process();
    for clock in [0u64, 1, 4, 7] {
        assert_eq!(
            call(&mut p, nr::CLOCK_GETRES, [clock, SCRATCH, 0, 0, 0, 0]),
            0
        );
        assert_eq!(
            get(&mut p, SCRATCH, 16),
            [0u64.to_le_bytes(), 1u64.to_le_bytes()].concat()
        );
    }
    // 結果の場所が NULL でもよい(時計があるかの確かめ)。知らない時計は EINVAL
    assert_eq!(call(&mut p, nr::CLOCK_GETRES, [1, 0, 0, 0, 0, 0]), 0);
    assert_eq!(
        call(&mut p, nr::CLOCK_GETRES, [99, SCRATCH, 0, 0, 0, 0]),
        err(Errno::EINVAL)
    );
}

#[test]
fn getrandom_fills_the_buffer() {
    let (mut p, _) = process();
    assert_eq!(call(&mut p, nr::GETRANDOM, [SCRATCH, 64, 0, 0, 0, 0]), 64);
    assert_ne!(get(&mut p, SCRATCH, 64), [0u8; 64]);
}

#[test]
fn getrandom_gives_large_requests_whole_and_never_repeats() {
    let (mut p, _) = process();
    // Linux は /dev/urandom と同じ乱数を、一度に 32MiB 近くまで返す
    assert_eq!(
        call(&mut p, nr::GETRANDOM, [SCRATCH, 1000, 0, 0, 0, 0]),
        1000
    );
    let first = get(&mut p, SCRATCH, 1000);
    assert_eq!(
        call(&mut p, nr::GETRANDOM, [SCRATCH, 1000, 0, 0, 0, 0]),
        1000
    );
    assert_ne!(get(&mut p, SCRATCH, 1000), first);
}

#[test]
fn dev_hwrng_reads_the_hardware_source_raw() {
    fn fake(buf: &mut [u8]) -> usize {
        buf.fill(0x5a);
        buf.len()
    }
    crate::random::register_source("fake-rng", fake);
    let (mut p, _) = process();
    let fd = super::tests::open(&mut p, b"/dev/hwrng", 0);
    assert!((fd as i64) >= 0, "{}", fd as i64);
    assert_eq!(call(&mut p, nr::READ, [fd, SCRATCH, 8, 0, 0, 0]), 8);
    assert_eq!(get(&mut p, SCRATCH, 8), [0x5a; 8]);
}

#[test]
fn uname_names_the_system() {
    let (mut p, _) = process();
    assert_eq!(call(&mut p, nr::UNAME, [SCRATCH, 0, 0, 0, 0, 0]), 0);
    // Linux の ABI と互換なので、Linux と名乗る(ADR-0011)。Pi-OS であることは version に
    assert_eq!(&get(&mut p, SCRATCH, 6), b"Linux\0");
    assert_eq!(&get(&mut p, SCRATCH + 65 * 2, 11), b"6.1.0-pios\0");
    assert_eq!(&get(&mut p, SCRATCH + 65 * 3, 15), b"#1 Pi-OS 0.1.0\0");
    assert_eq!(&get(&mut p, SCRATCH + 65 * 4, 8), b"aarch64\0");
}

#[test]
fn user_memory_protect_keeps_frames() {
    let (mut p, _) = process();
    p.mem.copy_to_user(VirtAddr(SCRATCH), b"data").unwrap();
    p.mem
        .protect(VirtAddr(SCRATCH), 0x1000, MapFlags::USER_R)
        .unwrap();
    assert_eq!(get(&mut p, SCRATCH, 4), b"data");
}

#[test]
fn table_numbers_are_sorted_and_unique_with_names() {
    for pair in TABLE.windows(2) {
        assert!(
            pair[0].nr < pair[1].nr,
            "{} / {}",
            pair[0].name,
            pair[1].name
        );
    }
    assert!(TABLE.iter().all(|s| !s.name.is_empty() && s.args <= 6));
    assert_eq!(lookup(nr::OPENAT).map(|s| s.name), Some("openat"));
    assert!(lookup(511).is_none());
}

#[test]
fn trace_line_shows_name_arguments_and_result() {
    let s = lookup(nr::OPENAT).unwrap();
    let line = trace_line(s, &[0xffff_ffff_ffff_ff9c, 0x40_3000, 0, 0, 0, 0], 3);
    assert_eq!(
        line,
        "[trace] openat(0xffffffffffffff9c, 0x403000, 0x0) = 3"
    );
    let s = lookup(nr::READ).unwrap();
    let line = trace_line(s, &[9, 0, 1, 0, 0, 0], Errno::EBADF.as_syscall_return());
    assert_eq!(line, "[trace] read(0x9, 0x0, 0x1) = -9 (EBADF)");
}

#[test]
fn readlinkat_on_files_without_links_is_einval_or_enoent() {
    let (mut p, _) = process();
    put(&mut p, SCRATCH + 0x200, b"/etc/motd\0");
    let at_fdcwd = -100i64 as u64;
    assert_eq!(
        call(
            &mut p,
            nr::READLINKAT,
            [at_fdcwd, SCRATCH + 0x200, SCRATCH, 64, 0, 0]
        ),
        err(Errno::EINVAL)
    );
    put(&mut p, SCRATCH + 0x200, b"/nope\0");
    assert_eq!(
        call(
            &mut p,
            nr::READLINKAT,
            [at_fdcwd, SCRATCH + 0x200, SCRATCH, 64, 0, 0]
        ),
        err(Errno::ENOENT)
    );
}

#[test]
fn identity_syscalls_report_the_process_credentials() {
    let (mut p, _) = process();
    p.cred = crate::cred::Credentials::user(1000, 100);
    p.cred.euid = 1001;
    p.cred.egid = 101;
    assert_eq!(call(&mut p, nr::GETUID, [0; 6]), 1000);
    assert_eq!(call(&mut p, nr::GETEUID, [0; 6]), 1001);
    assert_eq!(call(&mut p, nr::GETGID, [0; 6]), 100);
    assert_eq!(call(&mut p, nr::GETEGID, [0; 6]), 101);
}

#[test]
fn open_checks_permissions_against_the_process_credentials() {
    let (mut p, _) = process();
    // テスト用の initramfs の /etc/secret は root 所有の 0600
    p.cred = crate::cred::Credentials::user(1000, 100);
    assert_eq!(open(&mut p, b"/etc/secret", 0), err(Errno::EACCES));
    assert_eq!(
        open(&mut p, b"/etc/motd", 0),
        3,
        "0644 is readable by others"
    );
    p.cred = crate::cred::Credentials::root();
    assert_eq!(open(&mut p, b"/etc/secret", 0), 4);
}

#[test]
fn fstat_reports_the_owner() {
    let (mut p, _) = process();
    let fd = open(&mut p, b"/etc/secret", 0);
    assert_eq!(call(&mut p, nr::FSTAT, [fd, SCRATCH, 0, 0, 0, 0]), 0);
    let st = get(&mut p, SCRATCH, 128);
    assert_eq!(
        u32::from_le_bytes(st[24..28].try_into().unwrap()),
        0,
        "st_uid"
    );
    assert_eq!(
        u32::from_le_bytes(st[16..20].try_into().unwrap()) & 0o777,
        0o600
    );
}

const SCHED_OTHER: u64 = 0;
const SCHED_FIFO: u64 = 1;

#[test]
fn sched_setscheduler_makes_the_process_realtime() {
    let (mut p, _) = process();
    assert_eq!(call(&mut p, nr::SCHED_GETSCHEDULER, [0; 6]), SCHED_OTHER);
    put(&mut p, SCRATCH, &50i32.to_le_bytes());
    assert_eq!(
        call(
            &mut p,
            nr::SCHED_SETSCHEDULER,
            [0, SCHED_FIFO, SCRATCH, 0, 0, 0]
        ),
        0
    );
    assert_eq!(call(&mut p, nr::SCHED_GETSCHEDULER, [0; 6]), SCHED_FIFO);
    assert_eq!(p.rt_priority, 50);
    // 通常に戻すときは優先度 0
    put(&mut p, SCRATCH, &0i32.to_le_bytes());
    assert_eq!(
        call(
            &mut p,
            nr::SCHED_SETSCHEDULER,
            [0, SCHED_OTHER, SCRATCH, 0, 0, 0]
        ),
        0
    );
    assert_eq!(p.rt_priority, 0);
}

#[test]
fn sched_setscheduler_checks_its_arguments() {
    let (mut p, _) = process();
    put(&mut p, SCRATCH, &100i32.to_le_bytes());
    assert_eq!(
        call(
            &mut p,
            nr::SCHED_SETSCHEDULER,
            [0, SCHED_FIFO, SCRATCH, 0, 0, 0]
        ),
        err(Errno::EINVAL)
    );
    put(&mut p, SCRATCH, &10i32.to_le_bytes());
    assert_eq!(
        call(
            &mut p,
            nr::SCHED_SETSCHEDULER,
            [0, SCHED_OTHER, SCRATCH, 0, 0, 0]
        ),
        err(Errno::EINVAL)
    );
    assert_eq!(
        call(&mut p, nr::SCHED_SETSCHEDULER, [0, 7, SCRATCH, 0, 0, 0]),
        err(Errno::EINVAL)
    );
    // 他のプロセスはまだ対象にできない
    assert_eq!(
        call(
            &mut p,
            nr::SCHED_SETSCHEDULER,
            [999, SCHED_FIFO, SCRATCH, 0, 0, 0]
        ),
        err(Errno::ESRCH)
    );
    // リアルタイムにできるのは root だけ
    p.cred = crate::cred::Credentials::user(1000, 100);
    assert_eq!(
        call(
            &mut p,
            nr::SCHED_SETSCHEDULER,
            [0, SCHED_FIFO, SCRATCH, 0, 0, 0]
        ),
        err(Errno::EPERM)
    );
}

#[test]
fn sched_yield_returns_zero() {
    let (mut p, _) = process();
    assert_eq!(call(&mut p, nr::SCHED_YIELD, [0; 6]), 0);
}

#[test]
fn sigaltstack_sets_and_reports_the_signal_stack() {
    // Rust の標準ライブラリが起動時に呼ぶ(スタックあふれを知らせるシグナル用)
    const SS_DISABLE: u32 = 2;
    let (mut p, _) = process();
    let stack_t = |sp: u64, flags: u32, size: u64| {
        let mut b = [0u8; 24];
        b[..8].copy_from_slice(&sp.to_le_bytes());
        b[8..12].copy_from_slice(&flags.to_le_bytes());
        b[16..].copy_from_slice(&size.to_le_bytes());
        b
    };
    // 最初は「なし」
    assert_eq!(
        call(&mut p, nr::SIGALTSTACK, [0, SCRATCH + 0x100, 0, 0, 0, 0]),
        0
    );
    let old = get(&mut p, SCRATCH + 0x100, 24);
    assert_eq!(
        u32::from_le_bytes(old[8..12].try_into().unwrap()),
        SS_DISABLE
    );
    // 設定して、読み戻す
    put(&mut p, SCRATCH, &stack_t(0x5000_0000, 0, 0x4000));
    assert_eq!(call(&mut p, nr::SIGALTSTACK, [SCRATCH, 0, 0, 0, 0, 0]), 0);
    assert_eq!(
        call(&mut p, nr::SIGALTSTACK, [0, SCRATCH + 0x100, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        get(&mut p, SCRATCH + 0x100, 24),
        stack_t(0x5000_0000, 0, 0x4000)
    );
    // 小さすぎる(MINSIGSTKSZ より小さい)
    put(&mut p, SCRATCH, &stack_t(0x5000_0000, 0, 0x100));
    assert_eq!(
        call(&mut p, nr::SIGALTSTACK, [SCRATCH, 0, 0, 0, 0, 0]),
        err(Errno::ENOMEM)
    );
    // 外す
    put(&mut p, SCRATCH, &stack_t(0, SS_DISABLE, 0));
    assert_eq!(call(&mut p, nr::SIGALTSTACK, [SCRATCH, 0, 0, 0, 0, 0]), 0);
    assert_eq!(p.sig_altstack.2, 0);
}

#[test]
fn sysinfo_reports_uptime_and_memory() {
    // struct sysinfo:uptime(8)、loads[3](24)、totalram(8)、freeram(8)、… mem_unit(4、104 バイト目)
    let (mut p, _) = process();
    put(&mut p, SCRATCH, &[0xff; 112]);
    assert_eq!(call(&mut p, nr::SYSINFO, [SCRATCH, 0, 0, 0, 0, 0]), 0);
    let b = get(&mut p, SCRATCH, 112);
    let word = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
    assert!(word(0) < 1_000_000, "uptime in seconds");
    // ホストのテストではページの割り当て器がないので 0。QEMU では実際の値
    assert!(word(40) <= word(32), "freeram <= totalram");
    assert_eq!(
        u32::from_le_bytes(b[104..108].try_into().unwrap()),
        1,
        "mem_unit"
    );
    assert_eq!(
        call(&mut p, nr::SYSINFO, [0, 0, 0, 0, 0, 0]),
        err(Errno::EFAULT)
    );
}

#[test]
fn a_prot_none_reservation_becomes_usable_after_mprotect() {
    // musl の pthread_create:スタックを PROT_NONE で取り、ガードの 1 ページを残して読み書きできるようにする
    let (mut p, _) = process();
    let a = call(
        &mut p,
        nr::MMAP,
        [0, 0x4000, 0, MAP_PRIVATE | MAP_ANONYMOUS, u64::MAX, 0],
    );
    assert!((a as i64) > 0);
    assert!(!p.mem.is_mapped(VirtAddr(a)), "PROT_NONE はまだ使えない");
    assert_eq!(
        call(
            &mut p,
            nr::MPROTECT,
            [a + 0x1000, 0x3000, PROT_READ | PROT_WRITE, 0, 0, 0]
        ),
        0
    );
    assert!(!p.mem.is_mapped(VirtAddr(a)), "ガードのページ");
    put(&mut p, a + 0x3ff8, b"stack!!!");
    assert_eq!(get(&mut p, a + 0x3ff8, 8), b"stack!!!");
    assert_eq!(get(&mut p, a + 0x1000, 8), [0; 8], "新しいページは 0");
    // 予約していない場所の mprotect は ENOMEM(Linux と同じ)
    assert_eq!(
        call(
            &mut p,
            nr::MPROTECT,
            [0x6000_0000, 0x1000, PROT_READ, 0, 0, 0]
        ),
        err(Errno::ENOMEM)
    );
    // munmap すると予約も消える
    assert_eq!(call(&mut p, nr::MUNMAP, [a, 0x4000, 0, 0, 0, 0]), 0);
    assert_eq!(
        call(&mut p, nr::MPROTECT, [a, 0x1000, PROT_READ, 0, 0, 0]),
        err(Errno::ENOMEM)
    );
}

#[test]
fn sched_getparam_reports_the_realtime_priority() {
    let (mut p, _) = process();
    put(&mut p, SCRATCH, &0x7fu32.to_le_bytes());
    assert_eq!(
        call(&mut p, nr::SCHED_GETPARAM, [0, SCRATCH, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        get(&mut p, SCRATCH, 4),
        0u32.to_le_bytes(),
        "SCHED_OTHER の優先度は 0"
    );
    put(&mut p, SCRATCH, &10u32.to_le_bytes());
    assert_eq!(
        call(&mut p, nr::SCHED_SETSCHEDULER, [0, 1, SCRATCH, 0, 0, 0]),
        0
    );
    assert_eq!(
        call(&mut p, nr::SCHED_GETPARAM, [0, SCRATCH + 8, 0, 0, 0, 0]),
        0
    );
    assert_eq!(get(&mut p, SCRATCH + 8, 4), 10u32.to_le_bytes());
    // sched_setparam は方針(FIFO)のまま優先度だけ変える
    put(&mut p, SCRATCH, &20u32.to_le_bytes());
    assert_eq!(
        call(&mut p, nr::SCHED_SETPARAM, [0, SCRATCH, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        call(&mut p, nr::SCHED_GETPARAM, [0, SCRATCH + 8, 0, 0, 0, 0]),
        0
    );
    assert_eq!(get(&mut p, SCRATCH + 8, 4), 20u32.to_le_bytes());
    assert_eq!(
        call(&mut p, nr::SCHED_GETPARAM, [0, 0, 0, 0, 0, 0]),
        err(Errno::EINVAL)
    );
}

#[test]
fn capget_gives_root_every_capability_and_others_none() {
    // 能力(capability)は Pi-OS では uid で決まる(root は全部)。版 3 は 32 ビット × 2 組
    const V3: u32 = 0x2008_0522;
    let (mut p, _) = process();
    let mut hdr = V3.to_le_bytes().to_vec();
    hdr.extend(0i32.to_le_bytes());
    put(&mut p, SCRATCH, &hdr);
    assert_eq!(
        call(&mut p, nr::CAPGET, [SCRATCH, SCRATCH + 0x100, 0, 0, 0, 0]),
        0
    );
    let data = get(&mut p, SCRATCH + 0x100, 24);
    assert_eq!(&data[0..4], &u32::MAX.to_le_bytes(), "effective");
    assert_eq!(&data[4..8], &u32::MAX.to_le_bytes(), "permitted");
    assert_eq!(&data[8..12], &0u32.to_le_bytes(), "inheritable");
    // 知らない版:使える版を書き戻して EINVAL
    put(&mut p, SCRATCH, &[0u8; 8]);
    assert_eq!(
        call(&mut p, nr::CAPGET, [SCRATCH, 0, 0, 0, 0, 0]),
        err(Errno::EINVAL)
    );
    assert_eq!(get(&mut p, SCRATCH, 4), V3.to_le_bytes());
    // root でなければ何もない
    p.cred.euid = 1000;
    put(&mut p, SCRATCH, &hdr);
    assert_eq!(
        call(&mut p, nr::CAPGET, [SCRATCH, SCRATCH + 0x100, 0, 0, 0, 0]),
        0
    );
    assert_eq!(get(&mut p, SCRATCH + 0x100, 24), [0u8; 24]);
}

#[test]
fn getgroups_lists_the_supplementary_groups() {
    let (mut p, _) = process();
    p.cred.groups = std::vec![10, 20];
    // 大きさ 0 なら数だけ
    assert_eq!(call(&mut p, nr::GETGROUPS, [0, 0, 0, 0, 0, 0]), 2);
    assert_eq!(call(&mut p, nr::GETGROUPS, [8, SCRATCH, 0, 0, 0, 0]), 2);
    assert_eq!(
        get(&mut p, SCRATCH, 8),
        [10u32.to_le_bytes(), 20u32.to_le_bytes()].concat()
    );
    // 入りきらなければ EINVAL
    assert_eq!(
        call(&mut p, nr::GETGROUPS, [1, SCRATCH, 0, 0, 0, 0]),
        err(Errno::EINVAL)
    );
}

#[test]
fn getrusage_fills_struct_rusage() {
    // CPU の時間はまだ数えていないので 0。中身(144 バイト)は書く
    let (mut p, _) = process();
    put(&mut p, SCRATCH, &[0xff; 144]);
    for who in [0u64, -1i64 as u64, 1] {
        assert_eq!(call(&mut p, nr::GETRUSAGE, [who, SCRATCH, 0, 0, 0, 0]), 0);
        assert_eq!(get(&mut p, SCRATCH, 144), [0u8; 144]);
    }
    assert_eq!(
        call(&mut p, nr::GETRUSAGE, [5, SCRATCH, 0, 0, 0, 0]),
        err(Errno::EINVAL)
    );
}

#[test]
fn io_uring_is_not_provided() {
    // io_uring はない(Linux で io_uring を入れずにビルドしたのと同じ ENOSYS)。libuv は古いやり方に戻る
    let (mut p, _) = process();
    assert_eq!(
        call(&mut p, nr::IO_URING_SETUP, [8, SCRATCH, 0, 0, 0, 0]),
        err(Errno::ENOSYS)
    );
    assert!(
        crate::syscall::lookup(nr::IO_URING_SETUP).is_some(),
        "known, not unimplemented"
    );
}

#[test]
fn dispatch_counts_every_syscall() {
    // 数えるのは dispatch の 1 か所(ほかのテストも同時に数えるので、増えた分だけを見る)
    let (mut p, _) = process();
    let before = crate::syscall::stats::STATS.calls(nr::GETPID);
    for _ in 0..3 {
        call(&mut p, nr::GETPID, [0; 6]);
    }
    assert!(crate::syscall::stats::STATS.calls(nr::GETPID) >= before + 3);
}

#[test]
fn rusage_puts_user_and_system_time_in_timevals() {
    // struct rusage の先頭は ru_utime と ru_stime(どちらも timeval:秒、マイクロ秒)。残りは 0
    let b = crate::syscall::rusage_bytes(2_500_000_123, 7_000);
    assert_eq!(b.len(), 144);
    assert_eq!(&b[0..8], &2u64.to_le_bytes());
    assert_eq!(&b[8..16], &500_000u64.to_le_bytes());
    assert_eq!(&b[16..24], &0u64.to_le_bytes());
    assert_eq!(&b[24..32], &7u64.to_le_bytes());
    assert!(b[32..].iter().all(|&x| x == 0));
}

const MAP_SHARED: u64 = 0x01;

#[test]
fn a_shared_mapping_of_a_memfd_is_the_file_itself() {
    // MAP_SHARED でマップした memfd:マップから読むとファイルの中身、マップに書くとファイルが変わる
    let (mut p, _) = process();
    put(&mut p, SCRATCH, b"m\0");
    let fd = call(&mut p, nr::MEMFD_CREATE, [SCRATCH, 0, 0, 0, 0, 0]);
    put(&mut p, SCRATCH + 0x100, b"hello");
    assert_eq!(
        call(&mut p, nr::WRITE, [fd, SCRATCH + 0x100, 5, 0, 0, 0]),
        5
    );
    let at = call(
        &mut p,
        nr::MMAP,
        [0, 0x1000, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0],
    );
    assert_eq!(get(&mut p, at, 5), b"hello");
    put(&mut p, at, b"HE");
    assert_eq!(
        call(&mut p, nr::PREAD64, [fd, SCRATCH + 0x200, 5, 0, 0, 0]),
        5
    );
    assert_eq!(get(&mut p, SCRATCH + 0x200, 5), b"HEllo");
    // ファイルに書いたものも、マップに見える
    put(&mut p, SCRATCH + 0x100, b"!");
    assert_eq!(
        call(&mut p, nr::PWRITE64, [fd, SCRATCH + 0x100, 1, 4, 0, 0]),
        1
    );
    assert_eq!(get(&mut p, at, 5), b"HEll!");
    // msync は成功する(中身はもともとファイルのページ)
    assert_eq!(call(&mut p, nr::MSYNC, [at, 0x1000, 4, 0, 0, 0]), 0);
}

#[test]
fn moving_a_shared_mapping_keeps_it_shared() {
    // mremap で動かしても、同じ中身(ファイルのページ)を見続ける
    let (mut p, _) = process();
    put(&mut p, SCRATCH, b"m\0");
    let fd = call(&mut p, nr::MEMFD_CREATE, [SCRATCH, 0, 0, 0, 0, 0]);
    assert_eq!(call(&mut p, nr::FTRUNCATE, [fd, 0x3000, 0, 0, 0, 0]), 0);
    let at = call(
        &mut p,
        nr::MMAP,
        [0, 0x1000, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0],
    );
    put(&mut p, at, b"abc");
    // すぐ後ろをふさいで、動かさないと伸ばせないようにする
    let blocker = call(
        &mut p,
        nr::MMAP,
        [
            at + 0x1000,
            0x1000,
            PROT_READ,
            MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED,
            NO_FD,
            0,
        ],
    );
    assert_eq!(blocker, at + 0x1000);
    const MREMAP_MAYMOVE: u64 = 1;
    let moved = call(
        &mut p,
        nr::MREMAP,
        [at, 0x1000, 0x3000, MREMAP_MAYMOVE, 0, 0],
    );
    assert_ne!(moved, at);
    assert_eq!(get(&mut p, moved, 3), b"abc");
    put(&mut p, moved + 0x2000, b"z");
    assert_eq!(
        call(&mut p, nr::PREAD64, [fd, SCRATCH + 0x100, 1, 0x2000, 0, 0]),
        1
    );
    assert_eq!(get(&mut p, SCRATCH + 0x100, 1), b"z");
}
