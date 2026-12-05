//! イベントトレース:カーネルの出来事を、時刻の順にリングバッファへ残す。
//!
//! `echo syscall sched > /proc/pios/trace` で種類を選んで始め(前の記録は消す)、
//! `cat /proc/pios/trace` で読む。`echo off > /proc/pios/trace` で止める(記録は残る)。
//! 止まっている間の記録の呼び出しは、アトミックな数を 1 つ読むだけで帰る。
//! バッファはヒープでなく静的な領域にあり、いっぱいになったら古いものから上書きする。
//!
//! `trace` feature を外すと、バッファも `/proc/pios/trace` もなくなり、記録の呼び出しは
//! 何もしない(`enabled` がいつも false なので、コンパイラが呼び出しごと消す)。

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use core::sync::atomic::{AtomicU32, Ordering};
use hal::net::LinkType;

/// 種類(カテゴリ)のビット
pub const SYSCALL: u32 = 1 << 0;
pub const SCHED: u32 = 1 << 1;
pub const IRQ: u32 = 1 << 2;
pub const FAULT: u32 = 1 << 3;
pub const DISK: u32 = 1 << 4;
pub const VFS: u32 = 1 << 5;
pub const NET: u32 = 1 << 6;
pub const ALL: u32 = SYSCALL | SCHED | IRQ | FAULT | DISK | VFS | NET;

const NAMES: [(u32, &str); 7] = [
    (SYSCALL, "syscall"),
    (SCHED, "sched"),
    (IRQ, "irq"),
    (FAULT, "fault"),
    (DISK, "disk"),
    (VFS, "vfs"),
    (NET, "net"),
];

/// 出来事の種類。a, b, c の意味は種類ごとに違う
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// システムコール:a = 番号、b = 戻り値、c = かかったナノ秒、arg = 第 1 引数(多くは fd)
    Syscall,
    /// タスクの切り替え:a = 次のタスク
    Switch,
    /// 割り込み:a = 番号
    Irq,
    /// 触ったら用意するページ:a = アドレス、c = ナノ秒
    PageFault,
    /// コピーオンライト:a = アドレス、c = ナノ秒
    CowFault,
    /// ディスクの読み込み:a = セクタの番号、b = セクタ数、c = ナノ秒
    DiskRead,
    /// ディスクの書き込み:a, b, c は読み込みと同じ
    DiskWrite,
    /// VFS が名前を 1 つ探した:a = 下位 3 ビットが結果(`LOOKUP_*`)、残りがナノ秒。
    /// b と c = パスの末尾 16 バイト
    Lookup,
    /// フレームを受け取った:a = インターフェースの番号、b = 長さ、c = 種類(`frame_protocols`)
    NetRx,
    /// フレームを送った:a, b, c は受け取りと同じ
    NetTx,
}

/// トレースポイントの説明(docs/generated/tracepoints.md の元)
pub struct Tracepoint {
    /// `echo <これ> > /proc/pios/trace` で選ぶ種類
    pub category: &'static str,
    /// 記録の行に出る名前
    pub event: &'static str,
    /// 行に出るもの
    pub fields: &'static str,
    /// 置いた場所
    pub at: &'static str,
}

/// すべてのトレースポイント(`Kind::ALL` と同じ順。テストで突き合わせる)
pub const TRACEPOINTS: [Tracepoint; 10] = [
    Tracepoint {
        category: "syscall",
        event: "syscall",
        fields: "名前(第 1 引数) = 戻り値、かかった時間",
        at: "`syscall::dispatch`(システムコールの入口)",
    },
    Tracepoint {
        category: "sched",
        event: "switch",
        fields: "次のタスク",
        at: "`sched::schedule`",
    },
    Tracepoint {
        category: "irq",
        event: "irq",
        fields: "割り込みの番号",
        at: "`IrqTable::dispatch`",
    },
    Tracepoint {
        category: "fault",
        event: "page_fault",
        fields: "アドレス、時間",
        at: "`UserMemory::page_fault`(触ったら用意するページ)",
    },
    Tracepoint {
        category: "fault",
        event: "cow_fault",
        fields: "アドレス、時間",
        at: "`UserMemory::write_fault`(コピーオンライト)",
    },
    Tracepoint {
        category: "disk",
        event: "disk_read",
        fields: "セクタ、数、時間",
        at: "`CountingDevice`(ブロックキャッシュの下)",
    },
    Tracepoint {
        category: "disk",
        event: "disk_write",
        fields: "セクタ、数、時間",
        at: "`CountingDevice`(ブロックキャッシュの下)",
    },
    Tracepoint {
        category: "vfs",
        event: "lookup",
        fields: "パスの末尾 16 バイト、hit / miss / miss ENOENT、時間",
        at: "`Vfs::child`(名前を 1 つ探す)",
    },
    Tracepoint {
        category: "net",
        event: "net_rx",
        fields: "インターフェース、長さ、ARP / IPv4 / IPv6 と ICMP / TCP / UDP",
        at: "`DevAdapter::receive`(smoltcp とデバイスの間)",
    },
    Tracepoint {
        category: "net",
        event: "net_tx",
        fields: "インターフェース、長さ、ARP / IPv4 / IPv6 と ICMP / TCP / UDP",
        at: "`TxToken::consume`(smoltcp とデバイスの間)",
    },
];

