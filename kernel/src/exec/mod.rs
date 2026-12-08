//! プログラムの実行(ELF の読み込みと初期スタック)。

pub mod elf;

use crate::Errno;
use crate::mm::user::UserMemory;
use alloc::string::String;
use alloc::vec::Vec;
use hal::addr::{PAGE_SIZE, VirtAddr};
use hal::mmu::MapFlags;

/// ユーザースタックの一番上と大きさ
pub const STACK_TOP: u64 = 0x0000_7fff_ffff_0000;
pub const STACK_SIZE: u64 = 1024 * 1024;

// 補助ベクタ(auxv)の種類。カーネルがプログラムに渡す追加情報
pub const AT_NULL: u64 = 0;
pub const AT_PHDR: u64 = 3;
pub const AT_PHENT: u64 = 4;
pub const AT_PHNUM: u64 = 5;
pub const AT_PAGESZ: u64 = 6;
pub const AT_BASE: u64 = 7;
pub const AT_ENTRY: u64 = 9;
pub const AT_UID: u64 = 11;
pub const AT_EUID: u64 = 12;
pub const AT_GID: u64 = 13;
pub const AT_EGID: u64 = 14;
pub const AT_SECURE: u64 = 23;
pub const AT_RANDOM: u64 = 25;
/// CPU の機能(Linux の arm64 の HWCAP のビット)
pub const AT_HWCAP: u64 = 16;
pub const AT_HWCAP2: u64 = 26;

/// プログラムに渡す CPU の機能(AT_HWCAP, AT_HWCAP2)。起動のときに BSP が CPU から決める
/// (コアは CPU のレジスタを読まない)
static HWCAPS: [core::sync::atomic::AtomicU64; 2] = [
    core::sync::atomic::AtomicU64::new(0),
    core::sync::atomic::AtomicU64::new(0),
];

/// CPU の機能を登録する(起動のときに 1 回)
pub fn set_hwcaps(caps: (u64, u64)) {
    use core::sync::atomic::Ordering::Relaxed;
    HWCAPS[0].store(caps.0, Relaxed);
    HWCAPS[1].store(caps.1, Relaxed);
}

/// 登録した CPU の機能
pub fn hwcaps() -> (u64, u64) {
    use core::sync::atomic::Ordering::Relaxed;
    (HWCAPS[0].load(Relaxed), HWCAPS[1].load(Relaxed))
}

/// 読み込みの結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Loaded {
    /// 実行を始めるアドレス
    pub entry: u64,
    /// 初期のスタックポインタ(argc を指す)
    pub sp: u64,
    /// ヒープ(brk)の始まり
    pub brk: u64,
}

/// ELF の `image` を `mem` に読み込み、`argv` と `envp` を積んだスタックを作る。
/// `random` は AT_RANDOM で渡す 16 バイト(musl がスタック保護の値などに使う)。
/// 実行ファイルの中身。initramfs ならメモリの中をそのまま指し、それ以外(tmpfs、ext2)は読んで持つ。
pub fn read_image(
    file: &dyn crate::fs::vfs::File,
) -> Result<alloc::borrow::Cow<'static, [u8]>, crate::Errno> {
    if let Some(bytes) = file.contents() {
        // SAFETY: contents を見せるのは initramfs だけで、その中身は 'static な埋め込みデータ
        let bytes: &'static [u8] =
            unsafe { core::slice::from_raw_parts(bytes.as_ptr(), bytes.len()) };
        return Ok(alloc::borrow::Cow::Borrowed(bytes));
    }
    let size = file.stat().size as usize;
    let mut buf = alloc::vec![0u8; size];
    let mut done = 0;
    while done < size {
        match file.read(done as u64, &mut buf[done..])? {
            0 => break,
            n => done += n,
        }
    }
    buf.truncate(done);
    Ok(alloc::borrow::Cow::Owned(buf))
}

/// 実行ファイル:好きな位置から読めるもの。中身を全部メモリに置かなくても読み込める
/// (大きなプログラムを、カーネルのヒープに丸ごと読まずに済む)。
pub trait Image {
    fn size(&self) -> u64;
    /// `offset` から `buf` に読み、読めたバイト数を返す(終わりなら 0)
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, Errno>;
    /// 中身のページ(ページキャッシュなど)。あれば、セグメントを触ったときに読む
    /// (デマンドページング)。なければ、読み込むときに全部写す
    fn pages(&self) -> Option<alloc::sync::Arc<dyn crate::mm::shared::SharedPages>> {
        None
    }
}

