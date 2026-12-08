//! AF_INET(TCP、ループバック 127.0.0.1)のテスト。
//!
//! ネットワークスタックはテストのあいだで共有なので、ポート番号はテストごとに変える。
//!
//! TCP のテストは、smoltcp の TCP(protocol 0)と自作の TCP(protocol 253)の両方で回す
//! (ADR-0006:同じテストを通す)。ポートは `base` からの差で書き、実装ごとに `base` を変える。

use super::tests::{SCRATCH, call, err, get, process, put};
use super::*;
use crate::Errno;
use crate::process::Process;

const AF_INET: u64 = 2;
const SOCK_STREAM: u64 = 1;
const SOCK_NONBLOCK: u64 = 0o4000;
const SHUT_WR: u64 = 1;

/// sockaddr_in(16 バイト:ファミリー、ポート(ビッグエンディアン)、アドレス、詰め物)
fn sin(ip: [u8; 4], port: u16) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[..2].copy_from_slice(&2u16.to_le_bytes());
    b[2..4].copy_from_slice(&port.to_be_bytes());
    b[4..8].copy_from_slice(&ip);
    b
}

const LO: [u8; 4] = [127, 0, 0, 1];

/// smoltcp の TCP と自作の TCP(socket の 3 つ目の引数)
const SMOLTCP: u64 = 0;
const OWN: u64 = 253;

fn socket(p: &mut Process, ty: u64, proto: u64) -> u64 {
    let fd = call(p, nr::SOCKET, [AF_INET, ty, proto, 0, 0, 0]);
    assert!((fd as i64) >= 0, "socket: {}", fd as i64);
    fd
}

fn bind(p: &mut Process, fd: u64, ip: [u8; 4], port: u16) -> u64 {
    put(p, SCRATCH + 0x3000, &sin(ip, port));
    call(p, nr::BIND, [fd, SCRATCH + 0x3000, 16, 0, 0, 0])
}

fn connect(p: &mut Process, fd: u64, ip: [u8; 4], port: u16) -> u64 {
    put(p, SCRATCH + 0x3100, &sin(ip, port));
    call(p, nr::CONNECT, [fd, SCRATCH + 0x3100, 16, 0, 0, 0])
}

fn server(p: &mut Process, port: u16, proto: u64) -> u64 {
    let s = socket(p, SOCK_STREAM, proto);
    assert_eq!(bind(p, s, LO, port), 0);
    assert_eq!(call(p, nr::LISTEN, [s, 4, 0, 0, 0, 0]), 0);
    s
}

fn send(p: &mut Process, fd: u64, data: &[u8]) -> u64 {
    put(p, SCRATCH + 0x100, data);
    call(
        p,
        nr::WRITE,
        [fd, SCRATCH + 0x100, data.len() as u64, 0, 0, 0],
    )
}

fn recv(p: &mut Process, fd: u64) -> std::vec::Vec<u8> {
    let n = call(p, nr::READ, [fd, SCRATCH + 0x200, 64, 0, 0, 0]);
    assert!((n as i64) >= 0, "read: {}", n as i64);
    get(p, SCRATCH + 0x200, n as usize)
}

/// getsockname / getpeername の結果(アドレス, ポート)
fn name(p: &mut Process, which: u64, fd: u64) -> ([u8; 4], u16) {
    put(p, SCRATCH + 0x600, &16u32.to_le_bytes());
    assert_eq!(
        call(p, which, [fd, SCRATCH + 0x500, SCRATCH + 0x600, 0, 0, 0]),
        0
    );
    let b = get(p, SCRATCH + 0x500, 16);
    assert_eq!(u16::from_le_bytes([b[0], b[1]]), 2);
    (
        b[4..8].try_into().unwrap(),
        u16::from_be_bytes([b[2], b[3]]),
    )
}

fn tcp_over_loopback(proto: u64, base: u16) {
    let (mut p, _) = process();
    let s = server(&mut p, base + 1, proto);
    let c = socket(&mut p, SOCK_STREAM, proto);
    assert_eq!(connect(&mut p, c, LO, base + 1), 0);
    let a = call(&mut p, nr::ACCEPT, [s, 0, 0, 0, 0, 0]);
    assert!((a as i64) >= 0, "accept: {}", a as i64);
    assert_eq!(send(&mut p, c, b"hello tcp"), 9);
    assert_eq!(recv(&mut p, a), b"hello tcp");
    assert_eq!(send(&mut p, a, b"back"), 4);
    assert_eq!(recv(&mut p, c), b"back");
    // 名前:相手のポートは自動で振られたもの(49152 以上)
    assert_eq!(name(&mut p, nr::GETPEERNAME, c), (LO, base + 1));
    let (ip, port) = name(&mut p, nr::GETSOCKNAME, c);
    assert_eq!(ip, LO);
    assert!(port >= 49152, "{port}");
    assert_eq!(name(&mut p, nr::GETPEERNAME, a), (LO, port));
    // 閉じると相手は終わり(0)を読む
    call(&mut p, nr::CLOSE, [c, 0, 0, 0, 0, 0]);
    assert_eq!(recv(&mut p, a), b"");
}