/// 名前を探した結果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lookup {
    /// dentry キャッシュにあった(ファイルシステムに聞かずに済んだ)
    Hit,
    /// キャッシュになく、ファイルシステムに聞いた。`found` は見つかったか
    Miss { found: bool },
}

const LOOKUP_MISS: u64 = 1;
const LOOKUP_FOUND: u64 = 2;
/// パスが 16 バイトより長く、先頭を切った
const LOOKUP_CUT: u64 = 4;

/// フレームの向き
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Rx,
    Tx,
}

/// パスの末尾 16 バイトを 2 つの数に詰める(短ければ 0 で埋める。パスに 0 のバイトは無い)
fn pack_path(path: &str) -> (u64, u64, bool) {
    let bytes = path.as_bytes();
    let tail = &bytes[bytes.len().saturating_sub(16)..];
    let mut raw = [0u8; 16];
    raw[..tail.len()].copy_from_slice(tail);
    let (lo, hi) = raw.split_at(8);
    (
        u64::from_le_bytes(lo.try_into().unwrap()),
        u64::from_le_bytes(hi.try_into().unwrap()),
        bytes.len() > 16,
    )
}

fn unpack_path(b: u64, c: u64, out: &mut String) {
    let mut raw = [0u8; 16];
    raw[..8].copy_from_slice(&b.to_le_bytes());
    raw[8..].copy_from_slice(&c.to_le_bytes());
    let end = raw.iter().position(|&x| x == 0).unwrap_or(16);
    // 切ったところが文字の途中なら、その文字の残りは飛ばす
    let start = raw[..end].iter().take_while(|&&x| x & 0xC0 == 0x80).count();
    *out += core::str::from_utf8(&raw[start..end]).unwrap_or("?");
}

/// 名前を探した記録
pub fn lookup(t: u64, tid: u32, path: &str, result: Lookup, ns: u64) -> Entry {
    let (b, c, cut) = pack_path(path);
    let flags = match result {
        Lookup::Hit => 0,
        Lookup::Miss { found: false } => LOOKUP_MISS,
        Lookup::Miss { found: true } => LOOKUP_MISS | LOOKUP_FOUND,
    } | if cut { LOOKUP_CUT } else { 0 };
    Entry::new(t, tid, Kind::Lookup, flags | ns << 3, b, c)
}

/// フレームの中の、リンク層の次の種類(EtherType)と IP の次の種類を `EtherType << 8 | IP` にする
pub fn frame_protocols(link: LinkType, frame: &[u8]) -> u64 {
    let (ether, ip) = match link {
        LinkType::Ethernet if frame.len() >= 14 => {
            (u16::from_be_bytes([frame[12], frame[13]]), &frame[14..])
        }
        LinkType::Ip => match frame.first().map(|b| b >> 4) {
            Some(4) => (0x0800, frame),
            Some(6) => (0x86dd, frame),
            _ => (0, frame),
        },
        _ => (0, frame),
    };
    let proto = match ether {
        0x0800 => ip.get(9).copied().unwrap_or(0),
        0x86dd => ip.get(6).copied().unwrap_or(0),
        _ => 0,
    };
    (ether as u64) << 8 | proto as u64
}

