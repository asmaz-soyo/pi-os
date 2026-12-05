//! デバイスツリー(FDT、DTB)を読む。
//!
//! デバイスツリーは「このボードには、どのデバイスが、どのアドレスと割り込みで付いているか」を
//! 書いた木。ブートローダ(QEMU、Pi のファームウェア)がメモリに置き、その場所を x0 に入れて
//! カーネルに渡す。カーネルはそれを読めば、アドレスを決め打ちにしなくてよい。
//!
//! 形式(すべてビッグエンディアン):
//!
//! ```text
//! ヘッダ(40 バイト):マジック 0xd00dfeed、全体の大きさ、構造ブロックと文字列ブロックの位置…
//! メモリ予約表
//! 構造ブロック:トークンの列
//!   BEGIN_NODE(1) 名前\0 (4 バイト境界まで詰め物)
//!   PROP(3) 値の長さ 名前の位置(文字列ブロックの中) 値 (詰め物)
//!   NOP(4)
//!   END_NODE(2)
//!   END(9)
//! 文字列ブロック:プロパティの名前を \0 で区切って並べたもの
//! ```
//!
//! ノードの `reg`(アドレスと大きさの組)は、**親** の `#address-cells` と `#size-cells`
//! (32 ビットの数がいくつで 1 つの値か)で読む。
//!
//! ヒープを使わない(メモリの大きさを知るために、ヒープを作る前に読むため)。
#![no_std]

const MAGIC: u32 = 0xd00d_feed;
const HEADER_LEN: usize = 40;
const BEGIN_NODE: u32 = 1;
const END_NODE: u32 = 2;
const PROP: u32 = 3;
const NOP: u32 = 4;
/// これより深い木は読まない(親の cells を覚えておく場所の数)
const MAX_DEPTH: usize = 16;
/// `#address-cells` と `#size-cells` が書いていないときの値(仕様の既定値)
const DEFAULT_CELLS: Cells = Cells { addr: 2, size: 1 };

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// 先頭が 0xd00dfeed でない(DTB でない)
    BadMagic,
    /// ヘッダが言う大きさより短い
    Truncated,
}

fn be32(d: &[u8], off: usize) -> Option<u32> {
    let b = d.get(off..off.checked_add(4)?)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

/// 読んだ DTB
#[derive(Clone, Copy)]
pub struct Fdt<'a> {
    data: &'a [u8],
    structs: &'a [u8],
    strings: &'a [u8],
}

impl<'a> Fdt<'a> {
    pub fn new(data: &'a [u8]) -> Result<Self, Error> {
        if data.len() < HEADER_LEN {
            return Err(Error::Truncated);
        }
        let word = |i: usize| be32(data, i * 4).unwrap_or(0) as usize;
        if word(0) as u32 != MAGIC {
            return Err(Error::BadMagic);
        }
        let total = word(1);
        let data = data.get(..total).ok_or(Error::Truncated)?;
        let block = |off: usize, len: usize| data.get(off..off.checked_add(len)?);
        let structs = block(word(2), word(9)).ok_or(Error::Truncated)?;
        let strings = block(word(3), word(8)).ok_or(Error::Truncated)?;
        Ok(Self {
            data,
            structs,
            strings,
        })
    }

    /// 場所しか分からない DTB(起動時の x0)を読む。大きさはヘッダの totalsize から
    ///
    /// # Safety
    /// `p` から、ヘッダの言う大きさだけ読めること(マジックが違えば 8 バイトしか読まない)
    pub unsafe fn from_ptr(p: *const u8) -> Result<Self, Error> {
        // SAFETY: 呼ぶ側が、少なくともヘッダの先頭は読めることを保証する
        let head = unsafe { core::slice::from_raw_parts(p, 8) };
        if be32(head, 0) != Some(MAGIC) {
            return Err(Error::BadMagic);
        }
        let total = be32(head, 4).unwrap_or(0) as usize;
        // SAFETY: 同上。マジックが合ったので、totalsize まで DTB が続いている
        Self::new(unsafe { core::slice::from_raw_parts(p, total) })
    }