fn a_listener_accepts_several_connections(proto: u64, base: u16) {
    let (mut p, _) = process();
    let s = server(&mut p, base + 2, proto);
    let c1 = socket(&mut p, SOCK_STREAM, proto);
    let c2 = socket(&mut p, SOCK_STREAM, proto);
    assert_eq!(connect(&mut p, c1, LO, base + 2), 0);
    assert_eq!(connect(&mut p, c2, LO, base + 2), 0);
    let a1 = call(&mut p, nr::ACCEPT, [s, 0, 0, 0, 0, 0]);
    let a2 = call(&mut p, nr::ACCEPT, [s, 0, 0, 0, 0, 0]);
    send(&mut p, c1, b"one");
    send(&mut p, c2, b"two");
    // どちらが先に accept されたかは決まっていないので、組で確かめる
    let (r1, r2) = (recv(&mut p, a1), recv(&mut p, a2));
    let mut got = [r1, r2];
    got.sort();
    assert_eq!(got, [b"one".to_vec(), b"two".to_vec()]);
    // 3 本目も受けられる(待ち受けのソケットが補充されている)
    let c3 = socket(&mut p, SOCK_STREAM, proto);
    assert_eq!(connect(&mut p, c3, LO, base + 2), 0);
    assert!((call(&mut p, nr::ACCEPT, [s, 0, 0, 0, 0, 0]) as i64) >= 0);
}

fn connecting_to_a_closed_port_is_refused(proto: u64, base: u16) {
    let (mut p, _) = process();
    let c = socket(&mut p, SOCK_STREAM, proto);
    assert_eq!(connect(&mut p, c, LO, base + 99), err(Errno::ECONNREFUSED));
}

fn bind_and_state_errors(proto: u64, base: u16) {
    let (mut p, _) = process();
    let s = server(&mut p, base + 3, proto);
    let t = socket(&mut p, SOCK_STREAM, proto);
    assert_eq!(bind(&mut p, t, LO, base + 3), err(Errno::EADDRINUSE));
    // このマシンのものでないアドレス
    assert_eq!(
        bind(&mut p, t, [10, 9, 8, 7], base + 4),
        err(Errno::EADDRNOTAVAIL)
    );
    // 短すぎるアドレス
    put(&mut p, SCRATCH + 0x3000, &sin(LO, base + 5));
    assert_eq!(
        call(&mut p, nr::BIND, [t, SCRATCH + 0x3000, 4, 0, 0, 0]),
        err(Errno::EINVAL)
    );
    // つながっていない(TCP は EPIPE。AF_UNIX の ENOTCONN と違う)
    assert_eq!(send(&mut p, t, b"x"), err(Errno::EPIPE));
    // 待ち受けのソケットに accept するものがない(待たない)
    let n = socket(&mut p, SOCK_STREAM | SOCK_NONBLOCK, proto);
    assert_eq!(bind(&mut p, n, LO, base + 6), 0);
    assert_eq!(call(&mut p, nr::LISTEN, [n, 1, 0, 0, 0, 0]), 0);
    assert_eq!(
        call(&mut p, nr::ACCEPT, [n, 0, 0, 0, 0, 0]),
        err(Errno::EAGAIN)
    );
    // listen していない
    assert_eq!(
        call(&mut p, nr::ACCEPT, [t, 0, 0, 0, 0, 0]),
        err(Errno::EINVAL)
    );
    // 閉じたらポートはまた使える
    call(&mut p, nr::CLOSE, [s, 0, 0, 0, 0, 0]);
    assert_eq!(bind(&mut p, t, LO, base + 3), 0);
}

fn shutdown_write_sends_end_of_file(proto: u64, base: u16) {
    let (mut p, _) = process();
    let s = server(&mut p, base + 7, proto);
    let c = socket(&mut p, SOCK_STREAM, proto);
    connect(&mut p, c, LO, base + 7);
    let a = call(&mut p, nr::ACCEPT, [s, 0, 0, 0, 0, 0]);
    send(&mut p, c, b"last");
    assert_eq!(call(&mut p, nr::SHUTDOWN, [c, SHUT_WR, 0, 0, 0, 0]), 0);
    assert_eq!(recv(&mut p, a), b"last");
    assert_eq!(recv(&mut p, a), b"");
    // 逆向きはまだ使える
    assert_eq!(send(&mut p, a, b"ok"), 2);
    assert_eq!(recv(&mut p, c), b"ok");
}