/// フレームの記録
pub fn frame(t: u64, tid: u32, ifindex: u32, dir: Dir, link: LinkType, bytes: &[u8]) -> Entry {
    let kind = match dir {
        Dir::Rx => Kind::NetRx,
        Dir::Tx => Kind::NetTx,
    };
    let protocols = frame_protocols(link, bytes);
    Entry::new(t, tid, kind, ifindex as u64, bytes.len() as u64, protocols)
}

fn write_protocols(protocols: u64, out: &mut String) {
    let ether = match protocols >> 8 {
        0x0800 => "ipv4",
        0x86dd => "ipv6",
        0x0806 => "arp",
        _ => {
            let _ = write!(out, "ether {:#06x}", protocols >> 8);
            return;
        }
    };
    *out += ether;
    if ether == "arp" {
        return;
    }
    let _ = match protocols & 0xff {
        1 => write!(out, "/icmp"),
        6 => write!(out, "/tcp"),
        17 => write!(out, "/udp"),
        58 => write!(out, "/icmpv6"),
        n => write!(out, "/{n}"),
    };
}

impl Kind {
    /// すべての種類(`TRACEPOINTS` と同じ順)
    pub const ALL: [Kind; 10] = [
        Kind::Syscall,
        Kind::Switch,
        Kind::Irq,
        Kind::PageFault,
        Kind::CowFault,
        Kind::DiskRead,
        Kind::DiskWrite,
        Kind::Lookup,
        Kind::NetRx,
        Kind::NetTx,
    ];

    fn category(self) -> u32 {
        match self {
            Kind::Syscall => SYSCALL,
            Kind::Switch => SCHED,
            Kind::Irq => IRQ,
            Kind::PageFault | Kind::CowFault => FAULT,
            Kind::DiskRead | Kind::DiskWrite => DISK,
            Kind::Lookup => VFS,
            Kind::NetRx | Kind::NetTx => NET,
        }
    }
}

/// 1 つの記録
#[derive(Debug, Clone, Copy)]
pub struct Entry {
    /// 起動からのナノ秒
    t: u64,
    /// どのタスクで起きたか
    tid: u32,
    kind: Kind,
    a: u64,
    b: u64,
    c: u64,
    /// システムコールの第 1 引数
    arg: u64,
}

impl Entry {
    const EMPTY: Entry = Entry::new(0, 0, Kind::Irq, 0, 0, 0);

    pub const fn new(t: u64, tid: u32, kind: Kind, a: u64, b: u64, c: u64) -> Self {
        Self {
            t,
            tid,
            kind,
            a,
            b,
            c,
            arg: 0,
        }
    }

    pub const fn with_arg(self, arg: u64) -> Self {
        Self { arg, ..self }
    }

    fn write(&self, out: &mut String, name_of: &impl Fn(u64) -> Option<&'static str>) {
        let us = |ns: u64| ns / 1_000;
        let _ = write!(
            out,
            "{}.{:06} {} ",
            self.t / 1_000_000_000,
            self.t % 1_000_000_000 / 1_000,
            self.tid
        );
        let _ = match self.kind {
            Kind::Syscall => {
                let _ = match name_of(self.a) {
                    Some(n) => write!(out, "syscall {n}({:#x})", self.arg),
                    None => write!(out, "syscall {}({:#x})", self.a, self.arg),
                };
                writeln!(out, " = {} ({}us)", self.b as i64, us(self.c))
            }
            Kind::Switch => writeln!(out, "switch -> {}", self.a),
            Kind::Irq => writeln!(out, "irq {}", self.a),
            Kind::PageFault => writeln!(out, "page_fault {:#x} ({}us)", self.a, us(self.c)),
            Kind::CowFault => writeln!(out, "cow_fault {:#x} ({}us)", self.a, us(self.c)),
            Kind::DiskRead => writeln!(
                out,
                "disk_read lba {} x{} ({}us)",
                self.a,
                self.b,
                us(self.c)
            ),
            Kind::DiskWrite => writeln!(
                out,
                "disk_write lba {} x{} ({}us)",
                self.a,
                self.b,
                us(self.c)
            ),
            Kind::Lookup => {
                *out += "lookup ";
                if self.a & LOOKUP_CUT != 0 {
                    *out += "…";
                }
                unpack_path(self.b, self.c, out);
                match (self.a & LOOKUP_MISS != 0, self.a & LOOKUP_FOUND != 0) {
                    (false, _) => writeln!(out, " hit"),
                    (true, true) => writeln!(out, " miss ({}us)", us(self.a >> 3)),
                    (true, false) => writeln!(out, " miss ENOENT ({}us)", us(self.a >> 3)),
                }
            }
            Kind::NetRx | Kind::NetTx => {
                let dir = if self.kind == Kind::NetRx { "rx" } else { "tx" };
                let _ = write!(out, "net_{dir} if{} {} bytes ", self.a, self.b);
                write_protocols(self.c, out);
                writeln!(out)
            }
        };
    }
}