    /// 全体の大きさ(バイト)
    pub fn size(&self) -> usize {
        self.data.len()
    }

    pub fn as_bytes(&self) -> &'a [u8] {
        self.data
    }

    /// すべてのノードを、木の上から順に(親 → 子 → 孫 → 次の子)
    pub fn nodes(&self) -> Nodes<'a> {
        Nodes {
            fdt: *self,
            off: 0,
            depth: 0,
            cells: [DEFAULT_CELLS; MAX_DEPTH],
        }
    }

    /// パス(`/soc/gpio@3f200000`)のノード。`@` から後ろは省いてもよい(`/memory`)
    pub fn find_path(&self, path: &str) -> Option<Node<'a>> {
        let mut parts = [""; MAX_DEPTH];
        let mut k = 0;
        for p in path.split('/').filter(|p| !p.is_empty()) {
            *parts.get_mut(k)? = p;
            k += 1;
        }
        // matched:根から何段目まで、パスと合ったノードの中にいるか
        let mut matched = 0;
        for node in self.nodes() {
            if node.depth == 0 {
                if k == 0 {
                    return Some(node);
                }
                continue;
            }
            let level = node.depth - 1;
            if level < matched {
                matched = level; // 合っていたノードの外に出た
            }
            if level == matched && node.name_matches(parts[level]) {
                matched += 1;
                if matched == k {
                    return Some(node);
                }
            }
        }
        None
    }

    /// `compatible` に `c` を含むノード(ドライバを探すときの決まった方法)
    pub fn compatible<'s>(&self, c: &'s str) -> impl Iterator<Item = Node<'a>> + 's
    where
        'a: 's,
    {
        self.nodes().filter(move |n| n.is_compatible(c))
    }

    /// RAM の範囲(`device_type = "memory"` のノードの `reg`)
    pub fn memory(&self) -> impl Iterator<Item = (u64, u64)> + use<'a> {
        self.nodes()
            .filter(|n| n.property_str("device_type") == Some("memory"))
            .flat_map(|n| n.reg())
    }

    /// 文字列ブロックの `off` からの名前
    fn string(&self, off: usize) -> &'a str {
        let rest = self.strings.get(off..).unwrap_or(&[]);
        let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
        core::str::from_utf8(&rest[..end]).unwrap_or("")
    }
}

/// 32 ビットの数がいくつで、アドレスと大きさの 1 つになるか
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cells {
    addr: u32,
    size: u32,
}

/// 木の 1 つのノード
#[derive(Clone, Copy)]
pub struct Node<'a> {
    fdt: Fdt<'a>,
    name: &'a str,
    /// 構造ブロックの中の、プロパティが始まる所
    props: usize,
    /// 根が 0
    depth: usize,
    /// `reg` の読み方(親の #address-cells、#size-cells)
    reg_cells: Cells,
}