impl Image for [u8] {
    fn size(&self) -> u64 {
        self.len() as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        let start = (offset as usize).min(self.len());
        let n = buf.len().min(self.len() - start);
        buf[..n].copy_from_slice(&self[start..start + n]);
        Ok(n)
    }
}

impl Image for dyn crate::fs::vfs::File {
    fn size(&self) -> u64 {
        self.stat().size
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        self.read(offset, buf)
    }
    fn pages(&self) -> Option<alloc::sync::Arc<dyn crate::mm::shared::SharedPages>> {
        self.private_pages()
    }
}

/// `offset` から `buf` を埋めるまで読む(足りなければ ENOEXEC)
fn read_exact(image: &(impl Image + ?Sized), offset: u64, buf: &mut [u8]) -> Result<(), Errno> {
    let mut done = 0;
    while done < buf.len() {
        match image.read_at(offset + done as u64, &mut buf[done..])? {
            0 => return Err(Errno::ENOEXEC),
            n => done += n,
        }
    }
    Ok(())
}

/// 一度に読む大きさ(1 ページ)
const CHUNK: usize = 4096;

/// 動的リンカを置く場所(mmap の領域の手前)
pub const INTERP_BASE: u64 = 0x0000_3f00_0000_0000;
/// 位置独立(ET_DYN)のプログラムを置く場所
pub const PIE_BASE: u64 = 0x0000_2aaa_0000_0000;

/// ELF ヘッダとプログラムヘッダだけを読む
fn read_headers(image: &(impl Image + ?Sized)) -> Result<Vec<u8>, Errno> {
    let size = image.size();
    let mut head = alloc::vec![0u8; (size as usize).min(64)];
    read_exact(image, 0, &mut head)?;
    let len = elf::headers_len(&head).ok_or(Errno::ENOEXEC)?;
    if len as u64 > size || len > 64 * 1024 {
        return Err(Errno::ENOEXEC);
    }
    if len > head.len() {
        head.resize(len, 0);
        read_exact(image, 64, &mut head[64..])?;
    }
    Ok(head)
}

/// 動的リンクのプログラムなら、インタプリタ(動的リンカ)のパス(PT_INTERP)
pub fn interpreter(image: &(impl Image + ?Sized)) -> Result<Option<String>, Errno> {
    let head = read_headers(image)?;
    let elf = elf::parse(&head, image.size())?;
    let Some((offset, len)) = elf.interp else {
        return Ok(None);
    };
    let mut path = alloc::vec![0u8; len as usize];
    read_exact(image, offset, &mut path)?;
    // 終わりの NUL を外す
    let path = path.split(|&b| b == 0).next().unwrap_or(&[]);
    let path = core::str::from_utf8(path).map_err(|_| Errno::ENOEXEC)?;
    Ok(Some(String::from(path)))
}