/// `N` 個の記録を持つリングバッファ
pub struct Ring<const N: usize> {
    entries: [Entry; N],
    /// これまでに入れた数(次に書く場所は pushed % N)
    pushed: u64,
    /// 記録する種類
    categories: u32,
}

impl<const N: usize> Ring<N> {
    pub const fn new() -> Self {
        Self {
            entries: [Entry::EMPTY; N],
            pushed: 0,
            categories: 0,
        }
    }

    /// 前の記録を消して、`categories` の記録を始める(0 なら止める)
    pub fn start(&mut self, categories: u32) {
        self.pushed = 0;
        self.categories = categories;
    }

    pub fn push(&mut self, e: Entry) {
        if self.categories & e.kind.category() == 0 {
            return;
        }
        self.entries[(self.pushed % N as u64) as usize] = e;
        self.pushed += 1;
    }

    /// 古い順に並べた記録と、上書きで失った数
    fn snapshot(&self) -> (Vec<Entry>, u64) {
        let n = (self.pushed as usize).min(N);
        let first = self.pushed - n as u64;
        let v = (first..self.pushed)
            .map(|i| self.entries[(i % N as u64) as usize])
            .collect();
        (v, first)
    }

    pub fn render(&self, name_of: impl Fn(u64) -> Option<&'static str>) -> String {
        let (entries, lost) = self.snapshot();
        render(self.categories, &entries, lost, name_of)
    }
}

impl<const N: usize> Default for Ring<N> {
    fn default() -> Self {
        Self::new()
    }
}

fn render(
    categories: u32,
    entries: &[Entry],
    lost: u64,
    name_of: impl Fn(u64) -> Option<&'static str>,
) -> String {
    let mut out = String::from("# categories:");
    if categories == 0 {
        out += " (off)";
    }
    for (bit, name) in NAMES {
        if categories & bit != 0 {
            out.push(' ');
            out += name;
        }
    }
    out.push('\n');
    if lost > 0 {
        let _ = writeln!(out, "# lost {lost}");
    }
    out += "# time_s tid event\n";
    for e in entries {
        e.write(&mut out, &name_of);
    }
    out
}

/// "syscall sched" のような単語の並びを、種類のビットにする。"off" と "0" は止める
pub fn parse_categories(text: &str) -> Result<u32, crate::Errno> {
    let mut bits = 0;
    for word in text.split_whitespace() {
        bits |= match word {
            "all" => ALL,
            "off" | "0" => 0,
            w => NAMES
                .iter()
                .find(|(_, n)| *n == w)
                .map(|(b, _)| *b)
                .ok_or(crate::Errno::EINVAL)?,
        };
    }
    Ok(bits)
}

/// 記録の数(1 つ 56 バイトで 112KB)
#[cfg(feature = "trace")]
const CAPACITY: usize = 2048;

#[cfg(feature = "trace")]
static RING: crate::sync::SpinLock<Ring<CAPACITY>> = crate::sync::SpinLock::new(Ring::new());
/// RING の categories の写し(止まっているときにロックを取らないため)
static ENABLED: AtomicU32 = AtomicU32::new(0);

/// `kind` の種類を記録しているか
pub fn enabled(kind: Kind) -> bool {
    cfg!(feature = "trace") && ENABLED.load(Ordering::Relaxed) & kind.category() != 0
}

/// 今のタスクの出来事として記録する(スケジューラのロックを持っているときは `record_as`)
pub fn record(kind: Kind, a: u64, b: u64, c: u64) {
    if enabled(kind) {
        record_as(crate::sched::current(), kind, a, b, c);
    }
}

/// タスク `tid` の出来事として記録する
pub fn record_as(tid: u32, kind: Kind, a: u64, b: u64, c: u64) {
    if enabled(kind) {
        push(Entry::new(crate::time::now_ns(), tid, kind, a, b, c));
    }
}