impl<'a> Node<'a> {
    /// 名前(`pl011@9000000`)。根は空
    pub fn name(&self) -> &'a str {
        self.name
    }

    fn name_matches(&self, part: &str) -> bool {
        self.name == part || (!part.contains('@') && self.name.split('@').next() == Some(part))
    }

    /// プロパティの (名前, 値)
    pub fn properties(&self) -> Props<'a> {
        Props {
            fdt: self.fdt,
            off: self.props,
        }
    }

    pub fn property(&self, name: &str) -> Option<&'a [u8]> {
        self.properties().find(|(n, _)| *n == name).map(|(_, v)| v)
    }

    /// 文字列のプロパティ(終わりの \0 を除く)
    pub fn property_str(&self, name: &str) -> Option<&'a str> {
        let v = self.property(name)?;
        core::str::from_utf8(v.strip_suffix(&[0]).unwrap_or(v)).ok()
    }

    /// 32 ビットの数の並びのプロパティ
    pub fn cells(&self, name: &str) -> Option<impl Iterator<Item = u32> + use<'a>> {
        let v = self.property(name)?;
        Some(v.as_chunks::<4>().0.iter().map(|c| u32::from_be_bytes(*c)))
    }

    fn cell(&self, name: &str) -> Option<u32> {
        self.cells(name)?.next()
    }

    /// `compatible` の文字列(具体的なものから一般的なものへの順)
    pub fn compatible(&self) -> impl Iterator<Item = &'a str> + use<'a> {
        self.property("compatible")
            .unwrap_or(&[])
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .filter_map(|s| core::str::from_utf8(s).ok())
    }

    pub fn is_compatible(&self, c: &str) -> bool {
        self.compatible().any(|x| x == c)
    }

    /// `reg` の (アドレス, 大きさ) の組
    pub fn reg(&self) -> impl Iterator<Item = (u64, u64)> + use<'a> {
        let a = self.reg_cells.addr as usize * 4;
        let s = self.reg_cells.size as usize * 4;
        let v = self.property("reg").unwrap_or(&[]);
        let read = |b: &[u8]| {
            b.as_chunks::<4>()
                .0
                .iter()
                .fold(0u64, |acc, c| (acc << 32) | u32::from_be_bytes(*c) as u64)
        };
        v.chunks_exact((a + s).max(1))
            .map(move |c| (read(&c[..a]), read(&c[a..])))
    }

    /// 子の `reg` の読み方
    fn child_cells(&self) -> Cells {
        Cells {
            addr: self.cell("#address-cells").unwrap_or(DEFAULT_CELLS.addr),
            size: self.cell("#size-cells").unwrap_or(DEFAULT_CELLS.size),
        }
    }
}

/// ノードのプロパティを順に
pub struct Props<'a> {
    fdt: Fdt<'a>,
    off: usize,
}

impl<'a> Iterator for Props<'a> {
    type Item = (&'a str, &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        let s = self.fdt.structs;
        loop {
            match be32(s, self.off)? {
                NOP => self.off += 4,
                PROP => {
                    let len = be32(s, self.off + 4)? as usize;
                    let name = self.fdt.string(be32(s, self.off + 8)? as usize);
                    let value = s.get(self.off + 12..self.off + 12 + len)?;
                    self.off = align4(self.off + 12 + len);
                    return Some((name, value));
                }
                _ => return None, // プロパティの後ろ(子のノードか、ノードの終わり)
            }
        }
    }
}

/// すべてのノードを順に(深さ優先)
pub struct Nodes<'a> {
    fdt: Fdt<'a>,
    off: usize,
    depth: usize,
    /// 深さごとの、子の reg の読み方
    cells: [Cells; MAX_DEPTH],
}

impl<'a> Iterator for Nodes<'a> {
    type Item = Node<'a>;

    fn next(&mut self) -> Option<Node<'a>> {
        let s = self.fdt.structs;
        loop {
            match be32(s, self.off)? {
                BEGIN_NODE => {
                    let rest = s.get(self.off + 4..)?;
                    let len = rest.iter().position(|&b| b == 0)?;
                    let name = core::str::from_utf8(&rest[..len]).unwrap_or("");
                    let props = align4(self.off + 4 + len + 1);
                    if self.depth >= MAX_DEPTH {
                        return None;
                    }
                    let reg_cells = match self.depth {
                        0 => DEFAULT_CELLS,
                        d => self.cells[d - 1],
                    };
                    let node = Node {
                        fdt: self.fdt,
                        name,
                        props,
                        depth: self.depth,
                        reg_cells,
                    };
                    self.cells[self.depth] = node.child_cells();
                    self.depth += 1;
                    self.off = props;
                    return Some(node);
                }
                PROP => {
                    let len = be32(s, self.off + 4)? as usize;
                    self.off = align4(self.off + 12 + len);
                }
                NOP => self.off += 4,
                END_NODE => {
                    self.depth = self.depth.checked_sub(1)?;
                    self.off += 4;
                }
                _ => return None, // END か、壊れた木
            }
        }
    }
}

#[cfg(test)]
mod tests;
