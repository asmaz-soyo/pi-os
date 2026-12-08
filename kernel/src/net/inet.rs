//! AF_INET と AF_INET6:IPv4 と IPv6 の TCP と UDP のソケット(中身は smoltcp)。
//!
//! 2 つのファミリーは同じソケットの実装を使い、違うのはアドレスの形(sockaddr_in は 16 バイト、
//! sockaddr_in6 は 28 バイト)だけ。AF_INET6 のソケットは Linux と同じくデュアルスタックで、
//! `[::]` で待つと IPv4 の接続も受け、IPv4 の相手は `::ffff:a.b.c.d`(IPv4 を写したアドレス)に見える。
//!
//! インターフェースは何本でも持てる。0 番はループバック(127.0.0.0/8)、そのあとに
//! `attach` で足したもの(eth0 など)。smoltcp のソケットはインターフェースごとの SocketSet に入るので、
//! ソケットは「どのインターフェースの、どのハンドルか」([`H`])を覚える。
//! どのインターフェースを使うかは宛先で決める([`Net::route`])。0.0.0.0 での待ち受けは、
//! すべてのインターフェースで待つ。
//!
//! Linux のソケットと smoltcp のソケットは、待ち受けの考え方が違う。
//! - Linux:listen した 1 本のソケットが、何本もの接続を受ける(accept のたびに新しい fd)
//! - smoltcp:listen したソケットは、接続が来るとそのままその接続になる
//!
//! そこで listen では backlog の数だけ smoltcp のソケットを待たせておき、accept でつながったものを
//! 1 本渡して、代わりの 1 本を補充する。
//!
//! TCP は 2 つの実装から選べる(ADR-0006):
//! - smoltcp の TCP(`socket(AF_INET, SOCK_STREAM, 0)`、ふつうはこちら)
//! - 自作の TCP(`socket(AF_INET, SOCK_STREAM, 253)`。253 は実験用のプロトコル番号、RFC 3692)。
//!   各インターフェースの TCP の raw ソケットで IP パケットを受け取り、[`Engine`] に渡す。
//!   送るものには IPv4 のヘッダを付けて、宛先のインターフェースの raw ソケットに入れる。
//!   smoltcp の TCP と同時に使える(ポートは共通の表で分ける)
//!
//! smoltcp は `poll` を呼んだときだけ動く。システムコールは見るたびに自分で `poll` を呼び、
//! 答えがなければ `NET_WQ` で眠る。届いたもの・タイマーのために、カーネルのスレッドが
//! [`poll_all`] を呼び、何か動いたら眠っているタスクを起こす。

use super::stack::Stack;
use super::tcp::conn::{Endpoint, State as OwnState};
use super::tcp::engine::{Engine, Id};
use super::{
    Namespace, Options, ProtocolFamily, SOCK_DGRAM, SOCK_STREAM, Shutdown, Socket, split_type,
};
use crate::Errno;
use crate::fs::vfs::{File, FileKind, Stat};
use crate::sync::SpinLock;
use crate::wait::{WaitQueue, wait_event_intr};
use alloc::boxed::Box;
use alloc::collections::BTreeSet;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use hal::net::NetDev;
use smoltcp::iface::SocketHandle;
use smoltcp::socket::{tcp, udp};
use smoltcp::wire::{IpAddress, IpEndpoint, IpListenEndpoint};
/// アドレスの型(インターフェースの設定と問い合わせで使う。smoltcp のものをそのまま見せる)
pub use smoltcp::wire::{IpCidr, Ipv4Address, Ipv6Address};

const AF_INET: u16 = super::AF_INET as u16;
const AF_INET6: u16 = super::AF_INET6 as u16;

/// ソケットのアドレスの形
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    /// sockaddr_in(IPv4 だけ)
    V4,
    /// sockaddr_in6(IPv6 と、IPv4 を写したアドレス)
    V6,
}

impl Family {
    /// sockaddr_in / sockaddr_in6 を読む。IPv4 を写したアドレス(::ffff:a.b.c.d)は IPv4 にする
    fn parse(self, raw: &[u8]) -> Result<IpEndpoint, Errno> {
        let family = raw
            .get(..2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .ok_or(Errno::EINVAL)?;
        match self {
            Family::V4 if family == AF_INET => {
                if raw.len() < 16 {
                    return Err(Errno::EINVAL);
                }
                let port = u16::from_be_bytes([raw[2], raw[3]]);
                let ip = Ipv4Address::new(raw[4], raw[5], raw[6], raw[7]);
                Ok(IpEndpoint::new(IpAddress::Ipv4(ip), port))
            }
            Family::V6 if family == AF_INET6 => {
                if raw.len() < 24 {
                    return Err(Errno::EINVAL);
                }
                let port = u16::from_be_bytes([raw[2], raw[3]]);
                let octets: [u8; 16] = raw[8..24].try_into().expect("16 bytes");
                let ip = Ipv6Address::from_octets(octets);
                let addr = match ip.to_ipv4_mapped() {
                    Some(v4) => IpAddress::Ipv4(v4),
                    None => IpAddress::Ipv6(ip),
                };
                Ok(IpEndpoint::new(addr, port))
            }
            _ => Err(Errno::EAFNOSUPPORT),
        }
    }

    /// sockaddr_in(16 バイト)か sockaddr_in6(28 バイト)にする
    fn to_bytes(self, ep: IpEndpoint) -> Vec<u8> {
        match self {
            Family::V4 => {
                let mut b = vec![0u8; 16];
                b[..2].copy_from_slice(&AF_INET.to_le_bytes());
                b[2..4].copy_from_slice(&ep.port.to_be_bytes());
                let ip = match ep.addr {
                    IpAddress::Ipv4(ip) => ip,
                    IpAddress::Ipv6(ip) => ip.to_ipv4_mapped().unwrap_or(Ipv4Address::UNSPECIFIED),
                };
                b[4..8].copy_from_slice(&ip.octets());
                b
            }
            Family::V6 => {
                let mut b = vec![0u8; 28];
                b[..2].copy_from_slice(&AF_INET6.to_le_bytes());
                b[2..4].copy_from_slice(&ep.port.to_be_bytes());
                let ip = match ep.addr {
                    // まだ決まっていない(bind していない)なら ::
                    IpAddress::Ipv4(ip) if ip.is_unspecified() => Ipv6Address::UNSPECIFIED,
                    IpAddress::Ipv4(ip) => ip.to_ipv6_mapped(),
                    IpAddress::Ipv6(ip) => ip,
                };
                b[8..24].copy_from_slice(&ip.octets());
                b
            }
        }
    }
}
/// 1 本のソケットの送り・受けのバッファの大きさ
const BUFFER: usize = 16 * 1024;
/// 待ち受けで待たせておくソケットの数の上限
const BACKLOG_MAX: usize = 8;
/// 自作の TCP を選ぶプロトコル番号(IANA の実験用。RFC 3692)
pub const IPPROTO_OWN_TCP: u32 = 253;
/// protocol 0 / 6 の TCP のソケットに自作の TCP を使うか(`/proc/sys/net/pios/tcp`)
static DEFAULT_OWN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// 既定の TCP の実装の名前
pub fn default_tcp() -> &'static str {
    if DEFAULT_OWN.load(core::sync::atomic::Ordering::Relaxed) {
        "own"
    } else {
        "smoltcp"
    }
}