fn large_writes_arrive_whole(proto: u64, base: u16) {
    let (mut p, _) = process();
    let s = server(&mut p, base + 8, proto);
    let c = socket(&mut p, SOCK_STREAM, proto);
    connect(&mut p, c, LO, base + 8);
    let a = call(&mut p, nr::ACCEPT, [s, 0, 0, 0, 0, 0]);
    // バッファより大きいものは、相手が読むまで書けない。ここでは一度に書ける量にする
    let data: std::vec::Vec<u8> = (0..3000u32).map(|i| i as u8).collect();
    put(&mut p, SCRATCH + 0x1000, &data);
    assert_eq!(
        call(&mut p, nr::WRITE, [c, SCRATCH + 0x1000, 3000, 0, 0, 0]),
        3000
    );
    let mut got = std::vec::Vec::new();
    while got.len() < 3000 {
        let n = call(&mut p, nr::READ, [a, SCRATCH + 0x2000, 1024, 0, 0, 0]);
        assert!(n > 0 && (n as i64) > 0);
        got.extend(get(&mut p, SCRATCH + 0x2000, n as usize));
    }
    assert_eq!(got, data);
}

fn an_accepted_connection_outlives_its_listener(proto: u64, base: u16) {
    // BusyBox の nc -l と同じ:1 本 accept したら、待ち受けのソケットを閉じる
    let (mut p, _) = process();
    let s = server(&mut p, base + 9, proto);
    let c = socket(&mut p, SOCK_STREAM, proto);
    assert_eq!(connect(&mut p, c, LO, base + 9), 0);
    let a = call(&mut p, nr::ACCEPT, [s, 0, 0, 0, 0, 0]);
    call(&mut p, nr::CLOSE, [s, 0, 0, 0, 0, 0]);
    assert_eq!(send(&mut p, c, b"still here"), 10);
    assert_eq!(recv(&mut p, a), b"still here");
    assert_eq!(send(&mut p, a, b"yes"), 3);
    assert_eq!(recv(&mut p, c), b"yes");
}

/// 自作の TCP と smoltcp の TCP が、線の上で話せる(`client` から `server` につなぐ)
fn interop(client: u64, server_proto: u64, port: u16) {
    let (mut p, _) = process();
    let s = server(&mut p, port, server_proto);
    let c = socket(&mut p, SOCK_STREAM, client);
    assert_eq!(connect(&mut p, c, LO, port), 0);
    let a = call(&mut p, nr::ACCEPT, [s, 0, 0, 0, 0, 0]);
    assert!((a as i64) >= 0, "accept: {}", a as i64);
    assert_eq!(send(&mut p, c, b"from client"), 11);
    assert_eq!(recv(&mut p, a), b"from client");
    assert_eq!(send(&mut p, a, b"from server"), 11);
    assert_eq!(recv(&mut p, c), b"from server");
    call(&mut p, nr::CLOSE, [c, 0, 0, 0, 0, 0]);
    assert_eq!(recv(&mut p, a), b"");
}

fn reading_without_data_does_not_wait_when_asked_not_to(proto: u64, base: u16) {
    // npm が 7 分止まった原因:ノンブロッキングの TCP の recvfrom が、データが来るまで眠っていた
    const MSG_DONTWAIT: u64 = 0x40;
    const F_SETFL: u64 = 4;
    let (mut p, _) = process();
    let s = server(&mut p, base + 20, proto);
    let c = socket(&mut p, SOCK_STREAM, proto);
    assert_eq!(connect(&mut p, c, LO, base + 20), 0);
    let a = call(&mut p, nr::ACCEPT, [s, 0, 0, 0, 0, 0]);
    let buf = SCRATCH + 0x2000;
    // ふつうの fd でも、MSG_DONTWAIT なら待たない
    assert_eq!(
        call(&mut p, nr::RECVFROM, [c, buf, 1, MSG_DONTWAIT, 0, 0]),
        err(Errno::EAGAIN)
    );
    // O_NONBLOCK にした fd は、read も recvfrom も待たない
    assert_eq!(
        call(&mut p, nr::FCNTL, [c, F_SETFL, SOCK_NONBLOCK, 0, 0, 0]),
        0
    );
    assert_eq!(
        call(&mut p, nr::READ, [c, buf, 16, 0, 0, 0]),
        err(Errno::EAGAIN)
    );
    assert_eq!(
        call(&mut p, nr::RECVFROM, [c, buf, 16, 0, 0, 0]),
        err(Errno::EAGAIN)
    );
    // データがあれば読める
    send(&mut p, a, b"hi");
    assert_eq!(call(&mut p, nr::RECVFROM, [c, buf, 16, 0, 0, 0]), 2);
    assert_eq!(get(&mut p, buf, 2), b"hi");
}