/// システムコール `nr`(第 1 引数 `arg`)が `ret` を返すまでに `ns` かかった
pub fn record_syscall(tid: u32, nr: u64, arg: u64, ret: u64, ns: u64) {
    if enabled(Kind::Syscall) {
        let e = Entry::new(crate::time::now_ns(), tid, Kind::Syscall, nr, ret, ns);
        push(e.with_arg(arg));
    }
}

/// VFS が名前 `path` を探した(`ns` はファイルシステムに聞いた時間)
pub fn record_lookup(path: &str, result: Lookup, ns: u64) {
    if enabled(Kind::Lookup) {
        push(lookup(
            crate::time::now_ns(),
            crate::sched::current(),
            path,
            result,
            ns,
        ));
    }
}

/// インターフェース `ifindex` でフレームを送った・受け取った
pub fn record_frame(ifindex: u32, dir: Dir, link: LinkType, bytes: &[u8]) {
    if enabled(Kind::NetRx) {
        let e = frame(
            crate::time::now_ns(),
            crate::sched::current(),
            ifindex,
            dir,
            link,
            bytes,
        );
        push(e);
    }
}

fn push(e: Entry) {
    // 割り込みの中からも書くので、割り込みを止めてロックする
    #[cfg(feature = "trace")]
    RING.lock_irqsave().push(e);
    #[cfg(not(feature = "trace"))]
    let _ = e;
}

/// 前の記録を消して `categories` を記録し始める(0 なら止める。記録は読める)
#[cfg(feature = "trace")]
pub fn start(categories: u32) {
    let mut ring = RING.lock_irqsave();
    if categories == 0 {
        ring.categories = 0;
    } else {
        ring.start(categories);
    }
    ENABLED.store(categories, Ordering::Relaxed);
}