/// 既定の TCP の実装を変える(`smoltcp` か `own`。後ろの改行は無視)。変わるのは、これから作るソケット
pub fn set_default_tcp(value: &[u8]) -> Result<(), Errno> {
    let own = match value.trim_ascii_end() {
        b"smoltcp" => false,
        b"own" => true,
        _ => return Err(Errno::EINVAL),
    };
    DEFAULT_OWN.store(own, core::sync::atomic::Ordering::Relaxed);
    Ok(())
}

/// 自作の TCP の待ち受けと接続の一覧(`/proc/pios/tcp`)
pub fn own_tcp_table() -> Vec<(Endpoint, Option<Endpoint>, &'static str, u64)> {
    with_net(|n| n.own.table())
}

/// 自動で振るポートの範囲(Linux の既定の ip_local_port_range に近い)
const EPHEMERAL: core::ops::RangeInclusive<u16> = 49152..=65535;

/// smoltcp のソケットの居場所:(インターフェースの番号, その中のハンドル)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct H {
    iface: usize,
    handle: SocketHandle,
}

/// ループバックのインターフェースの番号
const LO: usize = 0;

/// ネットワーク全体
struct Net {
    /// 0 番がループバック
    stacks: Vec<Stack>,
    /// インターフェースの名前(`stacks` と同じ順。0 番は `lo`)
    names: Vec<String>,
    /// 使っているポート(TCP と UDP は別々。インターフェースをまたいで 1 つ)
    ports: BTreeSet<(Proto, u16)>,
    next_port: u16,
    /// 閉じた(close した)が、FIN のやりとりが残っているソケット
    closing: Vec<H>,
    /// 自作の TCP
    own: Engine,
}

fn seed() -> u64 {
    crate::time::now_ns() ^ 0x9e37_79b9_7f4a_7c15
}

fn is_loopback(addr: IpAddress) -> bool {
    match addr {
        IpAddress::Ipv4(ip) => ip.octets()[0] == 127,
        IpAddress::Ipv6(ip) => ip.is_loopback(),
    }
}

impl Net {
    fn new() -> Self {
        let lo = Stack::new(
            Box::new(super::loopback::Loopback::new()),
            &[
                IpCidr::new(IpAddress::v4(127, 0, 0, 1), 8),
                IpCidr::new(IpAddress::Ipv6(Ipv6Address::LOCALHOST), 128),
            ],
            seed(),
            crate::time::now_ns(),
        );
        let mut net = Self {
            stacks: Vec::new(),
            names: Vec::new(),
            ports: BTreeSet::new(),
            next_port: *EPHEMERAL.start(),
            closing: Vec::new(),
            own: Engine::new(seed(), BUFFER),
        };
        net.push("lo", lo);
        net
    }

    /// インターフェースを足す(自作の TCP のために、TCP の raw ソケットも付ける)
    fn push(&mut self, name: &str, mut stack: Stack) -> usize {
        stack.enable_raw_tcp();
        stack.ifindex = self.stacks.len() as u32;
        self.stacks.push(stack);
        self.names.push(String::from(name));
        self.stacks.len() - 1
    }

    /// 自作の TCP:raw ソケットに届いたものを Engine に渡し、Engine が送るものを raw ソケットに入れる。
    /// 何か動いたら true
    fn pump_own(&mut self, now: u64) -> bool {
        let mut inbound = Vec::new();
        for stack in &mut self.stacks {
            while let Some(p) = stack.recv_raw() {
                inbound.push(p);
            }
        }
        let mut changed = !inbound.is_empty();
        // smoltcp の TCP のソケットが実際に使っているポート。ポートの表だけでは足りない
        // (close されて表から外れても FIN のやりとりが残っているもの、待ち受けが閉じられたあとも
        // 続いている accept した接続がある)
        let smol_ports: BTreeSet<u16> = if inbound.is_empty() {
            BTreeSet::new()
        } else {
            self.stacks.iter().flat_map(|s| s.tcp_ports()).collect()
        };
        for packet in &inbound {
            let Some((src, dst, tcp)) = split_ipv4(packet) else {
                continue;
            };
            if tcp.len() < 4 {
                continue;
            }
            // smoltcp の TCP のポートに来たものは smoltcp が答える。自作のポートか、だれも使っていない
            // ポートなら、当てはまる接続がなければ自作のほうが RST を返す(bind しただけのポートも
            // 「だれも使っていない」:Linux も listen 前のポートへの SYN には RST を返す)
            let port = u16::from_be_bytes([tcp[2], tcp[3]]);
            let rst = !smol_ports.contains(&port) || self.own.owns_port(port);
            self.own.input(src, dst, tcp, now, rst);
        }
        for (src, dst, tcp) in self.own.output(now) {
            if let Ok(i) = self.route(IpAddress::Ipv4(dst)) {
                self.stacks[i].send_raw(&ipv4_packet(src, dst, &tcp));
                changed = true;
            }
        }
        changed
    }

    /// 届いたものを処理しきるまで poll し、閉じ終わったソケットを片付ける。何か変わったら
    /// 待っているタスクを起こす
    fn poll(&mut self) {
        let mut changed = false;
        for _ in 0..32 {
            if !self.poll_once() {
                break;
            }
            changed = true;
        }
        if changed {
            NET_WQ.wake_all();
        }
    }

    /// すべてのインターフェースを 1 回ずつ poll し、閉じ終わったソケットを片付ける。何か変わったら true
    fn poll_once(&mut self) -> bool {
        let now = crate::time::now_ns();
        let mut changed = false;
        for stack in &mut self.stacks {
            changed |= stack.poll(now);
        }
        changed |= self.pump_own(now);
        let stacks = &mut self.stacks;
        self.closing.retain(|&h| {
            let sockets = &mut stacks[h.iface].sockets;
            let done = matches!(
                sockets.get::<tcp::Socket>(h.handle).state(),
                tcp::State::Closed | tcp::State::TimeWait
            );
            if done {
                sockets.remove(h.handle);
            }
            !done
        });
        changed
    }

