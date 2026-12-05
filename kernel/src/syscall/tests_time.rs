//! nanosleep、timerfd、epoll のテスト。

use super::tests::{SCRATCH, call, err, get, process, put};
use super::*;
use crate::Errno;

fn timespec(sec: u64, nsec: u64) -> std::vec::Vec<u8> {
    [sec, nsec].iter().flat_map(|w| w.to_le_bytes()).collect()
}

/// struct itimerspec { it_interval, it_value }
fn itimerspec(interval_ns: u64, value_ns: u64) -> std::vec::Vec<u8> {
    let mut v = timespec(interval_ns / 1_000_000_000, interval_ns % 1_000_000_000);
    v.extend(timespec(value_ns / 1_000_000_000, value_ns % 1_000_000_000));
    v
}

#[test]
fn nanosleep_waits_at_least_the_given_time() {
    let (mut p, _) = process();
    put(&mut p, SCRATCH, &timespec(0, 2_000_000));
    let before = crate::time::now_ns();
    assert_eq!(call(&mut p, nr::NANOSLEEP, [SCRATCH, 0, 0, 0, 0, 0]), 0);
    assert!(crate::time::now_ns() - before >= 2_000_000);
    assert_eq!(
        call(&mut p, nr::CLOCK_NANOSLEEP, [1, 0, SCRATCH, 0, 0, 0]),
        0
    );
}

#[test]
fn timerfd_counts_expirations_and_read_returns_them() {
    let (mut p, _) = process();
    let fd = call(&mut p, nr::TIMERFD_CREATE, [1, 0, 0, 0, 0, 0]);
    assert_eq!(fd, 3);
    // 1ms 後に最初、そのあと 1ms ごと
    put(&mut p, SCRATCH, &itimerspec(1_000_000, 1_000_000));
    assert_eq!(
        call(&mut p, nr::TIMERFD_SETTIME, [fd, 0, SCRATCH, 0, 0, 0]),
        0
    );
    assert_eq!(call(&mut p, nr::READ, [fd, SCRATCH + 0x100, 8, 0, 0, 0]), 8);
    let n = u64::from_le_bytes(get(&mut p, SCRATCH + 0x100, 8).try_into().unwrap());
    assert!(n >= 1, "at least one expiration, got {n}");
    // 読むと回数は 0 に戻る。gettime は次の満了までの残り時間を返す
    assert_eq!(
        call(
            &mut p,
            nr::TIMERFD_GETTIME,
            [fd, SCRATCH + 0x200, 0, 0, 0, 0]
        ),
        0
    );
    let interval = u64::from_le_bytes(get(&mut p, SCRATCH + 0x208, 8).try_into().unwrap());
    assert_eq!(interval, 1_000_000);
}

#[test]
fn reading_a_timerfd_needs_an_8_byte_buffer() {
    let (mut p, _) = process();
    let fd = call(&mut p, nr::TIMERFD_CREATE, [1, 0, 0, 0, 0, 0]);
    assert_eq!(
        call(&mut p, nr::READ, [fd, SCRATCH, 4, 0, 0, 0]),
        err(Errno::EINVAL)
    );
}

const EPOLLIN: u32 = 1;
const EPOLL_CTL_ADD: u64 = 1;
const EPOLL_CTL_DEL: u64 = 2;

/// struct epoll_event(AArch64 では 16 バイト:events、詰め物、data)
fn event(events: u32, data: u64) -> std::vec::Vec<u8> {
    let mut v = events.to_le_bytes().to_vec();
    v.extend([0u8; 4]);
    v.extend(data.to_le_bytes());
    v
}

#[test]
fn epoll_reports_ready_file_descriptors_with_their_data() {
    let (mut p, _) = process();
    let ep = call(&mut p, nr::EPOLL_CREATE1, [0, 0, 0, 0, 0, 0]);
    let tfd = call(&mut p, nr::TIMERFD_CREATE, [1, 0, 0, 0, 0, 0]);
    put(&mut p, SCRATCH, &event(EPOLLIN, 0xabcd));
    assert_eq!(
        call(
            &mut p,
            nr::EPOLL_CTL,
            [ep, EPOLL_CTL_ADD, tfd, SCRATCH, 0, 0]
        ),
        0
    );
    // まだタイマを動かしていないので、待たずに 0
    assert_eq!(
        call(&mut p, nr::EPOLL_PWAIT, [ep, SCRATCH + 0x100, 4, 0, 0, 0]),
        0
    );
    put(&mut p, SCRATCH + 0x200, &itimerspec(0, 1_000_000));
    call(
        &mut p,
        nr::TIMERFD_SETTIME,
        [tfd, 0, SCRATCH + 0x200, 0, 0, 0],
    );
    // 無期限に待つ(-1)と、1ms 後に準備ができる
    assert_eq!(
        call(
            &mut p,
            nr::EPOLL_PWAIT,
            [ep, SCRATCH + 0x100, 4, u64::MAX, 0, 0]
        ),
        1
    );
    assert_eq!(get(&mut p, SCRATCH + 0x100, 16), event(EPOLLIN, 0xabcd));
}