/// /proc/pios/trace の中身
#[cfg(feature = "trace")]
pub fn render_all() -> String {
    // ロックの中では写すだけにして、文字にするのは外で(割り込みを長く止めない)
    let (entries, lost, categories) = {
        let ring = RING.lock_irqsave();
        let (e, l) = ring.snapshot();
        (e, l, ring.categories)
    };
    render(categories, &entries, lost, |nr| {
        crate::syscall::lookup(nr).map(|s| s.name)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ring() -> Ring<4> {
        Ring::new()
    }

    #[test]
    fn only_enabled_categories_are_recorded() {
        let mut r = ring();
        r.push(Entry::new(1_000, 7, Kind::Irq, 30, 0, 0)); // まだ何も選んでいない:捨てる
        r.start(SCHED | IRQ);
        r.push(Entry::new(2_000, 7, Kind::Irq, 30, 0, 0));
        r.push(Entry::new(3_000, 7, Kind::Syscall, 63, 5, 1_500)); // 選んでいない
        r.push(Entry::new(4_000, 7, Kind::Switch, 9, 0, 0));
        let lines = r.render(|_| None);
        assert_eq!(
            lines,
            "# categories: sched irq\n\
             # time_s tid event\n\
             0.000002 7 irq 30\n\
             0.000004 7 switch -> 9\n"
        );
    }

    #[test]
    fn a_full_ring_overwrites_the_oldest_and_counts_the_lost() {
        let mut r = ring();
        r.start(IRQ);
        for i in 0..6 {
            r.push(Entry::new(i * 1_000_000, 1, Kind::Irq, i, 0, 0));
        }
        let text = r.render(|_| None);
        assert!(text.contains("# lost 2\n"), "{text}");
        assert!(!text.contains(" irq 1\n"), "古い 0 と 1 は消えた:{text}");
        assert!(
            text.ends_with(
                "0.002000 1 irq 2\n0.003000 1 irq 3\n0.004000 1 irq 4\n0.005000 1 irq 5\n"
            ),
            "{text}"
        );
    }

    #[test]
    fn each_kind_has_a_readable_line() {
        let mut r = ring();
        r.start(ALL);
        r.push(Entry::new(0, 3, Kind::Syscall, 56, (-2i64) as u64, 12_000).with_arg(0x17));
        r.push(Entry::new(0, 3, Kind::PageFault, 0x4000_1000, 0, 2_000));
        r.push(Entry::new(0, 3, Kind::CowFault, 0x4000_2000, 0, 3_000));
        r.push(Entry::new(0, 3, Kind::DiskRead, 100, 8, 250_000));
        let text = r.render(|nr| (nr == 56).then_some("openat"));
        assert!(
            text.contains("0.000000 3 syscall openat(0x17) = -2 (12us)\n"),
            "{text}"
        );
        assert!(text.contains("3 page_fault 0x40001000 (2us)\n"), "{text}");
        assert!(text.contains("3 cow_fault 0x40002000 (3us)\n"), "{text}");
        assert!(text.contains("3 disk_read lba 100 x8 (250us)\n"), "{text}");
    }

    #[test]
    fn a_lookup_keeps_the_end_of_the_path() {
        // パスは記録の b と c に、末尾の 16 バイトを詰めて入れる(長ければ先頭を … にする)
        let mut r = ring();
        r.start(VFS);
        r.push(lookup(0, 3, "/bin/sh", Lookup::Hit, 0));
        r.push(lookup(
            0,
            3,
            "/usr/lib/python3.15/os.py",
            Lookup::Miss { found: true },
            42_000,
        ));
        r.push(lookup(0, 3, "/nope", Lookup::Miss { found: false }, 7_000));
        let text = r.render(|_| None);
        assert!(text.contains("3 lookup /bin/sh hit\n"), "{text}");
        assert!(
            text.contains("3 lookup …python3.15/os.py miss (42us)\n"),
            "{text}"
        );
        assert!(
            text.contains("3 lookup /nope miss ENOENT (7us)\n"),
            "{text}"
        );
    }

    #[test]
    fn a_frame_shows_its_interface_length_and_protocols() {
        let mut r = ring();
        r.start(NET);
        let mut tcp = [0u8; 54];
        tcp[12..14].copy_from_slice(&[0x08, 0x00]); // IPv4
        tcp[14 + 9] = 6; // TCP
        r.push(frame(0, 2, 1, Dir::Rx, LinkType::Ethernet, &tcp));
        let mut arp = [0u8; 42];
        arp[12..14].copy_from_slice(&[0x08, 0x06]);
        r.push(frame(0, 2, 1, Dir::Tx, LinkType::Ethernet, &arp));
        let mut ping = [0u8; 84];
        ping[0] = 0x45; // IP のリンク(ループバック):先頭が IP のヘッダ
        ping[9] = 1;
        r.push(frame(0, 2, 0, Dir::Tx, LinkType::Ip, &ping));
        let text = r.render(|_| None);
        assert!(text.contains("2 net_rx if1 54 bytes ipv4/tcp\n"), "{text}");
        assert!(text.contains("2 net_tx if1 42 bytes arp\n"), "{text}");
        assert!(text.contains("2 net_tx if0 84 bytes ipv4/icmp\n"), "{text}");
    }

    #[test]
    fn every_kind_is_listed_once_in_the_tracepoint_table() {
        // docs/generated/tracepoints.md の元。出来事の名前は、記録の行に出る名前と同じ
        assert_eq!(TRACEPOINTS.len(), Kind::ALL.len());
        for (kind, tp) in Kind::ALL.iter().zip(TRACEPOINTS) {
            let mut r = ring();
            r.start(ALL);
            r.push(Entry::new(0, 1, *kind, 0, 0, 0));
            let text = r.render(|_| None);
            let line = text.lines().last().unwrap();
            let event = line.split(' ').nth(2).unwrap();
            assert_eq!(event, tp.event, "{line}");
            let category = NAMES.iter().find(|(b, _)| *b == kind.category()).unwrap().1;
            assert_eq!(category, tp.category, "{}", tp.event);
        }
    }

    #[test]
    fn categories_are_parsed_from_words() {
        assert_eq!(parse_categories("syscall sched\n"), Ok(SYSCALL | SCHED));
        assert_eq!(parse_categories("all"), Ok(ALL));
        assert_eq!(parse_categories("vfs net"), Ok(VFS | NET));
        assert_eq!(parse_categories("off"), Ok(0));
        assert_eq!(parse_categories("0"), Ok(0));
        assert_eq!(parse_categories("bogus"), Err(crate::Errno::EINVAL));
    }

    #[test]
    fn starting_again_clears_the_old_records() {
        let mut r = ring();
        r.start(IRQ);
        r.push(Entry::new(0, 1, Kind::Irq, 5, 0, 0));
        r.start(IRQ);
        assert!(!r.render(|_| None).contains("irq 5"));
    }
}