/// セグメントを `bias` だけずらして読み込み、データの終わり(ページ境界)を返す。
///
/// 中身のページ(`Image::pages`)があれば、ページごとに次の 3 つに分ける(デマンドページング)。
/// - ファイルの中身だけのページ:触ったときに、ファイルのページをそのまま(読み出し専用で)
///   マップする。書けるセグメントなら、書いたときに写す
/// - 端のページ(ファイルの中身の終わりと bss が同じページにある、2 つのセグメントが同じページを
///   使う):今までどおり、読み込むときに写す。ファイルの続き(次のセグメントやセクションの表)が
///   bss に見えてはいけないので
/// - bss だけのページ:触ったときに 0 のページを用意する
fn load_segments(
    mem: &mut UserMemory,
    image: &(impl Image + ?Sized),
    elf: &elf::Elf<'_>,
    bias: u64,
) -> Result<u64, Errno> {
    const PAGE: u64 = CHUNK as u64;
    let pages = image.pages();
    // セグメントごとの (vaddr, memsz)。ページの重なりを調べる
    let mut ranges = Vec::new();
    for seg in elf.segments() {
        let vaddr = seg.vaddr.checked_add(bias).ok_or(Errno::ENOEXEC)?;
        if vaddr
            .checked_add(seg.memsz)
            .is_none_or(|e| e > elf::USER_END)
        {
            return Err(Errno::ENOEXEC);
        }
        ranges.push((
            vaddr / PAGE * PAGE,
            (vaddr + seg.memsz).div_ceil(PAGE) * PAGE,
        ));
    }
    // ほかのセグメントと同じページか
    let contested = |me: usize, page: u64| {
        ranges
            .iter()
            .enumerate()
            .any(|(i, &(s, e))| i != me && s <= page && page < e)
    };
    let mut end = 0;
    for (i, seg) in elf.segments().enumerate() {
        let vaddr = seg.vaddr + bias;
        // 1つのページを2つのセグメントが共有することがある。書き込める方の権限でまとめる
        let flags = if seg.flags.write {
            MapFlags::USER_RW
        } else {
            seg.flags
        };
        let (first, last) = ranges[i];
        let file_end = vaddr + seg.filesz;
        // ファイルのページとアドレスのページが揃っていれば、ファイルのページをそのまま使える
        let paged = pages.as_ref().filter(|_| vaddr % PAGE == seg.offset % PAGE);
        let mut page = first;
        while page < last {
            let whole_file_page = page + PAGE <= file_end;
            let has_file = page < file_end;
            if contested(i, page) || (has_file && (paged.is_none() || !whole_file_page)) {
                // 端のページ:その場で写す
                mem.map_zeroed(VirtAddr(page), PAGE, flags)?;
                let (from, to) = (page.max(vaddr), (page + PAGE).min(file_end));
                if from < to {
                    let mut chunk = [0u8; CHUNK];
                    let n = (to - from) as usize;
                    read_exact(image, seg.offset + (from - vaddr), &mut chunk[..n])?;
                    mem.load(VirtAddr(from), &chunk[..n])?;
                }
                page += PAGE;
                continue;
            }
            // 同じ種類のページが続くところまでを 1 つの範囲にする
            let mut run_end = page + PAGE;
            while run_end < last
                && !contested(i, run_end)
                && (run_end + PAGE <= file_end) == has_file
                && (run_end < file_end) == has_file
            {
                run_end += PAGE;
            }
            match paged {
                Some(obj) if has_file => {
                    // ファイルの何ページ目か(vaddr と offset はページの中で揃っている)
                    let file_page = (seg.offset - (vaddr - page)) / PAGE;
                    mem.map_private(
                        VirtAddr(page),
                        run_end - page,
                        flags,
                        obj.clone(),
                        file_page,
                    )?;
                }
                _ => mem.map_lazy(VirtAddr(page), run_end - page, flags)?,
            }
            page = run_end;
        }
        end = end.max(VirtAddr(vaddr + seg.memsz).align_up().0);
    }
    Ok(end)
}

/// 静的リンクのプログラムを読み込む(動的リンクなら `ENOEXEC`:`load_with_interp` を使う)。
pub fn load(
    mem: &mut UserMemory,
    image: &(impl Image + ?Sized),
    argv: &[&[u8]],
    envp: &[&[u8]],
    random: [u8; 16],
) -> Result<Loaded, Errno> {
    load_with_interp(
        mem,
        image,
        None::<&[u8]>,
        argv,
        envp,
        random,
        AuxIds::default(),
    )
}

/// 補助ベクタで新しいプログラムに知らせる、動かしている人の ID
#[derive(Debug, Clone, Copy, Default)]
pub struct AuxIds {
    pub uid: u32,
    pub euid: u32,
    pub gid: u32,
    pub egid: u32,
}

impl AuxIds {
    pub fn of(c: &crate::cred::Credentials) -> Self {
        Self {
            uid: c.uid,
            euid: c.euid,
            gid: c.gid,
            egid: c.egid,
        }
    }

    /// 実と実効が違う(setuid / setgid で権限が上がった)。環境変数を信用してはいけない
    fn secure(&self) -> bool {
        self.uid != self.euid || self.gid != self.egid
    }
}