#[test]
fn epoll_ctl_errors_and_removal() {
    let (mut p, _) = process();
    let ep = call(&mut p, nr::EPOLL_CREATE1, [0, 0, 0, 0, 0, 0]);
    put(&mut p, SCRATCH, &event(EPOLLIN, 1));
    assert_eq!(
        call(
            &mut p,
            nr::EPOLL_CTL,
            [ep, EPOLL_CTL_ADD, 77, SCRATCH, 0, 0]
        ),
        err(Errno::EBADF)
    );
    assert_eq!(
        call(&mut p, nr::EPOLL_CTL, [ep, EPOLL_CTL_ADD, 1, SCRATCH, 0, 0]),
        0
    );
    assert_eq!(
        call(&mut p, nr::EPOLL_CTL, [ep, EPOLL_CTL_ADD, 1, SCRATCH, 0, 0]),
        err(Errno::EEXIST)
    );
    assert_eq!(
        call(&mut p, nr::EPOLL_CTL, [ep, EPOLL_CTL_DEL, 1, 0, 0, 0]),
        0
    );
    assert_eq!(
        call(&mut p, nr::EPOLL_CTL, [ep, EPOLL_CTL_DEL, 1, 0, 0, 0]),
        err(Errno::ENOENT)
    );
    assert_eq!(
        call(&mut p, nr::EPOLL_CTL, [1, EPOLL_CTL_ADD, 2, SCRATCH, 0, 0]),
        err(Errno::EINVAL),
        "not an epoll fd"
    );
}

const EPOLLOUT: u32 = 4;
const EPOLLET: u32 = 1 << 31;
const EPOLLONESHOT: u32 = 1 << 30;
const EPOLL_CTL_MOD: u64 = 3;

/// 非ブロッキングのパイプ(読む側, 書く側)
fn nb_pipe(p: &mut crate::process::Process) -> (u64, u64) {
    assert_eq!(call(p, nr::PIPE2, [SCRATCH + 0x800, 0o4000, 0, 0, 0, 0]), 0);
    let b = get(p, SCRATCH + 0x800, 8);
    (
        u32::from_le_bytes(b[..4].try_into().unwrap()) as u64,
        u32::from_le_bytes(b[4..].try_into().unwrap()) as u64,
    )
}

fn watch(p: &mut crate::process::Process, ep: u64, op: u64, fd: u64, events: u32) {
    put(p, SCRATCH, &event(events, fd));
    assert_eq!(call(p, nr::EPOLL_CTL, [ep, op, fd, SCRATCH, 0, 0]), 0);
}

/// 待たずに見て、(準備のできた数, 最初の出来事)
fn ready(p: &mut crate::process::Process, ep: u64) -> (u64, u32) {
    let n = call(p, nr::EPOLL_PWAIT, [ep, SCRATCH + 0x100, 4, 0, 0, 0]);
    let first = u32::from_le_bytes(get(p, SCRATCH + 0x100, 4).try_into().unwrap());
    (n, if n > 0 { first } else { 0 })
}

/// エッジトリガで、何も起きていなければ知らせが止まる(0 になる)こと。並べて走るほかのテストが
/// POLL_WQ を起こすと「何か起きた」とみなして余分に知らせることがある(害はない)ので、何度か見る
fn goes_quiet(p: &mut crate::process::Process, ep: u64) -> bool {
    (0..100).any(|_| ready(p, ep) == (0, 0))
}

fn write_some(p: &mut crate::process::Process, fd: u64, n: u64) -> u64 {
    call(p, nr::WRITE, [fd, SCRATCH + 0x1000, n, 0, 0, 0])
}

#[test]
fn level_triggered_epoll_reports_until_drained_and_epollout_only_with_room() {
    let (mut p, _) = process();
    let ep = call(&mut p, nr::EPOLL_CREATE1, [0, 0, 0, 0, 0, 0]);
    let (r, w) = nb_pipe(&mut p);
    watch(&mut p, ep, EPOLL_CTL_ADD, r, EPOLLIN);
    watch(&mut p, ep, EPOLL_CTL_ADD, w, EPOLLOUT);
    // 書く側は空きがあるので書ける。読む側はまだ何もない
    assert_eq!(ready(&mut p, ep), (1, EPOLLOUT));
    write_some(&mut p, w, 3);
    assert_eq!(ready(&mut p, ep).0, 2);
    assert_eq!(ready(&mut p, ep).0, 2, "読むまで何度でも");
    call(&mut p, nr::READ, [r, SCRATCH + 0x2000, 8, 0, 0, 0]);
    // いっぱいにすると、書く側は書けない(EPOLLOUT を知らせない)
    while (write_some(&mut p, w, 4096) as i64) > 0 {}
    assert_eq!(ready(&mut p, ep), (1, EPOLLIN));
}