    fn tcp(&mut self, h: H) -> &mut tcp::Socket<'static> {
        self.stacks[h.iface]
            .sockets
            .get_mut::<tcp::Socket>(h.handle)
    }

    fn udp(&mut self, h: H) -> &mut udp::Socket<'static> {
        self.stacks[h.iface]
            .sockets
            .get_mut::<udp::Socket>(h.handle)
    }

    fn add<S: smoltcp::socket::AnySocket<'static>>(&mut self, iface: usize, s: S) -> H {
        H {
            iface,
            handle: self.stacks[iface].sockets.add(s),
        }
    }

    fn remove(&mut self, h: H) {
        self.stacks[h.iface].sockets.remove(h.handle);
    }

    /// 宛先 `dst` に送るインターフェース。127/8 はループバック、それ以外は同じネットワークにいる
    /// インターフェース、なければデフォルトルートのあるインターフェース
    fn route(&self, dst: IpAddress) -> Result<usize, Errno> {
        if dst.is_unspecified() {
            return Err(Errno::ENETUNREACH);
        }
        if is_loopback(dst) {
            return Ok(LO);
        }
        let others = || self.stacks.iter().enumerate().skip(1);
        if let Some((i, _)) =
            others().find(|(_, s)| s.iface.ip_addrs().iter().any(|c| c.contains_addr(&dst)))
        {
            return Ok(i);
        }
        others()
            .find(|(_, s)| s.has_default_route(matches!(dst, IpAddress::Ipv6(_))))
            .map(|(i, _)| i)
            .ok_or(Errno::ENETUNREACH)
    }

    /// bind できるアドレスなら、それを持つインターフェース(0.0.0.0 なら None = すべて)
    fn owner(&self, addr: IpAddress) -> Result<Option<usize>, Errno> {
        if addr.is_unspecified() {
            return Ok(None);
        }
        if is_loopback(addr) {
            return Ok(Some(LO));
        }
        self.stacks
            .iter()
            .position(|s| s.iface.has_ip_addr(addr))
            .map(Some)
            .ok_or(Errno::EADDRNOTAVAIL)
    }

    /// `addr` で待つインターフェースの一覧
    fn ifaces_for(&self, addr: IpAddress) -> Result<Vec<usize>, Errno> {
        Ok(match self.owner(addr)? {
            Some(i) => vec![i],
            None => (0..self.stacks.len()).collect(),
        })
    }

    /// 空いているポートを 1 つ振る
    fn ephemeral(&mut self, proto: Proto) -> Result<u16, Errno> {
        for _ in EPHEMERAL {
            let port = self.next_port;
            self.next_port = if port == *EPHEMERAL.end() {
                *EPHEMERAL.start()
            } else {
                port + 1
            };
            if self.ports.insert((proto, port)) {
                return Ok(port);
            }
        }
        Err(Errno::EADDRINUSE)
    }

    fn new_tcp(&mut self) -> tcp::Socket<'static> {
        let mut s = tcp::Socket::new(
            tcp::SocketBuffer::new(vec![0; BUFFER]),
            tcp::SocketBuffer::new(vec![0; BUFFER]),
        );
        // ACK をまとめず、小さいものもすぐ送る(対話的な使い方で待たせない)
        s.set_ack_delay(None);
        s.set_nagle_enabled(false);
        s
    }

    /// インターフェース `iface` に、待ち受けのソケットを 1 本足す
    fn add_listener(&mut self, iface: usize, local: IpEndpoint) -> Result<H, Errno> {
        let mut s = self.new_tcp();
        let addr = (!local.addr.is_unspecified()).then_some(local.addr);
        s.listen(IpListenEndpoint {
            addr,
            port: local.port,
        })
        .map_err(|_| Errno::EINVAL)?;
        Ok(self.add(iface, s))
    }
}

/// ポートの持ち主のプロトコル
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Proto {
    Tcp,
    Udp,
}

/// IPv4 のパケットを (送り元, 宛先, 中身) に分ける
fn split_ipv4(p: &[u8]) -> Option<(Ipv4Address, Ipv4Address, &[u8])> {
    if p.len() < 20 || p[0] >> 4 != 4 {
        return None;
    }
    let header = (p[0] & 0xf) as usize * 4;
    let total = (u16::from_be_bytes([p[2], p[3]]) as usize).min(p.len());
    if header < 20 || header > total {
        return None;
    }
    let addr = |i: usize| Ipv4Address::new(p[i], p[i + 1], p[i + 2], p[i + 3]);
    Some((addr(12), addr(16), &p[header..total]))
}

/// TCP のセグメントに IPv4 のヘッダ(20 バイト)を付ける。ヘッダのチェックサムは smoltcp が入れる
fn ipv4_packet(src: Ipv4Address, dst: Ipv4Address, tcp: &[u8]) -> Vec<u8> {
    let total = (20 + tcp.len()) as u16;
    let mut p = Vec::with_capacity(total as usize);
    p.extend_from_slice(&[0x45, 0]); // バージョン 4、ヘッダ 5 × 4 バイト
    p.extend_from_slice(&total.to_be_bytes());
    p.extend_from_slice(&[0, 0, 0x40, 0]); // 識別子、分割しない(DF)
    p.extend_from_slice(&[64, 6, 0, 0]); // TTL、プロトコル(TCP)、チェックサム
    p.extend_from_slice(&src.octets());
    p.extend_from_slice(&dst.octets());
    p.extend_from_slice(tcp);
    p
}

/// 自作の TCP の端点にする。自作の TCP は IPv4 だけ(`::` は 0.0.0.0 として待つ)
fn endpoint(ep: IpEndpoint) -> Result<Endpoint, Errno> {
    let addr = match ep.addr {
        IpAddress::Ipv4(addr) => addr,
        IpAddress::Ipv6(ip) if ip.is_unspecified() => Ipv4Address::UNSPECIFIED,
        IpAddress::Ipv6(_) => return Err(Errno::EAFNOSUPPORT),
    };
    Ok(Endpoint {
        addr,
        port: ep.port,
    })
}

fn ip_endpoint(ep: Endpoint) -> IpEndpoint {
    IpEndpoint::new(IpAddress::Ipv4(ep.addr), ep.port)
}

/// TCP の接続:smoltcp のソケットか、自作の TCP の接続か
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum T {
    Smol(H),
    Own(Id),
}

/// 待ち受け:smoltcp は待たせておくソケットの束、自作は 1 つの待ち受け
enum Listen {
    Smol(Vec<H>),
    Own(Id),
}

/// 2 つの実装の違いを、ここで吸収する(ソケットの層は `T` だけを見る)
impl Net {
    /// 3 ウェイハンドシェイクの結果(まだなら None)。つながったら自分の端
    fn connected(&mut self, t: T) -> Option<Result<Option<IpEndpoint>, Errno>> {
        match t {
            T::Smol(h) => match self.tcp(h).state() {
                tcp::State::SynSent | tcp::State::SynReceived => None,
                tcp::State::Closed => Some(Err(Errno::ECONNREFUSED)),
                _ => Some(Ok(self.tcp(h).local_endpoint())),
            },
            T::Own(id) => {
                let c = self.own.conn(id)?;
                match c.state {
                    OwnState::SynSent | OwnState::SynReceived => None,
                    OwnState::Closed => Some(Err(c.error().unwrap_or(Errno::ECONNREFUSED))),
                    _ => Some(Ok(Some(ip_endpoint(c.local)))),
                }
            }
        }
    }