/// プログラムを読み込む。動的リンクなら `interp`(PT_INTERP のパスのファイル)も読み込み、
/// 動的リンカの入口から始める。動的リンカは補助ベクタの AT_BASE(自分の場所)、AT_PHDR、
/// AT_ENTRY(本体の入口)を見て、共有ライブラリを読み込んでから本体に飛ぶ。
pub fn load_with_interp<I: Image + ?Sized>(
    mem: &mut UserMemory,
    image: &(impl Image + ?Sized),
    interp: Option<&I>,
    argv: &[&[u8]],
    envp: &[&[u8]],
    random: [u8; 16],
    ids: AuxIds,
) -> Result<Loaded, Errno> {
    let head = read_headers(image)?;
    let elf = elf::parse(&head, image.size())?;
    let bias = if elf.position_independent {
        PIE_BASE
    } else {
        0
    };
    let brk = load_segments(mem, image, &elf, bias)?;
    let main_entry = elf.entry + bias;
    let (start, base) = match (elf.interp, interp) {
        (None, _) => (main_entry, None),
        (Some(_), None) => return Err(Errno::ENOEXEC),
        (Some(_), Some(ld)) => {
            let ld_head = read_headers(ld)?;
            let ld_elf = elf::parse(&ld_head, ld.size())?;
            // 動的リンカ自身は、ほかのインタプリタを要らない位置独立のもの
            if ld_elf.interp.is_some() || !ld_elf.position_independent {
                return Err(Errno::ENOEXEC);
            }
            load_segments(mem, ld, &ld_elf, INTERP_BASE)?;
            (ld_elf.entry + INTERP_BASE, Some(INTERP_BASE))
        }
    };
    mem.map_zeroed(
        VirtAddr(STACK_TOP - STACK_SIZE),
        STACK_SIZE,
        MapFlags::USER_RW,
    )?;
    let at = AuxInfo {
        phdr: elf.phdr_vaddr.map(|p| p + bias),
        phent: elf.phent as u64,
        phnum: elf.phnum as u64,
        entry: main_entry,
        base,
    };
    let sp = build_stack(mem, &at, argv, envp, random, ids)?;
    Ok(Loaded {
        entry: start,
        sp,
        brk,
    })
}

/// 補助ベクタに書く、プログラムの情報
struct AuxInfo {
    phdr: Option<u64>,
    phent: u64,
    phnum: u64,
    entry: u64,
    /// 動的リンカを置いた場所
    base: Option<u64>,
}

/// 初期スタックを組み立てる。上(高いアドレス)から順に:
///
/// ```text
/// 文字列(argv、envp)と AT_RANDOM の 16 バイト
/// (16 バイト境界までの詰め物)
/// 補助ベクタ … AT_NULL
/// envp[0] … NULL
/// argv[0] … NULL
/// argc                     ← sp
/// ```
fn build_stack(
    mem: &mut UserMemory,
    elf: &AuxInfo,
    argv: &[&[u8]],
    envp: &[&[u8]],
    random: [u8; 16],
    ids: AuxIds,
) -> Result<u64, Errno> {
    // Linux と同じ並べ方:一番上に 8 バイトの 0、その下に argv と envp の文字列を、argv[0] から順に
    // 低い所から高い所へ続けて並べる(libuv の uv_setup_args などは、この並びを前提にする)。
    // AT_RANDOM の 16 バイトは、文字列のさらに下
    let strings: usize = argv.iter().chain(envp).map(|s| s.len() + 1).sum();
    let mut at = STACK_TOP - 8 - strings as u64;
    mem.copy_to_user(VirtAddr(STACK_TOP - 8), &[0; 8])?;
    let mut put_strings = |mem: &mut UserMemory, list: &[&[u8]]| -> Result<Vec<u64>, Errno> {
        list.iter()
            .map(|s| {
                let ptr = at;
                mem.copy_to_user(VirtAddr(at), s)?;
                mem.copy_to_user(VirtAddr(at + s.len() as u64), &[0])?;
                at += s.len() as u64 + 1;
                Ok(ptr)
            })
            .collect()
    };
    let argv_ptrs = put_strings(mem, argv)?;
    let envp_ptrs = put_strings(mem, envp)?;
    let mut top = STACK_TOP - 8 - strings as u64;
    top -= random.len() as u64;
    mem.copy_to_user(VirtAddr(top), &random)?;
    let random_ptr = top;

    let mut words: Vec<u64> = Vec::new();
    words.push(argv.len() as u64);
    words.extend(&argv_ptrs);
    words.push(0);
    words.extend(&envp_ptrs);
    words.push(0);
    let mut aux = Vec::new();
    if let Some(phdr) = elf.phdr {
        aux.push((AT_PHDR, phdr));
    }
    if let Some(base) = elf.base {
        aux.push((AT_BASE, base));
    }
    aux.extend([
        (AT_PHENT, elf.phent),
        (AT_PHNUM, elf.phnum),
        (AT_PAGESZ, PAGE_SIZE),
        (AT_HWCAP, hwcaps().0),
        (AT_HWCAP2, hwcaps().1),
        (AT_ENTRY, elf.entry),
        (AT_UID, ids.uid as u64),
        (AT_EUID, ids.euid as u64),
        (AT_GID, ids.gid as u64),
        (AT_EGID, ids.egid as u64),
        (AT_SECURE, ids.secure() as u64),
        (AT_RANDOM, random_ptr),
        (AT_NULL, 0),
    ]);
    for (k, v) in aux {
        words.extend([k, v]);
    }

    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    // sp は 16 バイト境界(AArch64 の呼び出し規約)
    let sp = (top - bytes.len() as u64) & !15;
    mem.copy_to_user(VirtAddr(sp), &bytes)?;
    Ok(sp)
}