/// ppoll で fd が書けるようになるまで待つ(1 秒まで)。revents を返す
fn wait_writable(p: &mut Process, fd: u64) -> u16 {
    const POLLOUT: u16 = 4;
    let mut pfd = [0u8; 8];
    pfd[..4].copy_from_slice(&(fd as i32).to_le_bytes());
    pfd[4..6].copy_from_slice(&POLLOUT.to_le_bytes());
    put(p, SCRATCH + 0x700, &pfd);
    let mut ts = [0u8; 16];
    ts[..8].copy_from_slice(&1u64.to_le_bytes());
    put(p, SCRATCH + 0x720, &ts);
    assert_eq!(
        call(p, nr::PPOLL, [SCRATCH + 0x700, 1, SCRATCH + 0x720, 0, 8, 0]),
        1
    );
    u16::from_le_bytes(get(p, SCRATCH + 0x706, 2).try_into().unwrap())
}

/// getsockopt(SO_ERROR):たまっていたエラー(読むと消える)
fn so_error(p: &mut Process, fd: u64) -> i32 {
    const SOL_SOCKET: u64 = 1;
    const SO_ERROR: u64 = 4;
    put(p, SCRATCH + 0x740, &4u32.to_le_bytes());
    assert_eq!(
        call(
            p,
            nr::GETSOCKOPT,
            [
                fd,
                SOL_SOCKET,
                SO_ERROR,
                SCRATCH + 0x744,
                SCRATCH + 0x740,
                0
            ]
        ),
        0
    );
    i32::from_le_bytes(get(p, SCRATCH + 0x744, 4).try_into().unwrap())
}

fn a_nonblocking_connect_returns_einprogress_and_finishes_later(proto: u64, base: u16) {
    let (mut p, _) = process();
    let s = server(&mut p, base + 22, proto);
    let c = socket(&mut p, SOCK_STREAM | SOCK_NONBLOCK, proto);
    // 待たずに返り、つながると書けるようになる
    assert_eq!(connect(&mut p, c, LO, base + 22), err(Errno::EINPROGRESS));
    assert_ne!(wait_writable(&mut p, c) & 4, 0, "POLLOUT");
    assert_eq!(so_error(&mut p, c), 0);
    // つながったあと最初の connect は 0、その次からは EISCONN(Linux と同じ)
    assert_eq!(connect(&mut p, c, LO, base + 22), 0);
    assert_eq!(connect(&mut p, c, LO, base + 22), err(Errno::EISCONN));
    let a = call(&mut p, nr::ACCEPT, [s, 0, 0, 0, 0, 0]);
    assert!((a as i64) >= 0);
    assert_eq!(send(&mut p, c, b"late"), 4);
    assert_eq!(recv(&mut p, a), b"late");
    assert_eq!(name(&mut p, nr::GETPEERNAME, c), (LO, base + 22));
}

fn a_refused_nonblocking_connect_reports_the_error_once(proto: u64, base: u16) {
    let (mut p, _) = process();
    let c = socket(&mut p, SOCK_STREAM | SOCK_NONBLOCK, proto);
    assert_eq!(connect(&mut p, c, LO, base + 24), err(Errno::EINPROGRESS));
    // 失敗も「書ける」(書くと分かる)。理由は SO_ERROR で 1 回だけ読める
    wait_writable(&mut p, c);
    assert_eq!(so_error(&mut p, c), Errno::ECONNREFUSED as i32);
    assert_eq!(so_error(&mut p, c), 0);
    assert_eq!(send(&mut p, c, b"x"), err(Errno::EPIPE));
}

/// 同じテストを、両方の実装で 1 つずつの #[test] にする
macro_rules! both {
    ($($name:ident),* $(,)?) => {
        mod smoltcp_tcp {
            $( #[test] fn $name() { super::$name(super::SMOLTCP, 7100) } )*
        }
        mod own_tcp {
            $( #[test] fn $name() { super::$name(super::OWN, 7300) } )*
        }
    };
}

both!(
    tcp_over_loopback,
    a_listener_accepts_several_connections,
    connecting_to_a_closed_port_is_refused,
    bind_and_state_errors,
    shutdown_write_sends_end_of_file,
    large_writes_arrive_whole,
    an_accepted_connection_outlives_its_listener,
    reading_without_data_does_not_wait_when_asked_not_to,
    a_nonblocking_connect_returns_einprogress_and_finishes_later,
    a_refused_nonblocking_connect_reports_the_error_once,
);

#[test]
fn own_tcp_client_talks_to_a_smoltcp_server() {
    interop(OWN, SMOLTCP, 7501);
}

#[test]
fn smoltcp_client_talks_to_an_own_tcp_server() {
    interop(SMOLTCP, OWN, 7502);
}