    /// 読む。読むものがまだなければ None
    fn t_recv(&mut self, t: T, buf: &mut [u8]) -> Option<Result<usize, Errno>> {
        self.t_receive(t, buf, false)
    }

    /// 読む(`peek` なら受け取りのバッファに残す:MSG_PEEK)
    fn t_receive(&mut self, t: T, buf: &mut [u8], peek: bool) -> Option<Result<usize, Errno>> {
        match t {
            T::Smol(h) => {
                let s = self.tcp(h);
                if s.can_recv() {
                    let r = if peek {
                        s.peek_slice(buf)
                    } else {
                        s.recv_slice(buf)
                    };
                    return Some(r.map_err(|_| Errno::ECONNRESET));
                }
                // 相手が FIN を送った(か、接続が終わった):終わり
                (!s.may_recv()).then_some(Ok(0))
            }
            T::Own(id) => {
                let Some(c) = self.own.conn(id) else {
                    return Some(Ok(0));
                };
                if c.readable() > 0 {
                    return Some(Ok(if peek { c.peek(buf) } else { c.recv(buf) }));
                }
                if c.is_eof() || c.state == OwnState::Closed {
                    return Some(match c.error() {
                        Some(Errno::ECONNRESET) => Err(Errno::ECONNRESET),
                        _ => Ok(0),
                    });
                }
                None
            }
        }
    }

    /// 書けるだけ書く(0 もある)。もう書けない(shutdown した、切れた)なら EPIPE
    fn t_send(&mut self, t: T, data: &[u8]) -> Result<usize, Errno> {
        match t {
            T::Smol(h) => {
                let s = self.tcp(h);
                if !s.may_send() {
                    return Err(Errno::EPIPE);
                }
                Ok(if s.can_send() {
                    s.send_slice(data).unwrap_or(0)
                } else {
                    0
                })
            }
            T::Own(id) => match self.own.conn(id) {
                Some(c) if c.may_send() => Ok(c.send(data)),
                _ => Err(Errno::EPIPE),
            },
        }
    }

    /// 読むものがある(か、終わりを読める)
    fn t_readable(&mut self, t: T) -> bool {
        match t {
            T::Smol(h) => {
                let s = self.tcp(h);
                s.can_recv() || !s.may_recv()
            }
            T::Own(id) => self
                .own
                .conn(id)
                .is_none_or(|c| c.readable() > 0 || c.is_eof() || c.state == OwnState::Closed),
        }
    }

    /// 送るほうを閉じる(FIN を送る)
    fn t_close(&mut self, t: T) {
        match t {
            T::Smol(h) => self.tcp(h).close(),
            T::Own(id) => {
                if let Some(c) = self.own.conn(id) {
                    c.close();
                }
            }
        }
    }

    /// ソケットが閉じられた:FIN を送り、やりとりが終わったら片付ける
    fn t_release(&mut self, t: T) {
        match t {
            T::Smol(h) => {
                self.tcp(h).close();
                self.closing.push(h);
            }
            T::Own(id) => self.own.release(id),
        }
    }

    /// つながらなかった接続を捨てる
    fn t_forget(&mut self, t: T) {
        match t {
            T::Smol(h) => self.remove(h),
            T::Own(id) => self.own.release(id),
        }
    }
}

static NET: SpinLock<Option<Net>> = SpinLock::new(None);

/// ソケットを待つタスクの待ち行列(ネットワーク全体で 1 つ)。ネットワークの状態が変わったら
/// (poll で何か動いたら)全員を起こし、それぞれが自分のソケットを見直す
static NET_WQ: WaitQueue = WaitQueue::new();

/// インターフェースを足す。`addr` があればそのアドレスを、`gateway` があればデフォルトルートを設定する。
/// `addr` が None なら、アドレスなどは DHCP でもらう。返すのはインターフェースの番号
pub fn attach(
    name: &str,
    dev: Box<dyn NetDev>,
    addr: Option<IpCidr>,
    gateway: Option<Ipv4Address>,
) -> usize {
    let mut guard = NET.lock();
    let net = guard.get_or_insert_with(Net::new);
    let mut addrs: Vec<IpCidr> = addr.into_iter().collect();
    // IPv6 のリンクローカルアドレス(MAC から作る)。SLAAC はこれでルーターに問い合わせる
    if dev.link_type() == hal::net::LinkType::Ethernet {
        addrs.push(IpCidr::new(IpAddress::Ipv6(link_local(dev.mac())), 64));
    }
    let mut stack = Stack::new(dev, &addrs, seed(), crate::time::now_ns());
    if let Some(gw) = gateway {
        let _ = stack.iface.routes_mut().add_default_ipv4_route(gw);
    }
    if addr.is_none() {
        stack.start_dhcp();
    }
    net.push(name, stack)
}

/// すべてのインターフェースを 1 巡だけ poll する(届いたパケットを処理し、再送などをする)。
/// カーネルのスレッドが定期的に呼ぶ。返すのは、次に poll が要るまでの時間(ナノ秒、`max_ns` まで。
/// まだやることがあれば 0)。長く続けて走らないように、1 巡で止める
pub fn poll_all(max_ns: u64) -> u64 {
    let mut guard = NET.lock();
    let Some(net) = guard.as_mut() else {
        return max_ns;
    };
    if net.poll_once() {
        NET_WQ.wake_all();
        return 0;
    }
    let now = crate::time::now_ns();
    let own = net.own.poll_at().map(|t| t.saturating_sub(now));
    net.stacks
        .iter_mut()
        .filter_map(|s| s.poll_delay(now))
        .chain(own)
        .fold(max_ns, u64::min)
}

/// インターフェース `iface` の DNS サーバー(DHCP で教えてもらったもの)
pub fn dns_of(iface: usize) -> Vec<Ipv4Address> {
    NET.lock()
        .as_ref()
        .and_then(|n| n.stacks.get(iface))
        .map(|s| s.dns.clone())
        .unwrap_or_default()
}

/// インターフェースの名前(`lo`、`eth0`、…)
pub fn interface_names() -> Vec<String> {
    with_net(|n| n.names.clone())
}

/// インターフェース `name` で行き来したフレームの記録(pcap のファイルの形)
pub fn pcap_of(name: &str) -> Option<Vec<u8>> {
    with_net(|n| {
        let i = n.names.iter().position(|x| x == name)?;
        Some(n.stacks[i].capture.pcap())
    })
}

/// poll せずに `Net` を見る(まだなければ作る)
fn with_net<R>(f: impl FnOnce(&mut Net) -> R) -> R {
    f(NET.lock().get_or_insert_with(Net::new))
}

/// すべてのインターフェースの DNS サーバー(重なりは1つにする)
pub fn dns_servers() -> Vec<Ipv4Address> {
    let mut all: Vec<Ipv4Address> = Vec::new();
    if let Some(n) = NET.lock().as_ref() {
        for s in n.stacks.iter().flat_map(|s| s.dns.iter()) {
            if !all.contains(s) {
                all.push(*s);
            }
        }
    }
    all
}