#[cfg(test)]
pub(crate) mod test_elf;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Errno;
    use crate::exec::elf::{EM_AARCH64, PF_R, PF_W, PF_X, PT_LOAD};
    use crate::exec::test_elf::build;
    use crate::mm::user::tests::memory;
    use hal::addr::VirtAddr;

    fn u64_at(mem: &mut crate::mm::user::UserMemory, va: u64) -> u64 {
        let mut b = [0u8; 8];
        mem.copy_from_user(VirtAddr(va), &mut b).unwrap();
        u64::from_le_bytes(b)
    }

    fn sample() -> std::vec::Vec<u8> {
        build(
            EM_AARCH64,
            &[
                (PT_LOAD, PF_R | PF_X, 0x40_0000, b"CODE", 4),
                (PT_LOAD, PF_R | PF_W, 0x41_0010, b"DATA", 0x3000),
            ],
        )
    }

    #[test]
    fn loads_segments_and_zero_fills_bss() {
        let (mut mem, _) = memory();
        let loaded = load(&mut mem, sample().as_slice(), &[b"prog"], &[], [7; 16]).unwrap();
        assert_eq!(loaded.entry, 0x40_1000);
        let mut buf = [0u8; 4];
        mem.copy_from_user(VirtAddr(0x40_0000), &mut buf).unwrap();
        assert_eq!(&buf, b"CODE");
        mem.copy_from_user(VirtAddr(0x41_0010), &mut buf).unwrap();
        assert_eq!(&buf, b"DATA");
        mem.copy_from_user(VirtAddr(0x41_2000), &mut buf).unwrap();
        assert_eq!(buf, [0; 4]);
        // brk はデータの終わり(ページ境界に切り上げ)
        assert_eq!(loaded.brk, 0x41_4000);
    }

    #[test]
    fn code_pages_are_not_writable_by_the_user() {
        let (mut mem, _) = memory();
        load(&mut mem, sample().as_slice(), &[b"prog"], &[], [0; 16]).unwrap();
        assert_eq!(
            mem.copy_to_user(VirtAddr(0x40_0000), b"x"),
            Err(Errno::EFAULT)
        );
    }

    #[test]
    fn initial_stack_has_argc_argv_envp_and_auxv() {
        let (mut mem, _) = memory();
        let loaded = load(
            &mut mem,
            sample().as_slice(),
            &[b"qjs", b"hello.js"],
            &[b"HOME=/"],
            [9; 16],
        )
        .unwrap();
        let sp = loaded.sp;
        assert_eq!(sp % 16, 0);
        assert!(sp < STACK_TOP && sp > STACK_TOP - STACK_SIZE);
        assert_eq!(u64_at(&mut mem, sp), 2); // argc
        let argv0 = u64_at(&mut mem, sp + 8);
        let argv1 = u64_at(&mut mem, sp + 16);
        assert_eq!(u64_at(&mut mem, sp + 24), 0);
        assert_eq!(mem.read_cstr(VirtAddr(argv0), 64).unwrap(), b"qjs");
        assert_eq!(mem.read_cstr(VirtAddr(argv1), 64).unwrap(), b"hello.js");
        let env0 = u64_at(&mut mem, sp + 32);
        assert_eq!(u64_at(&mut mem, sp + 40), 0);
        assert_eq!(mem.read_cstr(VirtAddr(env0), 64).unwrap(), b"HOME=/");
        // 文字列は Linux と同じく、argv[0]、argv[1]、envp[0] の順に、低い所から続けて並ぶ
        // (libuv の uv_setup_args は、argv[最後] + 長さ − argv[0] を書き換えてよい長さとみなす)
        assert_eq!(argv1, argv0 + 4);
        assert_eq!(env0, argv1 + 9);
        // 一番上の 8 バイトは 0(Linux と同じ終わりの印)
        assert!(env0 + 7 <= STACK_TOP - 8);
        assert_eq!(u64_at(&mut mem, STACK_TOP - 8), 0);

        // 補助ベクタ(種類, 値)の組を AT_NULL まで読む
        let mut aux = std::collections::BTreeMap::new();
        let mut p = sp + 48;
        loop {
            let (k, v) = (u64_at(&mut mem, p), u64_at(&mut mem, p + 8));
            if k == AT_NULL {
                break;
            }
            aux.insert(k, v);
            p += 16;
        }
        assert_eq!(aux[&AT_PAGESZ], 4096);
        // CPU の機能(起動のときに BSP が ID レジスタから決める。テストでは決めていないので 0)
        assert_eq!(aux.get(&AT_HWCAP), Some(&hwcaps().0));
        assert_eq!(aux.get(&AT_HWCAP2), Some(&hwcaps().1));
        assert_eq!(aux[&AT_ENTRY], 0x40_1000);
        assert_eq!(aux[&AT_PHENT], 56);
        assert_eq!(aux[&AT_PHNUM], 2);
        let mut random = [0u8; 16];
        mem.copy_from_user(VirtAddr(aux[&AT_RANDOM]), &mut random)
            .unwrap();
        assert_eq!(random, [9; 16]);
    }

    #[test]
    fn invalid_images_are_rejected_without_mapping_anything() {
        let (mut mem, phys) = memory();
        assert_eq!(
            load(&mut mem, &b"garbage"[..], &[], &[], [0; 16]).err(),
            Some(Errno::ENOEXEC)
        );
        assert_eq!(phys.live_frames(), 0);
    }

    /// 読まれた長さの最大を覚える実行ファイル
    struct Counting {
        bytes: std::vec::Vec<u8>,
        largest: core::cell::Cell<usize>,
    }

    impl Image for Counting {
        fn size(&self) -> u64 {
            self.bytes.len() as u64
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, Errno> {
            self.largest.set(self.largest.get().max(buf.len()));
            self.bytes.as_slice().read_at(offset, buf)
        }
    }

    #[test]
    fn big_segments_are_copied_in_pieces_not_read_whole() {
        // 64KiB のデータを持つプログラムでも、カーネルは 1 ページずつしか読まない
        let data: std::vec::Vec<u8> = (0..65536u32).map(|i| (i % 251) as u8).collect();
        let image = Counting {
            bytes: build(
                EM_AARCH64,
                &[(PT_LOAD, PF_R | PF_W, 0x40_0000, &data, 65536)],
            ),
            largest: core::cell::Cell::new(0),
        };
        let (mut mem, _) = memory();
        load(&mut mem, &image, &[b"big"], &[], [0; 16]).unwrap();
        assert!(
            image.largest.get() <= 4096,
            "read {} bytes at once",
            image.largest.get()
        );
        let mut buf = [0u8; 16];
        mem.copy_from_user(VirtAddr(0x40_0000 + 60000), &mut buf)
            .unwrap();
        assert_eq!(&buf[..], &data[60000..60016]);
    }

    /// ページキャッシュを通して中身のページを渡す実行ファイル(ext2 のファイルの代わり)
    struct Paged {
        bytes: std::vec::Vec<u8>,
        cache: &'static crate::fs::page_cache::PageCache,
        /// ディスクから読んだページの数
        fills: alloc::sync::Arc<core::sync::atomic::AtomicUsize>,
    }

    struct PagedFile(
        alloc::sync::Arc<std::vec::Vec<u8>>,
        &'static crate::fs::page_cache::PageCache,
        alloc::sync::Arc<core::sync::atomic::AtomicUsize>,
    );

    impl crate::mm::shared::SharedPages for PagedFile {
        fn frame(&self, index: u64) -> Result<hal::addr::PhysAddr, Errno> {
            self.1.frame((9, 9), index, |page| {
                self.2.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                let start = (index as usize * 4096).min(self.0.len());
                let end = (start + 4096).min(self.0.len());
                page[..end - start].copy_from_slice(&self.0[start..end]);
                Ok(())
            })
        }
    }

    impl Image for Paged {
        fn size(&self) -> u64 {
            self.bytes.len() as u64
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, Errno> {
            self.bytes.as_slice().read_at(offset, buf)
        }
        fn pages(&self) -> Option<alloc::sync::Arc<dyn crate::mm::shared::SharedPages>> {
            Some(alloc::sync::Arc::new(PagedFile(
                alloc::sync::Arc::new(self.bytes.clone()),
                self.cache,
                self.fills.clone(),
            )))
        }
    }

    #[test]
    fn segments_are_paged_in_from_the_file_when_touched() {
        use crate::exec::test_elf::build_paged;
        let (mut mem, phys) = memory();
        let code: std::vec::Vec<u8> = (0..3 * 4096u32).map(|i| (i % 241) as u8).collect();
        let data: std::vec::Vec<u8> = (0..2 * 4096 + 100u32).map(|i| (i % 239) as u8).collect();
        let image = Paged {
            bytes: build_paged(&[
                (PF_R | PF_X, 0x40_0000, &code, 3 * 4096),
                (PF_R | PF_W, 0x50_0000, &data, 4 * 4096),
            ]),
            cache: std::boxed::Box::leak(std::boxed::Box::new(
                crate::fs::page_cache::PageCache::new(phys, 64),
            )),
            fills: Default::default(),
        };
        let fills = || image.fills.load(core::sync::atomic::Ordering::Relaxed);
        load(&mut mem, &image, &[b"prog"], &[], [0; 16]).unwrap();
        assert_eq!(fills(), 0, "nothing is read until it is touched");
        let mut buf = [0u8; 16];
        mem.copy_from_user(VirtAddr(0x40_1000 + 5), &mut buf)
            .unwrap();
        assert_eq!(&buf[..], &code[4096 + 5..4096 + 21]);
        assert_eq!(fills(), 1, "only the touched page");
        // コードは書けない
        assert_eq!(
            mem.copy_to_user(VirtAddr(0x40_0000), b"x"),
            Err(Errno::EFAULT)
        );
        // データは書けるが、ファイル(キャッシュのページ)は変わらない
        mem.copy_to_user(VirtAddr(0x50_0000), b"changed").unwrap();
        let mut other = crate::mm::user::UserMemory::new(
            std::boxed::Box::new(crate::mm::user::tests::FakeSpace::default()),
            phys,
        );
        load(&mut other, &image, &[b"prog"], &[], [0; 16]).unwrap();
        other.copy_from_user(VirtAddr(0x50_0000), &mut buf).unwrap();
        assert_eq!(&buf[..], &data[..16]);
        // ファイルの終わりのページ:データの後ろは 0(ファイルの続きは見えない)
        mem.copy_from_user(VirtAddr(0x50_2000 + 90), &mut buf)
            .unwrap();
        assert_eq!(&buf[..10], &data[2 * 4096 + 90..]);
        assert_eq!(&buf[10..], &[0; 6]);
        // bss は 0
        mem.copy_from_user(VirtAddr(0x50_3000), &mut buf).unwrap();
        assert_eq!(buf, [0; 16]);
    }

    const INTERP: &[u8] = b"/lib/ld-musl-aarch64.so.1\0";

    /// 動的リンクのプログラム:PT_INTERP と、0x40_0000 のコード
    fn dynamic_program() -> std::vec::Vec<u8> {
        use crate::exec::elf::PT_INTERP;
        build(
            EM_AARCH64,
            &[
                (PT_INTERP, PF_R, 0, INTERP, INTERP.len() as u64),
                (PT_LOAD, PF_R | PF_X, 0x40_0000, b"MAIN", 4),
            ],
        )
    }

    /// 位置独立(ET_DYN)の動的リンカ:アドレス 0 からのコード、入口は 0x100
    fn interpreter_image() -> std::vec::Vec<u8> {
        crate::exec::test_elf::build_typed(
            EM_AARCH64,
            3,
            0x100,
            &[(PT_LOAD, PF_R | PF_X, 0, b"LDSO", 0x1000)],
        )
    }

    fn aux_of(
        mem: &mut crate::mm::user::UserMemory,
        sp: u64,
    ) -> std::collections::BTreeMap<u64, u64> {
        // argc、argv、NULL、envp、NULL の後ろが補助ベクタ
        let argc = u64_at(mem, sp);
        let mut p = sp + 8 * (argc + 2);
        while u64_at(mem, p) != 0 {
            p += 8;
        }
        p += 8;
        let mut aux = std::collections::BTreeMap::new();
        while u64_at(mem, p) != AT_NULL {
            aux.insert(u64_at(mem, p), u64_at(mem, p + 8));
            p += 16;
        }
        aux
    }

    #[test]
    fn the_aux_vector_tells_the_program_who_runs_it() {
        // setuid のプログラム(実 1000、実効 0):AT_SECURE が 1 になり、musl は LD_PRELOAD
        // などの危ない環境変数を無視する
        let (mut mem, _) = memory();
        let ids = AuxIds {
            uid: 1000,
            euid: 0,
            gid: 100,
            egid: 100,
        };
        let loaded = load_with_interp(
            &mut mem,
            dynamic_program().as_slice(),
            Some(interpreter_image().as_slice()),
            &[b"prog"],
            &[],
            [0; 16],
            ids,
        )
        .unwrap();
        let aux = aux_of(&mut mem, loaded.sp);
        assert_eq!(
            [aux[&AT_UID], aux[&AT_EUID], aux[&AT_GID], aux[&AT_EGID]],
            [1000, 0, 100, 100]
        );
        assert_eq!(aux[&AT_SECURE], 1);
    }

    #[test]
    fn the_interpreter_path_is_read_from_pt_interp() {
        assert_eq!(
            interpreter(dynamic_program().as_slice())
                .unwrap()
                .as_deref(),
            Some("/lib/ld-musl-aarch64.so.1")
        );
        assert_eq!(interpreter(sample().as_slice()).unwrap(), None);
    }

    #[test]
    fn a_dynamic_program_starts_in_its_interpreter() {
        let (mut mem, _) = memory();
        let ld = interpreter_image();
        let loaded = load_with_interp(
            &mut mem,
            dynamic_program().as_slice(),
            Some(ld.as_slice()),
            &[b"prog"],
            &[],
            [0; 16],
            AuxIds::default(),
        )
        .unwrap();
        // 動き出すのは動的リンカの入口(置いた場所 + 0x100)
        assert_eq!(loaded.entry, INTERP_BASE + 0x100);
        let mut buf = [0u8; 4];
        mem.copy_from_user(VirtAddr(INTERP_BASE), &mut buf).unwrap();
        assert_eq!(&buf, b"LDSO");
        mem.copy_from_user(VirtAddr(0x40_0000), &mut buf).unwrap();
        assert_eq!(&buf, b"MAIN");
        // 動的リンカは補助ベクタで、自分の場所(AT_BASE)と本体の入口(AT_ENTRY)を知る
        let aux = aux_of(&mut mem, loaded.sp);
        assert_eq!(aux[&AT_BASE], INTERP_BASE);
        assert_eq!(aux[&AT_ENTRY], 0x40_1000);
    }

    #[test]
    fn a_dynamic_program_without_its_interpreter_is_enoexec() {
        let (mut mem, _) = memory();
        assert_eq!(
            load(
                &mut mem,
                dynamic_program().as_slice(),
                &[b"prog"],
                &[],
                [0; 16]
            )
            .err(),
            Some(Errno::ENOEXEC)
        );
    }

    #[test]
    fn a_position_independent_program_is_moved_to_its_base() {
        // ld-musl を直接実行するときなど:ET_DYN のプログラムは PIE_BASE にずらして置く
        let (mut mem, _) = memory();
        let loaded = load(
            &mut mem,
            interpreter_image().as_slice(),
            &[b"ld.so"],
            &[],
            [0; 16],
        )
        .unwrap();
        assert_eq!(loaded.entry, PIE_BASE + 0x100);
        let mut buf = [0u8; 4];
        mem.copy_from_user(VirtAddr(PIE_BASE), &mut buf).unwrap();
        assert_eq!(&buf, b"LDSO");
        assert_eq!(aux_of(&mut mem, loaded.sp)[&AT_ENTRY], PIE_BASE + 0x100);
    }
}
