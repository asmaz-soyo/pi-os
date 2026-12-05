//! AF_INET6(IPv6 の TCP と UDP、ループバック ::1)のテスト。
//!
//! ネットワークスタックはほかのテストと共有なので、ポート番号はほかと重ならないもの(7600 番台)を使う。

use super::tests::{SCRATCH, call, err, get, process, put};
use super::*;
use crate::Errno;
use crate::process::Process;

const AF_INET: u64 = 2;
const AF_INET6: u64 = 10;
const SOCK_STREAM: u64 = 1;
const SOCK_DGRAM: u64 = 2;

/// ::1
const LO6: [u8; 16] = {
    let mut a = [0u8; 16];
    a[15] = 1;
    a
};

/// sockaddr_in6(28 バイト:ファミリー、ポート、flowinfo、アドレス 16 バイト、scope_id)
fn sin6(ip: [u8; 16], port: u16) -> [u8; 28] {
    let mut b = [0u8; 28];
    b[..2].copy_from_slice(&10u16.to_le_bytes());
    b[2..4].copy_from_slice(&port.to_be_bytes());
    b[8..24].copy_from_slice(&ip);
    b
}

fn sin(ip: [u8; 4], port: u16) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[..2].copy_from_slice(&2u16.to_le_bytes());
    b[2..4].copy_from_slice(&port.to_be_bytes());
    b[4..8].copy_from_slice(&ip);
    b
}

fn socket(p: &mut Process, af: u64, ty: u64) -> u64 {
    let fd = call(p, nr::SOCKET, [af, ty, 0, 0, 0, 0]);
    assert!((fd as i64) >= 0, "socket: {}", fd as i64);
    fd
}

fn with_addr(p: &mut Process, which: u64, fd: u64, addr: &[u8]) -> u64 {
    put(p, SCRATCH + 0x3000, addr);
    call(p, which, [fd, SCRATCH + 0x3000, addr.len() as u64, 0, 0, 0])
}