/// MAC アドレスから作る IPv6 のリンクローカルアドレス(fe80::、EUI-64:真ん中に ff:fe を入れ、
/// 先頭のバイトの「世界で 1 つ」のビットを反転する。RFC 4291 付録 A)
pub fn link_local(mac: [u8; 6]) -> Ipv6Address {
    let mut o = [0u8; 16];
    o[0] = 0xfe;
    o[1] = 0x80;
    o[8..11].copy_from_slice(&[mac[0] ^ 0x02, mac[1], mac[2]]);
    o[11..13].copy_from_slice(&[0xff, 0xfe]);
    o[13..16].copy_from_slice(&mac[3..6]);
    Ipv6Address::from_octets(o)
}

/// インターフェース `iface` の IPv6 アドレス(リンクローカルでないもの。SLAAC でもらう)
pub fn ipv6_of(iface: usize) -> Option<Ipv6Address> {
    NET.lock()
        .as_ref()
        .and_then(|n| n.stacks.get(iface))
        .and_then(|s| {
            s.iface.ip_addrs().iter().find_map(|c| match c.address() {
                IpAddress::Ipv6(a) if !a.is_unicast_link_local() && !a.is_loopback() => Some(a),
                _ => None,
            })
        })
}

/// インターフェース `iface` の IPv4 アドレス
pub fn ipv4_of(iface: usize) -> Option<Ipv4Address> {
    NET.lock()
        .as_ref()
        .and_then(|n| n.stacks.get(iface))
        .and_then(|s| s.iface.ipv4_addr())
}

/// ネットワークを poll してから `f` を呼ぶ(呼んだあとも poll して、書いたものを送り出す)
fn with<R>(f: impl FnOnce(&mut Net) -> R) -> R {
    let mut guard = NET.lock();
    let net = guard.get_or_insert_with(Net::new);
    net.poll();
    let r = f(net);
    net.poll();
    r
}

/// `f` が答え(Some)を返すまで待つ。見るたびに poll し、答えがなければ、ネットワークの状態が
/// 変わる(届いた、送れた、タイマーで再送した)まで眠る
fn wait<R>(
    nonblock: bool,
    mut f: impl FnMut(&mut Net) -> Option<Result<R, Errno>>,
) -> Result<R, Errno> {
    if nonblock {
        return with(&mut f).unwrap_or(Err(Errno::EAGAIN));
    }
    wait_event_intr(&[&NET_WQ], || with(&mut f))?
}

/// AF_INET と AF_INET6
pub struct Inet(Family);

pub static INET: Inet = Inet(Family::V4);
pub static INET6: Inet = Inet(Family::V6);

impl ProtocolFamily for Inet {
    fn socket(&self, ty: u32, protocol: u32) -> Result<Arc<dyn File>, Errno> {
        const IPPROTO_TCP: u32 = 6;
        const IPPROTO_UDP: u32 = 17;
        let (kind, _) = split_type(ty)?;
        match (kind, protocol) {
            (SOCK_STREAM, 0 | IPPROTO_TCP | IPPROTO_OWN_TCP) => Ok(Arc::new(InetSocket {
                family: self.0,
                state: SpinLock::new(State::Idle { local: None }),
                error: SpinLock::new(None),
                in_progress: core::sync::atomic::AtomicBool::new(false),
                options: Options::default(),
                own: protocol == IPPROTO_OWN_TCP || default_tcp() == "own",
            })),
            (SOCK_DGRAM, 0 | IPPROTO_UDP) => Ok(Arc::new(UdpSocket {
                family: self.0,
                state: SpinLock::new(UdpState::default()),
                options: Options::default(),
            })),
            (SOCK_STREAM | SOCK_DGRAM, _) => Err(Errno::EPROTONOSUPPORT),
            _ => Err(Errno::ESOCKTNOSUPPORT),
        }
    }
}

fn unspecified() -> IpEndpoint {
    IpEndpoint::new(IpAddress::Ipv4(Ipv4Address::UNSPECIFIED), 0)
}

enum State {
    /// 作っただけ(bind していれば local がある。ポートはこのソケットのもの)
    Idle { local: Option<IpEndpoint> },
    /// 待ち受け中
    Listening { local: IpEndpoint, pending: Listen },
    /// つなぎにいっている(ノンブロッキングの connect が EINPROGRESS を返したあと)。
    /// `bound`:connect の前に bind していたアドレス(失敗したら Idle に戻す)
    Connecting {
        handle: T,
        bound: Option<IpEndpoint>,
        remote: IpEndpoint,
        port: u16,
    },
    /// つながった。`owns_port`:ポートをこのソケットが持っているか(accept したものは待ち受け側のもの)
    Connected {
        handle: T,
        local: IpEndpoint,
        peer: IpEndpoint,
        owns_port: bool,
        read_shut: bool,
    },
}

pub struct InetSocket {
    family: Family,
    state: SpinLock<State>,
    options: Options,
    /// 自作の TCP を使う
    own: bool,
    /// たまっているエラー(ノンブロッキングの connect が失敗した理由。SO_ERROR で読むと消える)
    error: SpinLock<Option<Errno>>,
    /// ノンブロッキングの connect が EINPROGRESS を返した。つながったあと最初の connect は 0 を返す
    /// (それより後は EISCONN。Linux と同じ)
    in_progress: core::sync::atomic::AtomicBool,
}

impl InetSocket {
    /// つながったソケットの (handle, 読む側を閉じたか)
    fn connection(&self) -> Result<(T, bool), Errno> {
        self.settle();
        match &*self.state.lock() {
            State::Connected {
                handle, read_shut, ..
            } => Ok((*handle, *read_shut)),
            _ => Err(Errno::ENOTCONN),
        }
    }
}

/// 待たせているソケットのうち、つながったもの(の位置)
fn ready(net: &mut Net, pending: &[H]) -> Option<usize> {
    pending.iter().position(|&h| {
        !matches!(
            net.tcp(h).state(),
            tcp::State::Listen | tcp::State::SynReceived | tcp::State::Closed
        )
    })
}

impl InetSocket {
    /// つなぎにいっているなら、ハンドシェイクが終わったかを見て、状態を進める(待たない)
    fn settle(&self) {
        let handle = match &*self.state.lock() {
            State::Connecting { handle, .. } => *handle,
            _ => return,
        };
        if let Some(r) = with(|net| net.connected(handle)) {
            self.finish(r);
        }
    }