#[test]
fn edge_triggered_epoll_reports_each_change_once() {
    let (mut p, _) = process();
    let ep = call(&mut p, nr::EPOLL_CREATE1, [0, 0, 0, 0, 0, 0]);
    let (r, w) = nb_pipe(&mut p);
    watch(&mut p, ep, EPOLL_CTL_ADD, r, EPOLLIN | EPOLLET);
    watch(&mut p, ep, EPOLL_CTL_ADD, w, EPOLLOUT | EPOLLET);
    // 登録したときに書ける:1 度だけ知らせる
    assert_eq!(ready(&mut p, ep), (1, EPOLLOUT));
    assert!(goes_quiet(&mut p, ep), "何も変わっていない");
    // 書くと、読む側に新しい出来事(書く側も出来事を見る:Linux と同じく EPOLLOUT も知らせる)
    write_some(&mut p, w, 3);
    let (n, _) = ready(&mut p, ep);
    assert!(n >= 1);
    assert!(goes_quiet(&mut p, ep), "読み切らなくても、もう知らせない");
    write_some(&mut p, w, 3);
    assert!(ready(&mut p, ep).0 >= 1, "また書かれた");
}

#[test]
fn oneshot_epoll_reports_once_until_rearmed() {
    let (mut p, _) = process();
    let ep = call(&mut p, nr::EPOLL_CREATE1, [0, 0, 0, 0, 0, 0]);
    let (r, w) = nb_pipe(&mut p);
    watch(&mut p, ep, EPOLL_CTL_ADD, r, EPOLLIN | EPOLLONESHOT);
    write_some(&mut p, w, 1);
    assert_eq!(ready(&mut p, ep), (1, EPOLLIN));
    write_some(&mut p, w, 1);
    assert_eq!(ready(&mut p, ep), (0, 0), "知らせたあとは止まる");
    watch(&mut p, ep, EPOLL_CTL_MOD, r, EPOLLIN | EPOLLONESHOT);
    assert_eq!(ready(&mut p, ep), (1, EPOLLIN), "MOD で、また知らせる");
}

#[test]
fn only_root_sets_the_realtime_clock() {
    const CLOCK_REALTIME: u64 = 0;
    const CLOCK_MONOTONIC: u64 = 1;
    let (mut p, _) = process();
    // 今の時刻を読んで、そのまま合わせる(ほかのテストと共有の時計なので、動かさない)
    assert_eq!(
        call(
            &mut p,
            nr::CLOCK_GETTIME,
            [CLOCK_REALTIME, SCRATCH, 0, 0, 0, 0]
        ),
        0
    );
    let before = get(&mut p, SCRATCH, 16);
    assert_eq!(
        call(
            &mut p,
            nr::CLOCK_SETTIME,
            [CLOCK_REALTIME, SCRATCH, 0, 0, 0, 0]
        ),
        0
    );
    assert_eq!(
        call(
            &mut p,
            nr::CLOCK_GETTIME,
            [CLOCK_REALTIME, SCRATCH + 0x20, 0, 0, 0, 0]
        ),
        0
    );
    let sec = |b: &[u8]| u64::from_le_bytes(b[..8].try_into().unwrap());
    assert!(sec(&get(&mut p, SCRATCH + 0x20, 16)) >= sec(&before));
    // settimeofday(tv, tz):struct timeval は秒とマイクロ秒。tz は NULL
    let tv: std::vec::Vec<u8> = [sec(&before), 0]
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .collect();
    put(&mut p, SCRATCH + 0x40, &tv);
    assert_eq!(
        call(&mut p, nr::SETTIMEOFDAY, [SCRATCH + 0x40, 0, 0, 0, 0, 0]),
        0
    );
    // 止まらない時計(MONOTONIC)は合わせられない。ナノ秒が 10 億以上は EINVAL
    assert_eq!(
        call(
            &mut p,
            nr::CLOCK_SETTIME,
            [CLOCK_MONOTONIC, SCRATCH, 0, 0, 0, 0]
        ),
        err(Errno::EINVAL)
    );
    put(&mut p, SCRATCH + 0x60, &timespec(1, 1_000_000_000));
    assert_eq!(
        call(
            &mut p,
            nr::CLOCK_SETTIME,
            [CLOCK_REALTIME, SCRATCH + 0x60, 0, 0, 0, 0]
        ),
        err(Errno::EINVAL)
    );
    // root でなければ EPERM
    p.cred.set_uid(1000).unwrap();
    assert_eq!(
        call(
            &mut p,
            nr::CLOCK_SETTIME,
            [CLOCK_REALTIME, SCRATCH, 0, 0, 0, 0]
        ),
        err(Errno::EPERM)
    );
    assert_eq!(
        call(&mut p, nr::SETTIMEOFDAY, [SCRATCH + 0x40, 0, 0, 0, 0, 0]),
        err(Errno::EPERM)
    );
}