/// getsockname / getpeername の結果(生のバイト列)
fn name(p: &mut Process, which: u64, fd: u64) -> std::vec::Vec<u8> {
    put(p, SCRATCH + 0x600, &64u32.to_le_bytes());
    assert_eq!(
        call(p, which, [fd, SCRATCH + 0x500, SCRATCH + 0x600, 0, 0, 0]),
        0
    );
    let len = u32::from_le_bytes(get(p, SCRATCH + 0x600, 4).try_into().unwrap());
    get(p, SCRATCH + 0x500, len as usize)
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

#[test]
fn tcp_over_the_ipv6_loopback() {
    let (mut p, _) = process();
    let s = socket(&mut p, AF_INET6, SOCK_STREAM);
    assert_eq!(with_addr(&mut p, nr::BIND, s, &sin6(LO6, 7601)), 0);
    assert_eq!(call(&mut p, nr::LISTEN, [s, 4, 0, 0, 0, 0]), 0);
    let c = socket(&mut p, AF_INET6, SOCK_STREAM);
    assert_eq!(with_addr(&mut p, nr::CONNECT, c, &sin6(LO6, 7601)), 0);
    let a = call(&mut p, nr::ACCEPT, [s, 0, 0, 0, 0, 0]);
    assert!((a as i64) >= 0);
    assert_eq!(send(&mut p, c, b"hello6"), 6);
    assert_eq!(recv(&mut p, a), b"hello6");
    // アドレスは sockaddr_in6(28 バイト)で返る
    let peer = name(&mut p, nr::GETPEERNAME, c);
    assert_eq!(peer, sin6(LO6, 7601));
    let local = name(&mut p, nr::GETSOCKNAME, a);
    assert_eq!(local, sin6(LO6, 7601));
}

#[test]
fn an_ipv6_listener_on_any_also_accepts_ipv4_as_mapped_addresses() {
    // Linux と同じデュアルスタック:[::]:port で待つと IPv4 の接続も来て、相手は ::ffff:127.0.0.1
    let (mut p, _) = process();
    let s = socket(&mut p, AF_INET6, SOCK_STREAM);
    assert_eq!(with_addr(&mut p, nr::BIND, s, &sin6([0; 16], 7602)), 0);
    assert_eq!(call(&mut p, nr::LISTEN, [s, 4, 0, 0, 0, 0]), 0);
    let c = socket(&mut p, AF_INET, SOCK_STREAM);
    assert_eq!(
        with_addr(&mut p, nr::CONNECT, c, &sin([127, 0, 0, 1], 7602)),
        0
    );
    put(&mut p, SCRATCH + 0x700, &64u32.to_le_bytes());
    let a = call(
        &mut p,
        nr::ACCEPT,
        [s, SCRATCH + 0x800, SCRATCH + 0x700, 0, 0, 0],
    );
    assert!((a as i64) >= 0);
    let mut mapped = [0u8; 16];
    mapped[10..12].copy_from_slice(&[0xff, 0xff]);
    mapped[12..].copy_from_slice(&[127, 0, 0, 1]);
    let peer = get(&mut p, SCRATCH + 0x800, 28);
    assert_eq!(&peer[..2], &10u16.to_le_bytes());
    assert_eq!(&peer[8..24], &mapped);
    // IPv4 を写したアドレス(::ffff:127.0.0.1)へも、AF_INET6 のソケットでつなげる
    let c6 = socket(&mut p, AF_INET6, SOCK_STREAM);
    assert_eq!(with_addr(&mut p, nr::CONNECT, c6, &sin6(mapped, 7602)), 0);
    assert_eq!(name(&mut p, nr::GETPEERNAME, c6), sin6(mapped, 7602));
}

#[test]
fn udp_over_the_ipv6_loopback() {
    let (mut p, _) = process();
    let a = socket(&mut p, AF_INET6, SOCK_DGRAM);
    let b = socket(&mut p, AF_INET6, SOCK_DGRAM);
    assert_eq!(with_addr(&mut p, nr::BIND, a, &sin6(LO6, 7603)), 0);
    assert_eq!(with_addr(&mut p, nr::BIND, b, &sin6(LO6, 7604)), 0);
    put(&mut p, SCRATCH + 0x100, b"ping6");
    put(&mut p, SCRATCH + 0x3000, &sin6(LO6, 7603));
    assert_eq!(
        call(
            &mut p,
            nr::SENDTO,
            [b, SCRATCH + 0x100, 5, 0, SCRATCH + 0x3000, 28]
        ),
        5
    );
    put(&mut p, SCRATCH + 0x700, &64u32.to_le_bytes());
    let n = call(
        &mut p,
        nr::RECVFROM,
        [a, SCRATCH + 0x200, 64, 0, SCRATCH + 0x800, SCRATCH + 0x700],
    );
    assert_eq!(n, 5);
    assert_eq!(get(&mut p, SCRATCH + 0x200, 5), b"ping6");
    assert_eq!(get(&mut p, SCRATCH + 0x800, 28), sin6(LO6, 7604));
}

#[test]
fn addresses_of_the_wrong_family_are_refused() {
    let (mut p, _) = process();
    let s6 = socket(&mut p, AF_INET6, SOCK_STREAM);
    assert_eq!(
        with_addr(&mut p, nr::CONNECT, s6, &sin([127, 0, 0, 1], 7605)),
        err(Errno::EAFNOSUPPORT)
    );
    let s4 = socket(&mut p, AF_INET, SOCK_STREAM);
    assert_eq!(
        with_addr(&mut p, nr::CONNECT, s4, &sin6(LO6, 7605)),
        err(Errno::EAFNOSUPPORT)
    );
    // 自作の TCP は IPv4 だけ
    let own = call(&mut p, nr::SOCKET, [AF_INET6, SOCK_STREAM, 253, 0, 0, 0]);
    assert_eq!(
        with_addr(&mut p, nr::CONNECT, own, &sin6(LO6, 7605)),
        err(Errno::EAFNOSUPPORT)
    );
    // IPV6_V6ONLY は受け付ける(多くのプログラムが 0 にする)
    put(&mut p, SCRATCH, &0i32.to_le_bytes());
    assert_eq!(call(&mut p, nr::SETSOCKOPT, [s6, 41, 26, SCRATCH, 4, 0]), 0);
}