    /// ハンドシェイクの結果で、Connecting から進める。失敗なら後始末をして Idle に戻し、理由をためる
    fn finish(&self, result: Result<Option<IpEndpoint>, Errno>) {
        let mut state = self.state.lock();
        let State::Connecting {
            handle,
            bound,
            remote,
            port,
        } = *state
        else {
            return;
        };
        match result {
            Ok(me) => {
                *state = State::Connected {
                    handle,
                    local: me.unwrap_or(IpEndpoint::new(remote.addr, port)),
                    peer: remote,
                    owns_port: true,
                    read_shut: false,
                };
            }
            Err(e) => {
                with(|net| {
                    net.t_forget(handle);
                    if bound.is_none() {
                        net.ports.remove(&(Proto::Tcp, port));
                    }
                });
                // bind していたなら、そのポートはまだこのソケットのもの
                *state = State::Idle { local: bound };
                *self.error.lock() = Some(e);
            }
        }
    }

    /// ハンドシェイクが終わるまで眠って待ち、結果を返す
    fn wait_connected(&self) -> Result<(), Errno> {
        let handle = match &*self.state.lock() {
            State::Connecting { handle, .. } => *handle,
            State::Connected { .. } => return Ok(()),
            _ => return Err(self.error.lock().take().unwrap_or(Errno::ECONNREFUSED)),
        };
        // シグナルで起こされたら EINTR(つなぎにいくのは続ける。Linux と同じ)
        let r = wait(false, |net| net.connected(handle).map(Ok))?;
        self.finish(r);
        match &*self.state.lock() {
            State::Connected { .. } => Ok(()),
            _ => Err(self.error.lock().take().unwrap_or(Errno::ECONNREFUSED)),
        }
    }
}

impl Socket for InetSocket {
    fn take_error(&self) -> Option<Errno> {
        self.settle();
        self.error.lock().take()
    }

    fn sock_type(&self) -> u32 {
        SOCK_STREAM
    }

    fn options(&self) -> &Options {
        &self.options
    }

    fn peek_from(&self, buf: &mut [u8], nonblock: bool) -> Result<(usize, Vec<u8>), Errno> {
        let (h, read_shut) = self.connection()?;
        if read_shut || buf.is_empty() {
            return Ok((0, Vec::new()));
        }
        Ok((
            wait(nonblock, |net| net.t_receive(h, buf, true))?,
            Vec::new(),
        ))
    }

    fn bind(&self, _ns: &mut dyn Namespace, raw: &[u8]) -> Result<(), Errno> {
        let mut ep = self.family.parse(raw)?;
        let mut state = self.state.lock();
        if !matches!(*state, State::Idle { local: None }) {
            return Err(Errno::EINVAL);
        }
        with(|net| {
            net.owner(ep.addr)?;
            if ep.port == 0 {
                ep.port = net.ephemeral(Proto::Tcp)?;
            } else if !net.ports.insert((Proto::Tcp, ep.port)) {
                return Err(Errno::EADDRINUSE);
            }
            Ok(())
        })?;
        *state = State::Idle { local: Some(ep) };
        Ok(())
    }

    fn listen(&self, backlog: usize) -> Result<(), Errno> {
        let mut state = self.state.lock();
        let local = match &*state {
            State::Idle { local } => *local,
            State::Listening { .. } => return Ok(()),
            State::Connected { .. } | State::Connecting { .. } => return Err(Errno::EINVAL),
        };
        let n = backlog.clamp(1, BACKLOG_MAX);
        let (local, pending) = with(|net| {
            // bind していなければ、ポートを自動で振る(Linux と同じ)
            let local = match local {
                Some(l) => l,
                None => IpEndpoint::new(unspecified().addr, net.ephemeral(Proto::Tcp)?),
            };
            let ifaces = net.ifaces_for(local.addr)?;
            if self.own {
                return Ok((local, Listen::Own(net.own.listen(endpoint(local)?, n))));
            }
            let mut pending = Vec::new();
            for iface in ifaces {
                for _ in 0..n {
                    pending.push(net.add_listener(iface, local)?);
                }
            }
            Ok::<_, Errno>((local, Listen::Smol(pending)))
        })?;
        *state = State::Listening { local, pending };
        Ok(())
    }

    fn accept(&self, nonblock: bool) -> Result<(Arc<dyn File>, Vec<u8>), Errno> {
        if !matches!(*self.state.lock(), State::Listening { .. }) {
            return Err(Errno::EINVAL);
        }
        wait(nonblock, |net| {
            let mut state = self.state.lock();
            let State::Listening { local, pending } = &mut *state else {
                return Some(Err(Errno::EINVAL));
            };
            let (handle, me, peer) = match pending {
                Listen::Smol(pending) => {
                    let i = ready(net, pending)?;
                    // つながったものを渡し、代わりを補充する
                    let handle = pending.remove(i);
                    match net.add_listener(handle.iface, *local) {
                        Ok(h) => pending.push(h),
                        Err(e) => return Some(Err(e)),
                    }
                    let s = net.tcp(handle);
                    let me = s.local_endpoint().unwrap_or(*local);
                    let peer = s.remote_endpoint().unwrap_or(unspecified());
                    (T::Smol(handle), me, peer)
                }
                Listen::Own(l) => {
                    let id = net.own.accept(*l)?;
                    let c = net.own.conn(id)?;
                    (T::Own(id), ip_endpoint(c.local), ip_endpoint(c.remote))
                }
            };
            let file: Arc<dyn File> = Arc::new(InetSocket {
                family: self.family,
                state: SpinLock::new(State::Connected {
                    handle,
                    local: me,
                    peer,
                    owns_port: false,
                    read_shut: false,
                }),
                options: Options::default(),
                own: self.own,
                error: SpinLock::new(None),
                in_progress: core::sync::atomic::AtomicBool::new(false),
            });
            Some(Ok((file, self.family.to_bytes(peer))))
        })
    }

    fn connect(&self, _ns: &mut dyn Namespace, raw: &[u8], nonblock: bool) -> Result<(), Errno> {
        use core::sync::atomic::Ordering;
        let remote = self.family.parse(raw)?;
        self.settle();
        let local = match &*self.state.lock() {
            State::Idle { local } => *local,
            State::Listening { .. } => return Err(Errno::EINVAL),
            // ノンブロッキングでつなぎにいったものが、つながった:最初の 1 回だけ 0
            State::Connected { .. } if self.in_progress.swap(false, Ordering::Relaxed) => {
                return Ok(());
            }
            State::Connected { .. } => return Err(Errno::EISCONN),
            // まだつなぎにいっている:待たないなら EALREADY、待つなら終わるまで
            State::Connecting { .. } if nonblock => return Err(Errno::EALREADY),
            State::Connecting { .. } => None,
        };
        if matches!(*self.state.lock(), State::Connecting { .. }) {
            return self.wait_connected();
        }
        // 前のノンブロッキングの connect が失敗していたら、その理由を返す(Linux と同じ)
        self.in_progress.store(false, Ordering::Relaxed);
        if let Some(e) = self.error.lock().take() {
            return Err(e);
        }
        let (handle, port) = with(|net| {
            let iface = net.route(remote.addr)?;
            let port = match local {
                Some(l) => l.port,
                None => net.ephemeral(Proto::Tcp)?,
            };
            if self.own {
                let Some(addr) = net.stacks[iface].iface.ipv4_addr() else {
                    if local.is_none() {
                        net.ports.remove(&(Proto::Tcp, port));
                    }
                    return Err(Errno::ENETUNREACH);
                };
                let me = Endpoint { addr, port };
                let now = crate::time::now_ns();
                return Ok((T::Own(net.own.connect(me, endpoint(remote)?, now)), port));
            }
            let s = net.new_tcp();
            let handle = net.add(iface, s);
            let stack = &mut net.stacks[iface];
            let cx = stack.iface.context();
            let r = stack
                .sockets
                .get_mut::<tcp::Socket>(handle.handle)
                .connect(cx, remote, port);
            if r.is_err() {
                net.remove(handle);
                if local.is_none() {
                    net.ports.remove(&(Proto::Tcp, port));
                }
                return Err(Errno::EINVAL);
            }
            Ok((T::Smol(handle), port))
        })?;
        *self.state.lock() = State::Connecting {
            handle,
            bound: local,
            remote,
            port,
        };
        // ノンブロッキングなら、3 ウェイ・ハンドシェイクを待たずに返る(終わると書けるようになる)
        if nonblock {
            self.in_progress.store(true, Ordering::Relaxed);
            return Err(Errno::EINPROGRESS);
        }
        self.wait_connected()
    }

    fn local_addr(&self) -> Vec<u8> {
        self.family.to_bytes(match &*self.state.lock() {
            State::Idle { local } => local.unwrap_or(unspecified()),
            State::Listening { local, .. } => *local,
            State::Connected { local, .. } => *local,
            // まだつながっていない:ポートだけ(アドレスは経路で決まる)
            State::Connecting { port, .. } => IpEndpoint::new(unspecified().addr, *port),
        })
    }

    fn peer_addr(&self) -> Result<Vec<u8>, Errno> {
        match &*self.state.lock() {
            State::Connected { peer, .. } => Ok(self.family.to_bytes(*peer)),
            _ => Err(Errno::ENOTCONN),
        }
    }

    fn shutdown(&self, how: Shutdown) -> Result<(), Errno> {
        let mut state = self.state.lock();
        let State::Connected {
            handle, read_shut, ..
        } = &mut *state
        else {
            return Err(Errno::ENOTCONN);
        };
        if how != Shutdown::Write {
            *read_shut = true;
        }
        if how != Shutdown::Read {
            let h = *handle;
            with(|net| net.t_close(h)); // FIN を送る
        }
        Ok(())
    }
}

impl File for InetSocket {
    fn stat(&self) -> Stat {
        Stat {
            kind: FileKind::Socket,
            mode: 0o777,
            ino: 0x6_1000,
            ..Default::default()
        }
    }

    fn read(&self, offset: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        self.read_with(offset, buf, false)
    }

    /// `nonblock` なら、データがないときに眠らず EAGAIN
    fn read_with(&self, _offset: u64, buf: &mut [u8], nonblock: bool) -> Result<usize, Errno> {
        let (h, read_shut) = self.connection()?;
        if read_shut || buf.is_empty() {
            return Ok(0);
        }
        wait(nonblock, |net| net.t_recv(h, buf))
    }

    fn write(&self, offset: u64, buf: &[u8]) -> Result<usize, Errno> {
        self.write_with(offset, buf, false)
    }

    /// `nonblock` なら、送り出す場所に入った分だけ書いて返す(1 バイトも入らなければ EAGAIN)
    fn write_with(&self, _offset: u64, buf: &[u8], nonblock: bool) -> Result<usize, Errno> {
        // つながっていない TCP に書くのは EPIPE(Linux と同じ。AF_UNIX は ENOTCONN)
        let (h, _) = self.connection().map_err(|_| Errno::EPIPE)?;
        let mut done = 0;
        wait(nonblock, |net| match net.t_send(h, &buf[done..]) {
            // 自分が shutdown した、相手が切った
            Err(e) => Some(if done > 0 { Ok(done) } else { Err(e) }),
            Ok(n) => {
                done += n;
                (done == buf.len() || (nonblock && done > 0)).then_some(Ok(done))
            }
        })
    }

    fn poll_readable(&self) -> bool {
        self.settle();
        if self.error.lock().is_some() {
            return true; // 失敗した connect(POLLERR の代わり)
        }
        match &*self.state.lock() {
            State::Connected {
                handle, read_shut, ..
            } => {
                let h = *handle;
                *read_shut || with(|net| net.t_readable(h))
            }
            State::Listening { pending, .. } => with(|net| match pending {
                Listen::Smol(p) => ready(net, p).is_some(),
                Listen::Own(l) => net.own.ready(*l),
            }),
            State::Idle { .. } | State::Connecting { .. } => false,
        }
    }

    /// つながった(か、つなぐのに失敗した)ら書ける。つなぎにいっている間は書けない
    fn poll_writable(&self) -> bool {
        self.settle();
        if self.error.lock().is_some() {
            return true;
        }
        !matches!(*self.state.lock(), State::Connecting { .. })
    }

    fn as_socket(&self) -> Option<&dyn Socket> {
        Some(self)
    }
}

impl Drop for InetSocket {
    fn drop(&mut self) {
        let state = core::mem::replace(self.state.get_mut(), State::Idle { local: None });
        let mut guard = NET.lock();
        let Some(net) = guard.as_mut() else {
            return;
        };
        match state {
            State::Idle { local } => {
                if let Some(l) = local {
                    net.ports.remove(&(Proto::Tcp, l.port));
                }
            }
            State::Listening { local, pending } => {
                match pending {
                    Listen::Smol(pending) => {
                        for h in pending {
                            net.remove(h);
                        }
                    }
                    Listen::Own(l) => net.own.unlisten(l),
                }
                net.ports.remove(&(Proto::Tcp, local.port));
            }
            State::Connected {
                handle,
                local,
                owns_port,
                ..
            } => {
                // FIN を送り、やりとりが終わるまで poll で面倒を見る
                net.t_release(handle);
                if owns_port {
                    net.ports.remove(&(Proto::Tcp, local.port));
                }
            }
            State::Connecting { handle, port, .. } => {
                net.t_release(handle);
                net.ports.remove(&(Proto::Tcp, port));
            }
        }
        net.poll();
    }
}

/// UDP のソケットの状態。smoltcp のソケットは、bind したとき(か、最初に送ったとき)に作る
#[derive(Default)]
struct UdpState {
    /// smoltcp のソケット(0.0.0.0 で bind したら、インターフェースごとに 1 つずつ)
    handles: Vec<H>,
    local: Option<IpEndpoint>,
    /// connect した相手(write の宛先)
    peer: Option<IpEndpoint>,
}

pub struct UdpSocket {
    family: Family,
    state: SpinLock<UdpState>,
    options: Options,
}

/// 受け取りで覚えておけるデータグラムの数と、中身の合計
const UDP_PACKETS: usize = 32;

impl UdpState {
    /// smoltcp のソケットを作って bind する。`ep` のポートが 0 なら自動で振る
    fn open(&mut self, net: &mut Net, mut ep: IpEndpoint) -> Result<(), Errno> {
        let ifaces = net.ifaces_for(ep.addr)?;
        if ep.port == 0 {
            ep.port = net.ephemeral(Proto::Udp)?;
        } else if !net.ports.insert((Proto::Udp, ep.port)) {
            return Err(Errno::EADDRINUSE);
        }
        let addr = (!ep.addr.is_unspecified()).then_some(ep.addr);
        for iface in ifaces {
            let mut s = udp::Socket::new(
                udp::PacketBuffer::new(
                    vec![udp::PacketMetadata::EMPTY; UDP_PACKETS],
                    vec![0; BUFFER],
                ),
                udp::PacketBuffer::new(
                    vec![udp::PacketMetadata::EMPTY; UDP_PACKETS],
                    vec![0; BUFFER],
                ),
            );
            s.bind(IpListenEndpoint {
                addr,
                port: ep.port,
            })
            .map_err(|_| Errno::EINVAL)?;
            let h = net.add(iface, s);
            self.handles.push(h);
        }
        self.local = Some(ep);
        Ok(())
    }

    /// bind していなければ、自動で bind する
    fn ensure_open(&mut self, net: &mut Net) -> Result<(), Errno> {
        if self.handles.is_empty() {
            self.open(net, unspecified())?;
        }
        Ok(())
    }

    /// `dest` に送るときに使うソケット
    fn handle_for(&self, net: &Net, dest: IpAddress) -> Result<H, Errno> {
        let iface = net.route(dest)?;
        self.handles
            .iter()
            .find(|h| h.iface == iface)
            .copied()
            .ok_or(Errno::ENETUNREACH)
    }
}

impl Socket for UdpSocket {
    fn sock_type(&self) -> u32 {
        SOCK_DGRAM
    }

    fn options(&self) -> &Options {
        &self.options
    }

    fn bind(&self, _ns: &mut dyn Namespace, raw: &[u8]) -> Result<(), Errno> {
        let ep = self.family.parse(raw)?;
        let mut state = self.state.lock();
        if !state.handles.is_empty() {
            return Err(Errno::EINVAL);
        }
        with(|net| state.open(net, ep))
    }

    fn listen(&self, _backlog: usize) -> Result<(), Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn accept(&self, _nonblock: bool) -> Result<(Arc<dyn File>, Vec<u8>), Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    /// UDP の connect は、宛先を覚えるだけ(パケットは送らない)
    fn connect(&self, _ns: &mut dyn Namespace, raw: &[u8], _nonblock: bool) -> Result<(), Errno> {
        let remote = self.family.parse(raw)?;
        let mut state = self.state.lock();
        with(|net| {
            net.route(remote.addr)?;
            state.ensure_open(net)
        })?;
        state.peer = Some(remote);
        Ok(())
    }

    fn local_addr(&self) -> Vec<u8> {
        self.family
            .to_bytes(self.state.lock().local.unwrap_or(unspecified()))
    }

    fn peer_addr(&self) -> Result<Vec<u8>, Errno> {
        let family = self.family;
        self.state
            .lock()
            .peer
            .map(|p| family.to_bytes(p))
            .ok_or(Errno::ENOTCONN)
    }

    fn shutdown(&self, _how: Shutdown) -> Result<(), Errno> {
        if self.state.lock().peer.is_none() {
            return Err(Errno::ENOTCONN);
        }
        Ok(())
    }

    fn send_to(&self, buf: &[u8], to: Option<&[u8]>, nonblock: bool) -> Result<usize, Errno> {
        let (h, dest) = {
            let mut state = self.state.lock();
            let dest = match to {
                Some(raw) => self.family.parse(raw)?,
                None => state.peer.ok_or(Errno::EDESTADDRREQ)?,
            };
            let h = with(|net| {
                state.ensure_open(net)?;
                state.handle_for(net, dest.addr)
            })?;
            (h, dest)
        };
        if buf.len() > BUFFER {
            return Err(Errno::EMSGSIZE);
        }
        wait(nonblock, |net| {
            let s = net.udp(h);
            match s.send_slice(buf, dest) {
                Ok(()) => Some(Ok(buf.len())),
                Err(udp::SendError::BufferFull) => None,
                Err(udp::SendError::Unaddressable) => Some(Err(Errno::ENETUNREACH)),
            }
        })
    }

    fn recv_from(&self, buf: &mut [u8], nonblock: bool) -> Result<(usize, Vec<u8>), Errno> {
        let handles = {
            let mut state = self.state.lock();
            with(|net| state.ensure_open(net))?;
            state.handles.clone()
        };
        wait(nonblock, |net| {
            let h = *handles.iter().find(|&&h| net.udp(h).can_recv())?;
            let (data, meta) = net.udp(h).recv().ok()?;
            // バッファより長いデータグラムは切る(残りは捨てる。Linux と同じ)
            let n = data.len().min(buf.len());
            buf[..n].copy_from_slice(&data[..n]);
            Some(Ok((n, self.family.to_bytes(meta.endpoint))))
        })
    }

    fn peek_from(&self, buf: &mut [u8], nonblock: bool) -> Result<(usize, Vec<u8>), Errno> {
        let handles = {
            let mut state = self.state.lock();
            with(|net| state.ensure_open(net))?;
            state.handles.clone()
        };
        wait(nonblock, |net| {
            let h = *handles.iter().find(|&&h| net.udp(h).can_recv())?;
            let (data, meta) = net.udp(h).peek().ok()?;
            let n = data.len().min(buf.len());
            buf[..n].copy_from_slice(&data[..n]);
            Some(Ok((n, self.family.to_bytes(meta.endpoint))))
        })
    }
}

impl File for UdpSocket {
    fn stat(&self) -> Stat {
        Stat {
            kind: FileKind::Socket,
            mode: 0o777,
            ino: 0x6_2000,
            ..Default::default()
        }
    }

    fn read(&self, _offset: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        Ok(self.recv_from(buf, false)?.0)
    }

    fn write(&self, _offset: u64, buf: &[u8]) -> Result<usize, Errno> {
        self.send_to(buf, None, false)
    }

    fn poll_readable(&self) -> bool {
        let handles = self.state.lock().handles.clone();
        !handles.is_empty() && with(|net| handles.iter().any(|&h| net.udp(h).can_recv()))
    }

    fn as_socket(&self) -> Option<&dyn Socket> {
        Some(self)
    }
}

impl Drop for UdpSocket {
    fn drop(&mut self) {
        let state = core::mem::take(self.state.get_mut());
        let Some(local) = state.local else {
            return;
        };
        if let Some(net) = NET.lock().as_mut() {
            for h in state.handles {
                net.remove(h);
            }
            net.ports.remove(&(Proto::Udp, local.port));
        }
    }
}
