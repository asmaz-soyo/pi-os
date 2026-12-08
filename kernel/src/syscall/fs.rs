//! ファイル関係のシステムコール。

use super::TIOCGWINSZ;
use crate::tty::{TERMIOS_SIZE, Termios};

// ioctl の番号(端末の設定)
const TCGETS: u64 = 0x5401;
const TCSETS: u64 = 0x5402;
const TCSETSW: u64 = 0x5403;
const TCSETSF: u64 = 0x5404;
use crate::Errno;
use crate::cred::Access;
use crate::fs::vfs::{
    self, FileKind, O_ACCMODE, O_CREAT, O_DIRECTORY, O_EXCL, O_RDONLY, O_TRUNC, O_WRONLY, OpenFile,
    Stat,
};
use crate::process::{PROCESSES, Process};
use alloc::sync::Arc;
use alloc::vec;
use hal::addr::VirtAddr;

/// 一度にユーザーとやり取りする量の上限
const CHUNK: usize = 64 * 1024;
/// パスの長さの上限(Linux の PATH_MAX)
const PATH_MAX: usize = 4096;
/// openat などの dirfd で「今のディレクトリ」を表す値
const AT_FDCWD: i64 = -100;
const AT_EMPTY_PATH: u64 = 0x1000;

fn path_arg(p: &mut Process, dirfd: u64, ptr: u64) -> Result<alloc::string::String, Errno> {
    let raw = p.mem.read_cstr(VirtAddr(ptr), PATH_MAX)?;
    let path = core::str::from_utf8(&raw).map_err(|_| Errno::EINVAL)?;
    // 空のパスは、どこも指さない(Linux と同じ。fd そのものを指すには AT_EMPTY_PATH を使う)
    if path.is_empty() {
        return Err(Errno::ENOENT);
    }
    // dirfd は int:上位 32 ビットは見ない(int の -100 が 0x0000_0000_ffff_ff9c で届くことがある)
    if path.starts_with('/') || dirfd as i32 as i64 == AT_FDCWD {
        return Ok(vfs::normalize(&p.cwd(), path));
    }
    // 相対パスは、ディレクトリの fd を開いたときのパスを基準にする
    let base = dir_of(p, dirfd)?;
    Ok(vfs::normalize(&base, path))
}

/// `dirfd` が指すディレクトリの絶対パス(AT_FDCWD なら今のディレクトリ)
fn dir_of(p: &Process, dirfd: u64) -> Result<alloc::string::String, Errno> {
    // dirfd は int:上位 32 ビットは見ない
    if dirfd as i32 as i64 == AT_FDCWD {
        return Ok(p.cwd());
    }
    let dir = p.fds.get(dirfd as u32 as u64)?;
    if dir.file.stat().kind != FileKind::Directory {
        return Err(Errno::ENOTDIR);
    }
    dir.path.clone().ok_or(Errno::ENOTDIR)
}

/// openat(dirfd, path, flags, mode)
pub fn openat(p: &mut Process, dirfd: u64, path: u64, flags: u64, mode: u64) -> Result<u64, Errno> {
    let path = path_arg(p, dirfd, path)?;
    open_path(p, path, flags as u32, mode)
}

/// 開く(openat と openat2 の共通の部分)。`path` は絶対パス
fn open_path(
    p: &mut Process,
    path: alloc::string::String,
    flags: u32,
    mode: u64,
) -> Result<u64, Errno> {
    // O_NOFOLLOW:最後の要素がシンボリックリンクなら開かない(AArch64 の値。x86 は 0o400000)
    const O_NOFOLLOW: u32 = 0o100000;
    if flags & O_NOFOLLOW != 0
        && p.vfs
            .lookup_nofollow(&path)
            .is_ok_and(|f| f.stat().kind == FileKind::Symlink)
    {
        return Err(Errno::ELOOP);
    }
    let file = match p.vfs.lookup(&path) {
        Ok(_) if flags & O_CREAT != 0 && flags & O_EXCL != 0 => return Err(Errno::EEXIST),
        Ok(file) => file,
        Err(Errno::ENOENT) if flags & O_CREAT != 0 => {
            // 作るには、親ディレクトリに書き込みと実行(たどる)の権限が要る
            let parent = vfs::normalize(&path, "..");
            if let Ok(dir) = p.vfs.lookup(&parent) {
                p.cred.check(&dir.stat(), Access::WRITE | Access::EXEC)?;
            }
            let file = p.vfs.create(&path, mode as u32 & 0o7777 & !p.umask())?;
            own_new(p, &*file, &path)?;
            file
        }
        Err(e) => return Err(e),
    };
    let st = file.stat();
    if flags & O_DIRECTORY != 0 && st.kind != FileKind::Directory {
        return Err(Errno::ENOTDIR);
    }
    let wants_write = flags & O_ACCMODE != O_RDONLY || flags & O_TRUNC != 0;
    if wants_write {
        if st.kind == FileKind::Directory {
            return Err(Errno::EISDIR);
        }
        if file.is_read_only() {
            return Err(Errno::EROFS);
        }
    }
    let wants_read = flags & O_ACCMODE != O_WRONLY;
    let mut want = Access::NONE;
    if wants_read && st.kind != FileKind::Directory {
        want = want | Access::READ;
    }
    if wants_write {
        want = want | Access::WRITE;
    }
    p.cred.check(&st, want)?;
    if flags & O_TRUNC != 0 && st.kind == FileKind::Regular {
        file.truncate(0)?;
    }
    // ソケットのファイルは開けない(connect でつなぐ)
    if st.kind == FileKind::Socket {
        return Err(Errno::ENXIO);
    }
    // 名前付きパイプ:同じ FIFO を開いた人どうしをパイプでつなぐ
    let file = if st.kind == FileKind::Fifo {
        const O_NONBLOCK: u32 = 0o4000;
        let key = (p.vfs.device_of(&path, true)?, st.ino);
        let write = match flags & O_ACCMODE {
            O_RDONLY => false,
            O_WRONLY => true,
            _ => return Err(Errno::EINVAL), // 読み書きの両方はまだ
        };
        crate::fs::pipe::open_fifo(key, write, flags & O_NONBLOCK != 0)?
    } else {
        file
    };
    // 開くと別のファイルになるもの(/dev/ptmx、/dev/pts/N、/dev/tty)
    let file = match file.open() {
        Some(opened) => opened?,
        None => file,
    };
    // 覚えるパスは、リンクを解決したもの(inotify の見張りと同じ形)
    let path = p.vfs.resolve_path(&path, true).unwrap_or(path);
    let opened = OpenFile::with_path(file, flags, path);
    if flags & O_TRUNC != 0 && st.kind == FileKind::Regular {
        notify_file(&opened, crate::fs::inotify::IN_MODIFY);
    }
    notify_file(&opened, crate::fs::inotify::IN_OPEN);
    let fd = p.fds.insert(opened)?;
    Ok(fd as u64)
}

/// `struct open_how` の最初の版の大きさ(flags、mode、resolve の 3 つの u64)
const OPEN_HOW_SIZE_VER0: u64 = 24;

/// openat2 で使えるフラグ(AArch64 の値)。openat は知らないフラグを黙って捨てるが、openat2 は EINVAL
const VALID_OPEN_FLAGS: u64 = 0o3 // O_ACCMODE
    | 0o100 // O_CREAT
    | 0o200 // O_EXCL
    | 0o400 // O_NOCTTY
    | 0o1000 // O_TRUNC
    | 0o2000 // O_APPEND
    | 0o4000 // O_NONBLOCK
    | 0o10000 // O_DSYNC
    | 0o20000 // FASYNC
    | 0o40000 // O_DIRECTORY
    | 0o100000 // O_NOFOLLOW
    | 0o200000 // O_DIRECT
    | 0o400000 // O_LARGEFILE
    | 0o1000000 // O_NOATIME
    | 0o2000000 // O_CLOEXEC
    | 0o4000000 // __O_SYNC
    | O_PATH
    | O_TMPFILE_BIT;
const O_PATH: u64 = 0o10000000;
/// O_TMPFILE のうち、O_DIRECTORY を除いたビット
const O_TMPFILE_BIT: u64 = 0o20000000;

const RESOLVE_NO_XDEV: u64 = 0x01;
const RESOLVE_NO_MAGICLINKS: u64 = 0x02;
const RESOLVE_NO_SYMLINKS: u64 = 0x04;
const RESOLVE_BENEATH: u64 = 0x08;
const RESOLVE_IN_ROOT: u64 = 0x10;
/// キャッシュにあるものだけでたどる(Pi-OS のたどり方は、いつもこれで足りるとみなす)
const RESOLVE_CACHED: u64 = 0x20;

/// openat2(dirfd, path, how, size)。`how` は `struct open_how { flags, mode, resolve }`。
/// openat と同じく開くが、引数を厳しく確かめ、`resolve` でパスのたどり方を制限できる
pub fn openat2(p: &mut Process, dirfd: u64, path: u64, how: u64, size: u64) -> Result<u64, Errno> {
    // 構造体は版ごとに後ろへ伸びる。知らない後ろの部分は 0 でなければならない(E2BIG)
    if size < OPEN_HOW_SIZE_VER0 {
        return Err(Errno::EINVAL);
    }
    if size > hal::addr::PAGE_SIZE {
        return Err(Errno::E2BIG);
    }
    let mut raw = alloc::vec![0u8; size as usize];
    p.mem.copy_from_user(VirtAddr(how), &mut raw)?;
    if raw[OPEN_HOW_SIZE_VER0 as usize..].iter().any(|&b| b != 0) {
        return Err(Errno::E2BIG);
    }
    let word = |i: usize| u64::from_le_bytes(raw[i * 8..i * 8 + 8].try_into().expect("8 bytes"));
    let (flags, mode, resolve) = (word(0), word(1), word(2));
    if flags & !VALID_OPEN_FLAGS != 0 {
        return Err(Errno::EINVAL);
    }
    // mode は作るときだけ。作らないのに mode を渡すのは誤り
    let creates = flags & (O_CREAT as u64 | O_TMPFILE_BIT) != 0;
    if (creates && mode & !0o7777 != 0) || (!creates && mode != 0) {
        return Err(Errno::EINVAL);
    }
    // O_PATH と組めるのは O_DIRECTORY、O_NOFOLLOW、O_CLOEXEC だけ
    if flags & O_PATH != 0 && flags & !(O_PATH | 0o40000 | 0o100000 | 0o2000000) != 0 {
        return Err(Errno::EINVAL);
    }
    let known = RESOLVE_NO_XDEV
        | RESOLVE_NO_MAGICLINKS
        | RESOLVE_NO_SYMLINKS
        | RESOLVE_BENEATH
        | RESOLVE_IN_ROOT
        | RESOLVE_CACHED;
    if resolve & !known != 0
        || resolve & (RESOLVE_BENEATH | RESOLVE_IN_ROOT) == RESOLVE_BENEATH | RESOLVE_IN_ROOT
    {
        return Err(Errno::EINVAL);
    }
    // キャッシュだけでは、作ったり切り詰めたりできない(Linux は EAGAIN で「普通にやり直して」と返す)
    if resolve & RESOLVE_CACHED != 0
        && flags & (O_CREAT as u64 | O_TRUNC as u64 | O_TMPFILE_BIT) != 0
    {
        return Err(Errno::EAGAIN);
    }
    let rules = vfs::Resolve {
        no_xdev: resolve & RESOLVE_NO_XDEV != 0,
        no_magiclinks: resolve & RESOLVE_NO_MAGICLINKS != 0,
        no_symlinks: resolve & RESOLVE_NO_SYMLINKS != 0,
        beneath: resolve & RESOLVE_BENEATH != 0,
        in_root: resolve & RESOLVE_IN_ROOT != 0,
    };
    let raw_path = p.mem.read_cstr(VirtAddr(path), PATH_MAX)?;
    let raw_path = core::str::from_utf8(&raw_path).map_err(|_| Errno::EINVAL)?;
    if raw_path.is_empty() {
        return Err(Errno::ENOENT);
    }
    let dir = dir_of(p, dirfd)?;
    // 最後の要素は、O_NOFOLLOW のときと、O_CREAT | O_EXCL(リンクの先に作らない)のときは追わない
    let excl = flags & (O_CREAT | O_EXCL) as u64 == (O_CREAT | O_EXCL) as u64;
    let follow_last = flags & 0o100000 == 0 && !excl;
    let resolved = p.vfs.resolve_scoped(&dir, raw_path, follow_last, rules)?;
    open_path(p, resolved, flags as u32, mode)
}

const AT_REMOVEDIR: u64 = 0x200;

/// mkdirat(dirfd, path, mode)
/// mount の flags
const MS_REMOUNT: u64 = 32;
const MS_BIND: u64 = 4096;
const MS_MOVE: u64 = 8192;

/// 文字列の引数(NUL まで。UTF-8 でなければ EINVAL)
fn str_arg(p: &mut Process, ptr: u64) -> Result<alloc::string::String, Errno> {
    let raw = p.mem.read_cstr(VirtAddr(ptr), PATH_MAX)?;
    alloc::string::String::from_utf8(raw).map_err(|_| Errno::EINVAL)
}

/// mount(source, target, fstype, flags, data):`target` のディレクトリに、種類 `fstype` の
/// ファイルシステムをつなぐ。root だけ(Linux の CAP_SYS_ADMIN)。
/// - 種類は登録表(`fs::types`)から引く。知らなければ ENODEV
/// - ブロックデバイスを使う種類は `source`(`/dev/vda2`)を開く。もうマウントしているデバイスは
///   EBUSY(同じ ext2 を 2 つ開くと、互いの書き込みを知らずに壊すため)
/// - MS_REMOUNT(設定のつけ直し)は受け付けて何もしない。bind と move はまだない(EINVAL)。
///   `data`(オプションの文字列)は見ない
pub fn mount(
    p: &mut Process,
    source: u64,
    target: u64,
    fstype: u64,
    flags: u64,
) -> Result<u64, Errno> {
    if p.cred.euid != 0 {
        return Err(Errno::EPERM);
    }
    let target = path_arg(p, AT_FDCWD as u64, target)?;
    let target = p.vfs.resolve_path(&target, true)?;
    if p.vfs.lookup(&target)?.stat().kind != FileKind::Directory {
        return Err(Errno::ENOTDIR);
    }
    if flags & MS_REMOUNT != 0 {
        return Ok(0);
    }
    if flags & (MS_BIND | MS_MOVE) != 0 {
        return Err(Errno::EINVAL);
    }
    let fstype = str_arg(p, fstype)?;
    let kind = crate::fs::types::find(&fstype)?;
    let source = if source == 0 {
        alloc::string::String::from("none")
    } else {
        str_arg(p, source)?
    };
    if !kind.nodev && crate::fs::is_mounted_source(&source) {
        return Err(Errno::EBUSY);
    }
    let fs = (kind.open)(&source)?;
    p.vfs.mount(&target, fs);
    crate::fs::record_mount(&source, &target, &fstype);
    Ok(0)
}

/// umount2(target, flags):マウントを外す。外す前に、書いていないものをディスクに書く。
/// マウントポイントでなければ EINVAL、ルートや下にマウントがあるものは EBUSY。
/// (Linux は開いているファイルがあっても EBUSY にするが、ここではまだ数えていない。
/// 開いたままのファイルは、外したあとも読み書きできる)
pub fn umount2(p: &mut Process, target: u64, _flags: u64) -> Result<u64, Errno> {
    if p.cred.euid != 0 {
        return Err(Errno::EPERM);
    }
    let target = path_arg(p, AT_FDCWD as u64, target)?;
    let target = p.vfs.resolve_path(&target, true)?;
    let fs = p.vfs.unmount(&target)?;
    crate::fs::forget_mount(&target);
    fs.commit()?;
    fs.sync()?;
    crate::block::sync_all()?;
    Ok(0)
}

pub fn mkdirat(p: &mut Process, dirfd: u64, path: u64, mode: u64) -> Result<u64, Errno> {
    let path = path_arg(p, dirfd, path)?;
    p.vfs.mkdir(&path, mode as u32 & 0o7777 & !p.umask())?;
    own_new(p, &*p.vfs.lookup_nofollow(&path)?, &path)?;
    Ok(0)
}

/// unlinkat(dirfd, path, flags)
pub fn unlinkat(p: &mut Process, dirfd: u64, path: u64, flags: u64) -> Result<u64, Errno> {
    let path = path_arg(p, dirfd, path)?;
    may_remove(p, &path)?;
    p.vfs.unlink(&path, flags & AT_REMOVEDIR != 0)?;
    Ok(0)
}

/// `path` の名前を消す(動かす・置き換える)前の確かめ。親ディレクトリに書き込みとたどる権限が要る。
/// 親にスティッキービット(0o1000、/tmp の 1777 など)があれば、消せるのはファイルの持ち主、
/// ディレクトリの持ち主、root だけ(EPERM)
fn may_remove(p: &Process, path: &str) -> Result<(), Errno> {
    const S_ISVTX: u32 = 0o1000;
    let dir = p.vfs.lookup(&vfs::normalize(path, ".."))?.stat();
    p.cred.check(&dir, Access::WRITE | Access::EXEC)?;
    if dir.mode & S_ISVTX != 0 && p.cred.euid != 0 {
        let file = p.vfs.lookup_nofollow(path)?.stat();
        if p.cred.euid != file.uid && p.cred.euid != dir.uid {
            return Err(Errno::EPERM);
        }
    }
    Ok(())
}

/// linkat(olddirfd, old, newdirfd, new, flags)。AT_SYMLINK_FOLLOW なら old のリンクを追う
pub fn linkat(
    p: &mut Process,
    olddirfd: u64,
    old: u64,
    newdirfd: u64,
    new: u64,
    flags: u64,
) -> Result<u64, Errno> {
    const AT_SYMLINK_FOLLOW: u64 = 0x400;
    if flags & !AT_SYMLINK_FOLLOW != 0 {
        return Err(Errno::EINVAL);
    }
    let old = path_arg(p, olddirfd, old)?;
    let new = path_arg(p, newdirfd, new)?;
    let dir = p.vfs.lookup(&vfs::normalize(&new, ".."))?;
    p.cred.check(&dir.stat(), Access::WRITE | Access::EXEC)?;
    p.vfs.link(&old, &new, flags & AT_SYMLINK_FOLLOW != 0)?;
    Ok(0)
}

/// renameat2(olddirfd, old, newdirfd, new, flags)。flags は RENAME_NOREPLACE だけ。
/// 両方の親ディレクトリに、書き込みとたどる(実行)権限が要る。
pub fn renameat2(
    p: &mut Process,
    olddirfd: u64,
    old: u64,
    newdirfd: u64,
    new: u64,
    flags: u64,
) -> Result<u64, Errno> {
    const RENAME_NOREPLACE: u64 = 1;
    if flags & !RENAME_NOREPLACE != 0 {
        return Err(Errno::EINVAL);
    }
    let old = path_arg(p, olddirfd, old)?;
    let new = path_arg(p, newdirfd, new)?;
    may_remove(p, &old)?;
    let new_dir = p.vfs.lookup(&vfs::normalize(&new, ".."))?;
    p.cred
        .check(&new_dir.stat(), Access::WRITE | Access::EXEC)?;
    if p.vfs.lookup_nofollow(&new).is_ok() {
        // 置き換えられる側も、名前を消すのと同じ
        may_remove(p, &new)?;
    }
    p.vfs.rename(&old, &new, flags & RENAME_NOREPLACE != 0)?;
    Ok(0)
}

/// ftruncate(fd, length)
pub fn ftruncate(p: &mut Process, fd: u64, len: u64) -> Result<u64, Errno> {
    let f = p.fds.get(fd)?;
    if !f.writable() {
        return Err(Errno::EINVAL);
    }
    f.file.truncate(len)?;
    notify_file(&f, crate::fs::inotify::IN_MODIFY);
    Ok(0)
}

/// getdents64(fd, dirp, count):ディレクトリの中身を `struct linux_dirent64` の並びで返す。
/// 読む位置(`OpenFile::offset`)は項目の番号。0 と 1 は `.` と `..`。
pub fn getdents64(p: &mut Process, fd: u64, buf: u64, count: u64) -> Result<u64, Errno> {
    let f = p.fds.get(fd)?;
    if f.file.stat().kind != FileKind::Directory {
        return Err(Errno::ENOTDIR);
    }
    let path = f.path.clone().ok_or(Errno::EBADF)?;
    let mut index = *f.offset.lock() as usize;
    let mut snapshot = f.dir_snapshot.lock();
    // 位置 0(開いたばかり、lseek 0、rewinddir)なら、一覧を読み直して取っておく
    if index == 0 || snapshot.is_none() {
        *snapshot = Some(list_dir(p, &path)?);
    }
    let entries = snapshot.as_ref().expect("just set");
    let mut out = alloc::vec::Vec::new();
    while let Some(e) = entries.get(index) {
        // d_ino(8) d_off(8) d_reclen(2) d_type(1) 名前 NUL、8 バイト境界に切り上げ
        let reclen = (19 + e.name.len() + 1).div_ceil(8) * 8;
        if out.len() + reclen > count as usize {
            if out.is_empty() {
                return Err(Errno::EINVAL); // 1 項目も入らない
            }
            break;
        }
        let d_type: u8 = match e.kind {
            FileKind::Directory => 4,
            FileKind::Regular => 8,
            FileKind::CharDevice => 2,
            FileKind::Fifo => 1,
            FileKind::Symlink => 10,
            FileKind::Socket => 12,
        };
        out.extend_from_slice(&e.ino.to_le_bytes());
        out.extend_from_slice(&((index + 1) as u64).to_le_bytes());
        out.extend_from_slice(&(reclen as u16).to_le_bytes());
        out.push(d_type);
        out.extend_from_slice(e.name.as_bytes());
        out.resize(out.len() + (reclen - 19 - e.name.len()), 0);
        index += 1;
    }
    drop(snapshot);
    p.mem.copy_to_user(VirtAddr(buf), &out)?;
    *f.offset.lock() = index as u64;
    Ok(out.len() as u64)
}

/// ディレクトリの一覧(`.` と `..` を先に)
fn list_dir(p: &Process, path: &str) -> Result<alloc::vec::Vec<vfs::DirEntry>, Errno> {
    let mut entries = alloc::vec![
        vfs::DirEntry {
            name: alloc::string::String::from("."),
            kind: FileKind::Directory,
            ino: 1
        },
        vfs::DirEntry {
            name: alloc::string::String::from(".."),
            kind: FileKind::Directory,
            ino: 1
        },
    ];
    entries.extend(p.vfs.readdir(path)?);
    Ok(entries)
}

fn readable(p: &Process, fd: u64) -> Result<Arc<OpenFile>, Errno> {
    let f = p.fds.get(fd)?;
    if f.readable() {
        Ok(f)
    } else {
        Err(Errno::EBADF)
    }
}

fn writable(p: &Process, fd: u64) -> Result<Arc<OpenFile>, Errno> {
    let f = p.fds.get(fd)?;
    if f.writable() {
        Ok(f)
    } else {
        Err(Errno::EBADF)
    }
}

/// ファイルから読んでユーザーの `buf` に写す。位置を進める。
fn read_into(p: &mut Process, f: &OpenFile, buf: u64, count: u64) -> Result<u64, Errno> {
    let mut chunk = vec![0u8; CHUNK.min(count as usize)];
    let mut done = 0;
    while done < count {
        let want = (count - done).min(CHUNK as u64) as usize;
        let offset = *f.offset.lock();
        let n = match f
            .file
            .read_with(offset, &mut chunk[..want], f.nonblocking())
        {
            Ok(n) => n,
            // もう読めた分があれば、それを返す(待たないときの EAGAIN も)
            Err(_) if done > 0 => break,
            Err(e) => return Err(e),
        };
        if n == 0 {
            break;
        }
        p.mem.copy_to_user(VirtAddr(buf + done), &chunk[..n])?;
        *f.offset.lock() = offset + n as u64;
        done += n as u64;
        if n < want {
            break;
        }
    }
    if done > 0 {
        notify_file(f, crate::fs::inotify::IN_ACCESS);
    }
    Ok(done)
}

/// 開いたファイルの今の位置に `data` を書き、位置を進める(追記なら終わりから)。書けた数
fn write_at_position(f: &OpenFile, data: &[u8]) -> Result<usize, Errno> {
    // 追記なら、書く直前のファイルの終わりから(ほかの fd が伸ばしていても、その後ろに)
    if f.append.load(core::sync::atomic::Ordering::Relaxed) {
        *f.offset.lock() = f.file.stat().size;
    }
    let offset = *f.offset.lock();
    let written = f.file.write_with(offset, data, f.nonblocking())?;
    *f.offset.lock() = offset + written as u64;
    Ok(written)
}

/// ユーザーの `buf` からファイルに書く。位置を進める。
fn write_from(p: &mut Process, f: &OpenFile, buf: u64, count: u64) -> Result<u64, Errno> {
    let mut chunk = vec![0u8; CHUNK.min(count as usize)];
    let mut done = 0;
    while done < count {
        let n = (count - done).min(CHUNK as u64) as usize;
        p.mem
            .copy_from_user(VirtAddr(buf + done), &mut chunk[..n])?;
        let written = match write_at_position(f, &chunk[..n]) {
            Ok(w) => w,
            Err(_) if done > 0 => break,
            Err(e) => return Err(e),
        };
        done += written as u64;
        if written < n {
            break;
        }
    }
    if done > 0 {
        notify_file(f, crate::fs::inotify::IN_MODIFY);
    }
    Ok(done)
}

/// read(fd, buf, count)
pub fn read(p: &mut Process, fd: u64, buf: u64, count: u64) -> Result<u64, Errno> {
    let f = readable(p, fd)?;
    check_tty_read(p, &f)?;
    read_into(p, &f, buf, count)
}

/// 制御端末を読むのが背面のジョブなら、グループに SIGTTIN を送って EINTR(ユーザーに戻るときに
/// 止まり、前面に戻されて続いたら読み直す)。SIGTTIN を無視・ブロックしていれば EIO
fn check_tty_read(p: &Process, f: &OpenFile) -> Result<(), Errno> {
    use crate::signal::{Disposition, SIGTTIN, bit};
    let Some(jobs) = f.file.job_control() else {
        return Ok(());
    };
    let Some((pgrp, sid)) = PROCESSES.job_of(p.tgid) else {
        return Ok(());
    };
    let ttin_off = p.sig_blocked & bit(SIGTTIN) != 0
        || p.sig_actions.lock().disposition(SIGTTIN) == Disposition::Ignore;
    let check = jobs.lock().check_read(sid, pgrp, ttin_off);
    match check {
        crate::tty::ReadCheck::Allowed => Ok(()),
        crate::tty::ReadCheck::Eio => Err(Errno::EIO),
        crate::tty::ReadCheck::StopWithSigttin => {
            for member in PROCESSES.members_of(pgrp) {
                let _ = PROCESSES.send_group(member, SIGTTIN);
            }
            Err(Errno::EINTR)
        }
    }
}

/// pty の ioctl:番号(TIOCGPTN)、ロック(TIOCSPTLCK)、窓の大きさ(TIOCGWINSZ / TIOCSWINSZ)。
/// pty でなければ None
fn pty_ioctl(p: &mut Process, f: &OpenFile, cmd: u64, arg: u64) -> Option<Result<u64, Errno>> {
    const TIOCSWINSZ: u64 = 0x5414;
    const TIOCGPTN: u64 = 0x8004_5430;
    const TIOCSPTLCK: u64 = 0x4004_5431;
    let pty = crate::pty::pty_of(&*f.file)?;
    let master = crate::pty::is_master(&*f.file);
    Some(match cmd {
        TIOCGPTN if master => p
            .mem
            .copy_to_user(VirtAddr(arg), &pty.index().to_le_bytes())
            .map(|_| 0),
        TIOCSPTLCK if master => (|| {
            let mut raw = [0u8; 4];
            p.mem.copy_from_user(VirtAddr(arg), &mut raw)?;
            pty.set_locked(i32::from_le_bytes(raw) != 0);
            Ok(0)
        })(),
        TIOCGPTN | TIOCSPTLCK => Err(Errno::ENOTTY),
        TIOCGWINSZ => {
            let bytes: vec::Vec<u8> = pty.winsize().iter().flat_map(|v| v.to_le_bytes()).collect();
            p.mem.copy_to_user(VirtAddr(arg), &bytes).map(|_| 0)
        }
        TIOCSWINSZ => (|| {
            let mut raw = [0u8; 8];
            p.mem.copy_from_user(VirtAddr(arg), &mut raw)?;
            let ws = core::array::from_fn(|i| u16::from_le_bytes([raw[i * 2], raw[i * 2 + 1]]));
            pty.set_winsize(ws);
            Ok(0)
        })(),
        _ => return None,
    })
}

/// 端末のジョブ制御の ioctl。端末でなければ None
fn tty_job_ioctl(p: &mut Process, f: &OpenFile, cmd: u64, arg: u64) -> Option<Result<u64, Errno>> {
    const TIOCSCTTY: u64 = 0x540E;
    const TIOCGPGRP: u64 = 0x540F;
    const TIOCSPGRP: u64 = 0x5410;
    const TIOCNOTTY: u64 = 0x5422;
    const TIOCGSID: u64 = 0x5429;
    let jobs = f.file.job_control()?;
    let (pgrp, sid) = PROCESSES.job_of(p.tgid).unwrap_or((p.tgid, p.tgid));
    let put_int = |p: &mut Process, v: u32| {
        p.mem
            .copy_to_user(VirtAddr(arg), &(v as i32).to_le_bytes())
            .map(|_| 0)
    };
    Some(match cmd {
        TIOCSCTTY => jobs.lock().take(sid, pgrp, sid == p.tgid).map(|_| 0),
        TIOCNOTTY => {
            let mut j = jobs.lock();
            if j.session() == Some(sid) {
                j.release(sid);
                Ok(0)
            } else {
                Err(Errno::ENOTTY)
            }
        }
        TIOCGPGRP => {
            let fg = jobs.lock().foreground(sid);
            fg.and_then(|fg| put_int(p, fg))
        }
        TIOCGSID => match jobs.lock().session() {
            Some(s) if s == sid => put_int(p, s),
            _ => Err(Errno::ENOTTY),
        },
        TIOCSPGRP => (|| {
            let mut raw = [0u8; 4];
            p.mem.copy_from_user(VirtAddr(arg), &mut raw)?;
            let want = i32::from_le_bytes(raw);
            if want < 0 {
                return Err(Errno::EINVAL);
            }
            let want = want as crate::process::Pid;
            let session = PROCESSES
                .members_of(want)
                .first()
                .and_then(|&m| PROCESSES.job_of(m))
                .map(|(_, s)| s);
            jobs.lock().set_foreground(sid, want, session).map(|_| 0)
        })(),
        _ => return None,
    })
}

/// write(fd, buf, count)
pub fn write(p: &mut Process, fd: u64, buf: u64, count: u64) -> Result<u64, Errno> {
    let f = writable(p, fd)?;
    write_from(p, &f, buf, count)
}

/// ユーザーの iovec 配列(`{ base: u64, len: u64 }` の並び)を読む。
pub(super) fn iovecs(p: &mut Process, iov: u64, count: u64) -> Result<vec::Vec<(u64, u64)>, Errno> {
    if count > 1024 {
        return Err(Errno::EINVAL);
    }
    let mut raw = vec![0u8; count as usize * 16];
    p.mem.copy_from_user(VirtAddr(iov), &mut raw)?;
    Ok(raw
        .chunks(16)
        .map(|c| {
            let w = |i: usize| u64::from_le_bytes(c[i..i + 8].try_into().unwrap());
            (w(0), w(8))
        })
        .collect())
}

/// readv(fd, iov, iovcnt)
pub fn readv(p: &mut Process, fd: u64, iov: u64, count: u64) -> Result<u64, Errno> {
    let f = readable(p, fd)?;
    check_tty_read(p, &f)?;
    let mut total = 0;
    for (base, len) in iovecs(p, iov, count)? {
        let n = read_into(p, &f, base, len)?;
        total += n;
        if n < len {
            break;
        }
    }
    Ok(total)
}

/// writev(fd, iov, iovcnt)
pub fn writev(p: &mut Process, fd: u64, iov: u64, count: u64) -> Result<u64, Errno> {
    let f = writable(p, fd)?;
    let mut total = 0;
    for (base, len) in iovecs(p, iov, count)? {
        total += write_from(p, &f, base, len)?;
    }
    Ok(total)
}

/// lseek(fd, offset, whence)
pub fn lseek(p: &mut Process, fd: u64, offset: i64, whence: u64) -> Result<u64, Errno> {
    let f = p.fds.get(fd)?;
    let st = f.file.stat();
    // ディレクトリの位置は getdents64 の何項目目か(d_off と同じ)。rewinddir と seekdir が使う
    if !matches!(st.kind, FileKind::Regular | FileKind::Directory) {
        return Err(Errno::ESPIPE);
    }
    let mut pos = f.offset.lock();
    let base = match whence {
        0 => 0,
        1 => *pos as i64,
        2 => st.size as i64,
        _ => return Err(Errno::EINVAL),
    };
    let new = base
        .checked_add(offset)
        .filter(|&n| n >= 0)
        .ok_or(Errno::EINVAL)?;
    *pos = new as u64;
    Ok(new as u64)
}

/// Linux AArch64 の `struct stat`(128 バイト)を作る。
fn stat_bytes(st: &Stat) -> [u8; 128] {
    let mut b = [0u8; 128];
    let kind = match st.kind {
        FileKind::Regular => 0o100000,
        FileKind::Directory => 0o040000,
        FileKind::CharDevice => 0o020000,
        FileKind::Fifo => 0o010000,
        FileKind::Symlink => 0o120000,
        FileKind::Socket => 0o140000,
    };
    b[8..16].copy_from_slice(&st.ino.to_le_bytes()); // st_ino
    // st_atim、st_mtim、st_ctim(それぞれ秒 8 バイト + ナノ秒 8 バイト)
    for (at, t) in [(72, st.atime), (88, st.mtime), (104, st.ctime)] {
        b[at..at + 8].copy_from_slice(&t.sec.to_le_bytes());
        b[at + 8..at + 16].copy_from_slice(&(t.nsec as u64).to_le_bytes());
    }
    b[16..20].copy_from_slice(&(kind | st.mode).to_le_bytes()); // st_mode
    b[20..24].copy_from_slice(&st.nlink.max(1).to_le_bytes()); // st_nlink
    b[24..28].copy_from_slice(&st.uid.to_le_bytes()); // st_uid
    b[28..32].copy_from_slice(&st.gid.to_le_bytes()); // st_gid
    b[48..56].copy_from_slice(&st.size.to_le_bytes()); // st_size
    b[56..60].copy_from_slice(&4096u32.to_le_bytes()); // st_blksize
    b[64..72].copy_from_slice(&st.size.div_ceil(512).to_le_bytes()); // st_blocks
    b
}

/// fstat(fd, statbuf)
pub fn fstat(p: &mut Process, fd: u64, buf: u64) -> Result<u64, Errno> {
    let f = p.fds.get(fd)?;
    let mut b = stat_bytes(&f.file.stat());
    // st_dev:開いたときのパスのファイルシステム(パイプなどパスのないものは 0)
    if let Some(dev) = f
        .path
        .as_ref()
        .and_then(|path| p.vfs.device_of(path, true).ok())
    {
        b[0..8].copy_from_slice(&dev.to_le_bytes());
    }
    p.mem.copy_to_user(VirtAddr(buf), &b)?;
    Ok(0)
}

const AT_SYMLINK_NOFOLLOW: u64 = 0x100;

/// `dirfd` と `path` が指すファイルの (Stat, st_dev)。`fstatat` と `statx` が使う。
/// AT_EMPTY_PATH で空のパスなら `dirfd` そのもの、AT_SYMLINK_NOFOLLOW なら最後のリンクを追わない
fn stat_at(p: &mut Process, dirfd: u64, path: u64, flags: u64) -> Result<(Stat, u64), Errno> {
    if flags & AT_EMPTY_PATH != 0
        && p.mem
            .read_cstr(VirtAddr(path), 1)
            .is_ok_and(|s| s.is_empty())
    {
        let f = p.fds.get(dirfd)?;
        // st_dev:開いたときのパスのファイルシステム(パイプなどパスのないものは 0)
        let dev = f
            .path
            .as_ref()
            .and_then(|path| p.vfs.device_of(path, true).ok())
            .unwrap_or(0);
        return Ok((f.file.stat(), dev));
    }
    let path = path_arg(p, dirfd, path)?;
    let follow = flags & AT_SYMLINK_NOFOLLOW == 0;
    let file = if follow {
        p.vfs.lookup(&path)?
    } else {
        p.vfs.lookup_nofollow(&path)?
    };
    // st_dev:どのファイルシステムか(df や find -xdev が見分けに使う)
    Ok((file.stat(), p.vfs.device_of(&path, follow)?))
}

/// newfstatat(dirfd, path, statbuf, flags)
pub fn newfstatat(
    p: &mut Process,
    dirfd: u64,
    path: u64,
    buf: u64,
    flags: u64,
) -> Result<u64, Errno> {
    let (st, dev) = stat_at(p, dirfd, path, flags)?;
    let mut b = stat_bytes(&st);
    b[0..8].copy_from_slice(&dev.to_le_bytes());
    p.mem.copy_to_user(VirtAddr(buf), &b)?;
    Ok(0)
}

/// statx の、いつも埋める項目(STATX_BASIC_STATS:種類、権限、リンク数、持ち主、時刻 3 つ、
/// inode、大きさ、ブロック数)。作った時刻(STATX_BTIME)などは持っていないので返さない
const STATX_BASIC_STATS: u32 = 0x7ff;
/// 将来のために予約された mask のビット
const STATX_RESERVED: u32 = 0x8000_0000;
/// 同期の種類(AT_STATX_FORCE_SYNC と AT_STATX_DONT_SYNC)。両方は EINVAL
const AT_STATX_SYNC_TYPE: u64 = 0x6000;
/// 自動マウントをしない(Pi-OS に自動マウントはないので、受け取るだけ)
const AT_NO_AUTOMOUNT: u64 = 0x800;

/// statx(dirfd, path, flags, mask, statxbuf)。`struct statx`(256 バイト)を書く。
/// Pi-OS はいつも基本の項目を全部埋め、`stx_mask` でそれを知らせる(Linux も頼まれていない項目を
/// 埋めてよい)
pub fn statx(
    p: &mut Process,
    dirfd: u64,
    path: u64,
    flags: u64,
    mask: u64,
    buf: u64,
) -> Result<u64, Errno> {
    if flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH | AT_STATX_SYNC_TYPE | AT_NO_AUTOMOUNT) != 0
        || flags & AT_STATX_SYNC_TYPE == AT_STATX_SYNC_TYPE
        || mask as u32 & STATX_RESERVED != 0
    {
        return Err(Errno::EINVAL);
    }
    let (st, dev) = stat_at(p, dirfd, path, flags)?;
    p.mem.copy_to_user(VirtAddr(buf), &statx_bytes(&st, dev))?;
    Ok(0)
}

/// `struct statx` を作る
fn statx_bytes(st: &Stat, dev: u64) -> [u8; 256] {
    let mut b = [0u8; 256];
    let old = stat_bytes(st);
    let mut put = |at: usize, bytes: &[u8]| b[at..at + bytes.len()].copy_from_slice(bytes);
    put(0, &STATX_BASIC_STATS.to_le_bytes()); // stx_mask
    put(4, &old[56..60]); // stx_blksize
    put(16, &old[20..24]); // stx_nlink
    put(20, &old[24..32]); // stx_uid、stx_gid
    put(28, &old[16..18]); // stx_mode(16 ビット)
    put(32, &old[8..16]); // stx_ino
    put(40, &old[48..56]); // stx_size
    put(48, &old[64..72]); // stx_blocks
    // 時刻(秒 8 バイト + ナノ秒 4 バイト + 4 バイトの空き):atime、(btime は 80)、ctime、mtime
    for (at, t) in [(64, st.atime), (96, st.ctime), (112, st.mtime)] {
        put(at, &t.sec.to_le_bytes());
        put(at + 8, &t.nsec.to_le_bytes());
    }
    // st_dev を major と minor に分ける(Linux の new_encode_dev の逆)
    let (major, minor) = (
        ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff),
        (dev & 0xff) | ((dev >> 12) & !0xff),
    );
    put(136, &(major as u32).to_le_bytes()); // stx_dev_major
    put(140, &(minor as u32).to_le_bytes()); // stx_dev_minor
    b
}

/// ioctl(fd, cmd, arg)。端末の設定(termios)と大きさの問い合わせ。
pub fn ioctl(p: &mut Process, fd: u64, cmd: u64, arg: u64) -> Result<u64, Errno> {
    let f = p.fds.get(fd)?;
    // どのファイルにも効くもの
    const FIONBIO: u64 = 0x5421;
    const FIONCLEX: u64 = 0x5450;
    const FIOCLEX: u64 = 0x5451;
    const FIONREAD: u64 = 0x541b;
    match cmd {
        FIONBIO => {
            // 引数は int へのポインタ。0 でなければ非ブロッキングに(fcntl の O_NONBLOCK と同じ)
            let mut raw = [0u8; 4];
            p.mem.copy_from_user(VirtAddr(arg), &mut raw)?;
            f.set_nonblocking(i32::from_le_bytes(raw) != 0);
            return Ok(0);
        }
        FIOCLEX | FIONCLEX => {
            p.fds.set_cloexec(fd, cmd == FIOCLEX)?;
            return Ok(0);
        }
        FIONREAD
            if let Some(i) = f
                .file
                .as_any()
                .and_then(|a| a.downcast_ref::<crate::fs::inotify::Inotify>()) =>
        {
            let n = i.pending_bytes() as i32;
            p.mem.copy_to_user(VirtAddr(arg), &n.to_le_bytes())?;
            return Ok(0);
        }
        _ => {}
    }
    if !f.file.is_tty() {
        return Err(Errno::ENOTTY);
    }
    if let Some(r) = tty_job_ioctl(p, &f, cmd, arg) {
        return r;
    }
    if let Some(r) = pty_ioctl(p, &f, cmd, arg) {
        return r;
    }
    match cmd {
        TCGETS => {
            let t = f.file.termios().ok_or(Errno::ENOTTY)?;
            p.mem.copy_to_user(VirtAddr(arg), &t.to_bytes())?;
            Ok(0)
        }
        TCSETS | TCSETSW | TCSETSF => {
            let mut b = [0u8; TERMIOS_SIZE];
            p.mem.copy_from_user(VirtAddr(arg), &mut b)?;
            f.file.set_termios(Termios::from_bytes(&b))?;
            Ok(0)
        }
        TIOCGWINSZ => {
            // struct winsize { rows, cols, xpixel, ypixel }(各 u16)
            let ws: [u16; 4] = [24, 80, 0, 0];
            let bytes: vec::Vec<u8> = ws.iter().flat_map(|v| v.to_le_bytes()).collect();
            p.mem.copy_to_user(VirtAddr(arg), &bytes)?;
            Ok(0)
        }
        _ => Err(Errno::ENOTTY),
    }
}

/// getcwd(buf, size)。戻り値は NUL を含む長さ。
pub fn getcwd(p: &mut Process, buf: u64, size: u64) -> Result<u64, Errno> {
    let mut bytes = p.cwd().into_bytes();
    bytes.push(0);
    if bytes.len() as u64 > size {
        return Err(Errno::ERANGE);
    }
    p.mem.copy_to_user(VirtAddr(buf), &bytes)?;
    Ok(bytes.len() as u64)
}

/// readlinkat(dirfd, path, buf, size)。シンボリックリンクはまだないので、あるパスなら EINVAL。
pub fn readlinkat(
    p: &mut Process,
    dirfd: u64,
    path: u64,
    buf: u64,
    len: u64,
) -> Result<u64, Errno> {
    let path = path_arg(p, dirfd, path)?;
    let target = p.vfs.lookup_nofollow(&path)?.readlink()?;
    // NUL は付けず、入りきらなければ切り詰める
    let n = target.len().min(len as usize);
    p.mem.copy_to_user(VirtAddr(buf), &target.as_bytes()[..n])?;
    Ok(n as u64)
}

/// chmod の共通部分:持ち主か root だけが変えられる
fn change_mode(p: &Process, file: &dyn vfs::File, mode: u64) -> Result<u64, Errno> {
    if p.cred.euid != 0 && p.cred.euid != file.stat().uid {
        return Err(Errno::EPERM);
    }
    file.set_mode(mode as u32 & 0o7777)?;
    Ok(0)
}

/// chown の共通部分:root だけが変えられる。-1(u32::MAX)はその値を変えない
fn change_owner(p: &Process, file: &dyn vfs::File, uid: u64, gid: u64) -> Result<u64, Errno> {
    if p.cred.euid != 0 {
        return Err(Errno::EPERM);
    }
    let st = file.stat();
    let pick = |v: u64, old: u32| if v as u32 == u32::MAX { old } else { v as u32 };
    file.set_owner(pick(uid, st.uid), pick(gid, st.gid))?;
    Ok(0)
}

/// `struct statfs`(120 バイト)
fn statfs_bytes(st: &vfs::StatFs) -> [u8; 120] {
    let mut b = [0u8; 120];
    let fields = [
        st.kind,
        st.block_size,
        st.blocks,
        st.free_blocks,
        st.avail_blocks,
        st.files,
        st.free_files,
        0, // f_fsid
        st.name_max,
        st.block_size, // f_frsize
    ];
    for (i, v) in fields.iter().enumerate() {
        b[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
    }
    b
}

/// statfs(path, buf)
pub fn statfs(p: &mut Process, path: u64, buf: u64) -> Result<u64, Errno> {
    let path = path_arg(p, AT_FDCWD as u64, path)?;
    let st = p.vfs.statfs(&path)?;
    p.mem.copy_to_user(VirtAddr(buf), &statfs_bytes(&st))?;
    Ok(0)
}

/// fstatfs(fd, buf):fd を開いたときのパスで調べる(パスのないもの:パイプなどは種類 0)
pub fn fstatfs(p: &mut Process, fd: u64, buf: u64) -> Result<u64, Errno> {
    let f = p.fds.get(fd)?;
    let st = match &f.path {
        Some(path) => p.vfs.statfs(path)?,
        None => vfs::StatFs::of_kind(0),
    };
    p.mem.copy_to_user(VirtAddr(buf), &statfs_bytes(&st))?;
    Ok(0)
}

/// fchmodat(dirfd, path, mode, flags)
pub fn fchmodat(p: &mut Process, dirfd: u64, path: u64, mode: u64) -> Result<u64, Errno> {
    let path = path_arg(p, dirfd, path)?;
    let file = p.vfs.lookup(&path)?;
    change_mode(p, &*file, mode)?;
    notify_path(p, &path, true, crate::fs::inotify::IN_ATTRIB);
    Ok(0)
}

/// fchmod(fd, mode)
pub fn fchmod(p: &mut Process, fd: u64, mode: u64) -> Result<u64, Errno> {
    let f = p.fds.get(fd)?;
    change_mode(p, &*f.file, mode)?;
    notify_file(&f, crate::fs::inotify::IN_ATTRIB);
    Ok(0)
}

/// fchownat(dirfd, path, uid, gid, flags)。AT_SYMLINK_NOFOLLOW ならリンクそのもの(lchown)
pub fn fchownat(
    p: &mut Process,
    dirfd: u64,
    path: u64,
    uid: u64,
    gid: u64,
    flags: u64,
) -> Result<u64, Errno> {
    const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
    let path = path_arg(p, dirfd, path)?;
    let follow = flags & AT_SYMLINK_NOFOLLOW == 0;
    let file = if follow {
        p.vfs.lookup(&path)?
    } else {
        p.vfs.lookup_nofollow(&path)?
    };
    change_owner(p, &*file, uid, gid)?;
    notify_path(p, &path, follow, crate::fs::inotify::IN_ATTRIB);
    Ok(0)
}

/// fchown(fd, uid, gid)
pub fn fchown(p: &mut Process, fd: u64, uid: u64, gid: u64) -> Result<u64, Errno> {
    let f = p.fds.get(fd)?;
    change_owner(p, &*f.file, uid, gid)?;
    notify_file(&f, crate::fs::inotify::IN_ATTRIB);
    Ok(0)
}

/// utimensat(dirfd, path, times, flags)。path が NULL なら dirfd のファイル(futimens)。
/// times が NULL なら両方とも今。ナノ秒が UTIME_NOW なら今、UTIME_OMIT なら変えない。
/// 時刻を指定できるのは持ち主か root。今にするだけなら、書き込める人もよい。
pub fn utimensat(
    p: &mut Process,
    dirfd: u64,
    path: u64,
    times: u64,
    flags: u64,
) -> Result<u64, Errno> {
    const UTIME_NOW: u64 = 0x3fff_ffff;
    const UTIME_OMIT: u64 = 0x3fff_fffe;
    const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
    let follow = flags & AT_SYMLINK_NOFOLLOW == 0;
    // inotify に知らせる先:(開いたファイル | パス)
    let (file, target) = if path == 0 {
        let f = p.fds.get(dirfd)?;
        (f.file.clone(), Err(f))
    } else {
        let path = path_arg(p, dirfd, path)?;
        let file = if follow {
            p.vfs.lookup(&path)?
        } else {
            p.vfs.lookup_nofollow(&path)?
        };
        (file, Ok(path))
    };
    let now = vfs::Timespec::now();
    let mut set = [Some(now), Some(now)];
    let mut explicit = false;
    if times != 0 {
        let mut b = [0u8; 32];
        p.mem.copy_from_user(VirtAddr(times), &mut b)?;
        for (i, slot) in set.iter_mut().enumerate() {
            let sec = i64::from_le_bytes(b[i * 16..i * 16 + 8].try_into().unwrap());
            let nsec = u64::from_le_bytes(b[i * 16 + 8..i * 16 + 16].try_into().unwrap());
            *slot = match nsec {
                UTIME_NOW => Some(now),
                UTIME_OMIT => None,
                n if n < 1_000_000_000 => {
                    explicit = true;
                    Some(vfs::Timespec {
                        sec,
                        nsec: n as u32,
                    })
                }
                _ => return Err(Errno::EINVAL),
            };
        }
    }
    let st = file.stat();
    let owner = p.cred.euid == 0 || p.cred.euid == st.uid;
    if !owner {
        if explicit {
            return Err(Errno::EPERM);
        }
        p.cred.check(&st, Access::WRITE)?;
    }
    file.set_times(set[0], set[1])?;
    match target {
        Ok(path) => notify_path(p, &path, follow, crate::fs::inotify::IN_ATTRIB),
        Err(f) => notify_file(&f, crate::fs::inotify::IN_ATTRIB),
    }
    Ok(0)
}

/// 新しく作ったものを、作ったプロセスの持ち主(実効 uid と gid)にする
/// 親ディレクトリに setgid(0o2000)があれば、グループは親のグループにし、
/// 作ったものがディレクトリなら setgid も受け継がせる(共有ディレクトリ)
pub(super) fn own_new(p: &Process, file: &dyn vfs::File, path: &str) -> Result<(), Errno> {
    const S_ISGID: u32 = 0o2000;
    let parent = p.vfs.lookup(&vfs::normalize(path, ".."))?.stat();
    let shared = parent.mode & S_ISGID != 0;
    let gid = if shared { parent.gid } else { p.cred.egid };
    let st = file.stat();
    if (st.uid, st.gid) != (p.cred.euid, gid) {
        file.set_owner(p.cred.euid, gid)?;
    }
    if shared && st.kind == FileKind::Directory {
        file.set_mode(st.mode | S_ISGID)?;
    }
    Ok(())
}

/// mknodat(dirfd, path, mode, dev):名前付きパイプ(S_IFIFO)、ソケット(S_IFSOCK)、普通のファイル。
/// デバイスファイルはまだ作れない(EPERM)
pub fn mknodat(p: &mut Process, dirfd: u64, path: u64, mode: u64) -> Result<u64, Errno> {
    const S_IFMT: u64 = 0o170000;
    const S_IFIFO: u64 = 0o010000;
    const S_IFREG: u64 = 0o100000;
    const S_IFSOCK: u64 = 0o140000;
    let path = path_arg(p, dirfd, path)?;
    let dir = p.vfs.lookup(&vfs::normalize(&path, ".."))?;
    p.cred.check(&dir.stat(), Access::WRITE | Access::EXEC)?;
    let perm = mode as u32 & 0o7777 & !p.umask();
    match mode & S_IFMT {
        S_IFIFO => p.vfs.mknod(&path, FileKind::Fifo, perm)?,
        S_IFSOCK => p.vfs.mknod(&path, FileKind::Socket, perm)?,
        0 | S_IFREG => {
            if p.vfs.lookup_nofollow(&path).is_ok() {
                return Err(Errno::EEXIST);
            }
            drop(p.vfs.create(&path, perm)?);
        }
        _ => return Err(Errno::EPERM),
    }
    own_new(p, &*p.vfs.lookup_nofollow(&path)?, &path)?;
    Ok(0)
}

/// fchdir(fd):開いたディレクトリに移る
pub fn fchdir(p: &mut Process, fd: u64) -> Result<u64, Errno> {
    let f = p.fds.get(fd)?;
    if f.file.stat().kind != FileKind::Directory {
        return Err(Errno::ENOTDIR);
    }
    p.cred.check(&f.file.stat(), Access::EXEC)?;
    p.set_cwd(f.path.clone().ok_or(Errno::ENOTDIR)?);
    Ok(0)
}

/// symlinkat(target, newdirfd, linkpath)
pub fn symlinkat(p: &mut Process, target: u64, dirfd: u64, link: u64) -> Result<u64, Errno> {
    let raw = p.mem.read_cstr(VirtAddr(target), PATH_MAX)?;
    let target = core::str::from_utf8(&raw).map_err(|_| Errno::EINVAL)?;
    if target.is_empty() {
        return Err(Errno::ENOENT);
    }
    let target = alloc::string::String::from(target);
    let link = path_arg(p, dirfd, link)?;
    let dir = p.vfs.lookup(&vfs::normalize(&link, ".."))?;
    p.cred.check(&dir.stat(), Access::WRITE | Access::EXEC)?;
    p.vfs.symlink(&target, &link)?;
    own_new(p, &*p.vfs.lookup_nofollow(&link)?, &link)?;
    Ok(0)
}

/// chdir(path)
pub fn chdir(p: &mut Process, path: u64) -> Result<u64, Errno> {
    let path = path_arg(p, AT_FDCWD as u64, path)?;
    let st = p.vfs.lookup(&path)?.stat();
    if st.kind != FileKind::Directory {
        return Err(Errno::ENOTDIR);
    }
    p.cred.check(&st, Access::EXEC)?;
    p.set_cwd(path);
    Ok(0)
}

const O_CLOEXEC: u64 = 0o2000000;

/// flock(fd, operation):開いたファイルにロックを付ける・外す(LOCK_SH、LOCK_EX、LOCK_UN、LOCK_NB)
pub fn flock(p: &mut Process, fd: u64, op: u64) -> Result<u64, Errno> {
    const LOCK_SH: u64 = 1;
    const LOCK_EX: u64 = 2;
    const LOCK_NB: u64 = 4;
    const LOCK_UN: u64 = 8;
    let f = p.fds.get(fd)?;
    let owner = Arc::as_ptr(&f) as usize;
    // どのファイルか:パスがあれば(ファイルシステム, inode)、なければ実体の場所
    let key = match &f.path {
        Some(path) => (p.vfs.device_of(path, true)?, f.file.stat().ino),
        None => (u64::MAX, Arc::as_ptr(&f.file) as *const () as u64),
    };
    match op & !LOCK_NB {
        LOCK_UN => {
            if f.flock.lock().take().is_some() {
                crate::fs::flock::unlock(key, owner);
            }
        }
        kind @ (LOCK_SH | LOCK_EX) => {
            // 待っているあいだに外したことになるので、印は先に消しておき、取れたら付ける
            f.flock.lock().take();
            crate::fs::flock::lock(key, owner, kind == LOCK_EX, op & LOCK_NB != 0)?;
            *f.flock.lock() = Some(key);
        }
        _ => return Err(Errno::EINVAL),
    }
    Ok(0)
}

/// eventfd2(initval, flags):数え 1 つだけのファイルを作る。
/// flags は EFD_SEMAPHORE(1)、EFD_NONBLOCK(O_NONBLOCK と同じ)、EFD_CLOEXEC(O_CLOEXEC と同じ)
pub fn eventfd2(p: &mut Process, init: u64, flags: u64) -> Result<u64, Errno> {
    const EFD_SEMAPHORE: u64 = 1;
    const EFD_NONBLOCK: u64 = 0o4000;
    if flags & !(EFD_SEMAPHORE | EFD_NONBLOCK | O_CLOEXEC) != 0 {
        return Err(Errno::EINVAL);
    }
    let file = crate::fs::eventfd::EventFd::new(
        init & 0xffff_ffff, // initval は unsigned int
        flags & EFD_SEMAPHORE != 0,
        flags & EFD_NONBLOCK != 0,
    );
    // 待つかどうかは、開いたファイルの O_NONBLOCK で決まる(あとから fcntl で変えられる)
    let status = crate::fs::vfs::O_RDWR | (flags & EFD_NONBLOCK) as u32;
    let fd = p.fds.insert(OpenFile::new(Arc::new(file), status))?;
    if flags & O_CLOEXEC != 0 {
        p.fds.set_cloexec(fd as u64, true)?;
    }
    Ok(fd as u64)
}

/// pipe2(fds, flags):パイプを作り、読む側と書く側の fd を `int fds[2]` に書く。
pub fn pipe2(p: &mut Process, fds: u64, flags: u64) -> Result<u64, Errno> {
    const O_NONBLOCK: u64 = 0o4000;
    if flags & !(O_CLOEXEC | O_NONBLOCK) != 0 {
        return Err(Errno::EINVAL);
    }
    let (reader, writer) = crate::fs::pipe::new();
    let nonblock = (flags & O_NONBLOCK) as u32;
    let r = p
        .fds
        .insert(OpenFile::new(reader, crate::fs::vfs::O_RDONLY | nonblock))?;
    let w = match p
        .fds
        .insert(OpenFile::new(writer, crate::fs::vfs::O_WRONLY | nonblock))
    {
        Ok(w) => w,
        Err(e) => {
            let _ = p.fds.close(r as u64);
            return Err(e);
        }
    };
    let mut b = [0u8; 8];
    b[..4].copy_from_slice(&(r as i32).to_le_bytes());
    b[4..].copy_from_slice(&(w as i32).to_le_bytes());
    if let Err(e) = p.mem.copy_to_user(VirtAddr(fds), &b) {
        let _ = p.fds.close(r as u64);
        let _ = p.fds.close(w as u64);
        return Err(e);
    }
    let cloexec = flags & O_CLOEXEC != 0;
    p.fds.set_cloexec(r as u64, cloexec)?;
    p.fds.set_cloexec(w as u64, cloexec)?;
    Ok(0)
}
const FD_CLOEXEC: u64 = 1;

/// dup(fd)
pub fn dup(p: &mut Process, fd: u64) -> Result<u64, Errno> {
    let f = p.fds.get(fd)?;
    Ok(p.fds.insert(f)? as u64)
}

/// dup3(oldfd, newfd, flags)
pub fn dup3(p: &mut Process, old: u64, new: u64, flags: u64) -> Result<u64, Errno> {
    if old == new {
        return Err(Errno::EINVAL);
    }
    let f = p.fds.get(old)?;
    p.fds.insert_at(new as usize, f)?;
    p.fds.set_cloexec(new, flags & O_CLOEXEC != 0)?;
    Ok(new)
}

/// fcntl(fd, cmd, arg)
pub fn fcntl(p: &mut Process, fd: u64, cmd: u64, arg: u64) -> Result<u64, Errno> {
    const F_DUPFD: u64 = 0;
    const F_GETFD: u64 = 1;
    const F_SETFD: u64 = 2;
    const F_GETFL: u64 = 3;
    const F_SETFL: u64 = 4;
    const F_DUPFD_CLOEXEC: u64 = 1030;
    let f = p.fds.get(fd)?;
    match cmd {
        F_DUPFD | F_DUPFD_CLOEXEC => {
            let new = p.fds.insert_from(arg as usize, f)? as u64;
            p.fds.set_cloexec(new, cmd == F_DUPFD_CLOEXEC)?;
            Ok(new)
        }
        F_GETFD => Ok(if p.fds.is_cloexec(fd) { FD_CLOEXEC } else { 0 }),
        F_SETFD => {
            p.fds.set_cloexec(fd, arg & FD_CLOEXEC != 0)?;
            Ok(0)
        }
        F_GETFL => Ok(f.status_flags() as u64),
        // 変えられるのは O_APPEND と O_NONBLOCK(ほかの O_ASYNC などは受け付けるだけ)
        F_SETFL => {
            f.append.store(
                arg as u32 & vfs::O_APPEND != 0,
                core::sync::atomic::Ordering::Relaxed,
            );
            f.set_nonblocking(arg as u32 & vfs::O_NONBLOCK != 0);
            Ok(0)
        }
        _ => Err(Errno::EINVAL),
    }
}

/// faccessat(dirfd, path, mode):実ユーザー ID で、存在と権限を確かめる。
pub fn faccessat(p: &mut Process, dirfd: u64, path: u64, mode: u64) -> Result<u64, Errno> {
    let path = path_arg(p, dirfd, path)?;
    let st = p.vfs.lookup(&path)?.stat();
    if mode & 7 == 0 {
        return Ok(0); // F_OK:あるかどうかだけ
    }
    let mut want = Access::NONE;
    for (bit, access) in [(4, Access::READ), (2, Access::WRITE), (1, Access::EXEC)] {
        if mode & bit != 0 {
            want = want | access;
        }
    }
    // access は実効 ID ではなく実 ID で判定する
    let mut real = p.cred.clone();
    real.euid = real.uid;
    real.egid = real.gid;
    real.check(&st, want)?;
    Ok(0)
}

/// pread64(fd, buf, count, offset):位置を指定して読む(ファイルの位置は動かさない)
pub fn pread64(p: &mut Process, fd: u64, buf: u64, count: u64, offset: u64) -> Result<u64, Errno> {
    let f = readable(p, fd)?;
    let mut chunk = vec![0u8; CHUNK.min(count as usize)];
    let n = f.file.read(offset, &mut chunk)?;
    p.mem.copy_to_user(VirtAddr(buf), &chunk[..n])?;
    Ok(n as u64)
}

/// pwrite64(fd, buf, count, offset):位置を指定して書く(ファイルの位置は動かさない)
pub fn pwrite64(p: &mut Process, fd: u64, buf: u64, count: u64, offset: u64) -> Result<u64, Errno> {
    let f = writable(p, fd)?;
    let mut chunk = vec![0u8; CHUNK.min(count as usize)];
    p.mem.copy_from_user(VirtAddr(buf), &mut chunk)?;
    Ok(f.file.write(offset, &chunk)? as u64)
}

/// 1 回の copy_file_range・sendfile で写す大きさの上限(Linux の MAX_RW_COUNT)
const MAX_RW_COUNT: u64 = 0x7fff_f000;

/// ユーザーの位置のポインタ(`loff_t *`)。NULL なら None
fn read_offset(p: &mut Process, ptr: u64) -> Result<Option<u64>, Errno> {
    if ptr == 0 {
        return Ok(None);
    }
    let mut raw = [0u8; 8];
    p.mem.copy_from_user(VirtAddr(ptr), &mut raw)?;
    let off = i64::from_le_bytes(raw);
    if off < 0 {
        return Err(Errno::EINVAL);
    }
    Ok(Some(off as u64))
}

/// `src` の `from` から最大 `count` バイトを読み、`put` に渡す。渡せた数を返す
/// (途中で誤りになったら、それまでの数。最初の誤りはそのまま返す)
fn copy_out_of(
    src: &OpenFile,
    from: u64,
    count: u64,
    mut put: impl FnMut(&[u8]) -> Result<usize, Errno>,
) -> Result<u64, Errno> {
    let count = count.min(MAX_RW_COUNT);
    let mut chunk = vec![0u8; CHUNK.min(count as usize)];
    let mut done = 0;
    while done < count {
        let want = (count - done).min(CHUNK as u64) as usize;
        let n = src.file.read(from + done, &mut chunk[..want])?;
        if n == 0 {
            break;
        }
        let w = match put(&chunk[..n]) {
            Ok(w) => w,
            Err(_) if done > 0 => break,
            Err(e) => return Err(e),
        };
        done += w as u64;
        if w < n {
            break;
        }
    }
    Ok(done)
}

/// copy_file_range(fd_in, off_in, fd_out, off_out, len, flags):普通のファイルから普通のファイルへ、
/// カーネルの中で写す。位置のポインタを渡せばそこから(ポインタを進め、ファイルの位置は変えない)、
/// NULL ならファイルの位置から(位置を進める)
pub fn copy_file_range(p: &mut Process, a: [u64; 6]) -> Result<u64, Errno> {
    let [fd_in, off_in, fd_out, off_out, len, flags] = a;
    if flags != 0 {
        return Err(Errno::EINVAL);
    }
    let src = readable(p, fd_in)?;
    let dst = writable(p, fd_out)?;
    if dst.append.load(core::sync::atomic::Ordering::Relaxed) {
        return Err(Errno::EBADF);
    }
    if src.file.stat().kind != FileKind::Regular || dst.file.stat().kind != FileKind::Regular {
        return Err(Errno::EINVAL);
    }
    let from = read_offset(p, off_in)?.unwrap_or(*src.offset.lock());
    let to = read_offset(p, off_out)?.unwrap_or(*dst.offset.lock());
    // 同じファイルの重なる範囲は写せない
    if Arc::ptr_eq(&src.file, &dst.file) && from < to + len && to < from + len {
        return Err(Errno::EINVAL);
    }
    let mut at = to;
    let done = copy_out_of(&src, from, len, |data| {
        let w = dst.file.write(at, data)?;
        at += w as u64;
        Ok(w)
    })?;
    for (ptr, f, start) in [(off_in, &src, from), (off_out, &dst, to)] {
        if ptr != 0 {
            p.mem
                .copy_to_user(VirtAddr(ptr), &(start + done).to_le_bytes())?;
        } else {
            *f.offset.lock() = start + done;
        }
    }
    Ok(done)
}

/// sendfile(out_fd, in_fd, offset, count):普通のファイルから、何にでも(パイプ、ソケットも)写す。
/// 書く側は、その今の位置に書く
pub fn sendfile(
    p: &mut Process,
    out_fd: u64,
    in_fd: u64,
    offset: u64,
    count: u64,
) -> Result<u64, Errno> {
    let src = readable(p, in_fd)?;
    let dst = writable(p, out_fd)?;
    // 読む側は、位置を指して読めるもの(普通のファイル)だけ
    if src.file.stat().kind != FileKind::Regular {
        return Err(Errno::EINVAL);
    }
    let from = read_offset(p, offset)?.unwrap_or(*src.offset.lock());
    let done = copy_out_of(&src, from, count, |data| write_at_position(&dst, data))?;
    if offset != 0 {
        p.mem
            .copy_to_user(VirtAddr(offset), &(from + done).to_le_bytes())?;
    } else {
        *src.offset.lock() = from + done;
    }
    Ok(done)
}

/// memfd_create(name, flags):名前のない、メモリの上のファイルを作る(読み書きで開いた fd を返す)
pub fn memfd_create(p: &mut Process, name: u64, flags: u64) -> Result<u64, Errno> {
    const MFD_CLOEXEC: u64 = 1;
    const MFD_ALLOW_SEALING: u64 = 2;
    const MFD_NOEXEC_SEAL: u64 = 8;
    const MFD_EXEC: u64 = 0x10;
    if flags & !(MFD_CLOEXEC | MFD_ALLOW_SEALING | MFD_NOEXEC_SEAL | MFD_EXEC) != 0 {
        return Err(Errno::EINVAL);
    }
    // 名前は "memfd:" を付けて 255 バイトに収まる長さまで(Linux と同じ 249)
    // (名前は /proc/<pid>/fd の表示に使うだけなので、確かめたら捨てる)
    p.mem.read_cstr(VirtAddr(name), 250).map_err(|e| match e {
        Errno::ENAMETOOLONG => Errno::EINVAL,
        e => e,
    })?;
    let file = crate::fs::tmpfs::anonymous_file(p.mem.phys());
    let fd = p.fds.insert(OpenFile::new(file, crate::fs::vfs::O_RDWR))?;
    if flags & MFD_CLOEXEC != 0 {
        p.fds.set_cloexec(fd as u64, true)?;
    }
    Ok(fd as u64)
}

/// inotify_init1(flags):IN_NONBLOCK と IN_CLOEXEC(O_NONBLOCK、O_CLOEXEC と同じ値)
pub fn inotify_init1(p: &mut Process, flags: u64) -> Result<u64, Errno> {
    const IN_NONBLOCK: u64 = 0o4000;
    if flags & !(IN_NONBLOCK | O_CLOEXEC) != 0 {
        return Err(Errno::EINVAL);
    }
    let status = crate::fs::vfs::O_RDONLY | (flags & IN_NONBLOCK) as u32;
    let fd = p
        .fds
        .insert(OpenFile::new(crate::fs::inotify::Inotify::new(), status))?;
    if flags & O_CLOEXEC != 0 {
        p.fds.set_cloexec(fd as u64, true)?;
    }
    Ok(fd as u64)
}

fn inotify_of(p: &Process, fd: u64) -> Result<Arc<OpenFile>, Errno> {
    let f = p.fds.get(fd)?;
    if f.file
        .as_any()
        .is_some_and(|a| a.is::<crate::fs::inotify::Inotify>())
    {
        Ok(f)
    } else {
        Err(Errno::EINVAL)
    }
}

/// inotify_add_watch(fd, path, mask):見張りの番号を返す。読める(READ の権限がある)ものだけ。
/// IN_DONT_FOLLOW なら最後のリンクを追わない、IN_ONLYDIR ならディレクトリだけ
pub fn inotify_add_watch(p: &mut Process, fd: u64, path: u64, mask: u64) -> Result<u64, Errno> {
    use crate::fs::inotify::{IN_DONT_FOLLOW, IN_ONLYDIR, Inotify};
    let f = inotify_of(p, fd)?;
    let mask = mask as u32;
    let path = path_arg(p, AT_FDCWD as u64, path)?;
    let follow = mask & IN_DONT_FOLLOW == 0;
    let file = if follow {
        p.vfs.lookup(&path)?
    } else {
        p.vfs.lookup_nofollow(&path)?
    };
    let st = file.stat();
    if mask & IN_ONLYDIR != 0 && st.kind != FileKind::Directory {
        return Err(Errno::ENOTDIR);
    }
    p.cred.check(&st, Access::READ)?;
    let resolved = p.vfs.resolve_path(&path, follow)?;
    let i = f
        .file
        .as_any()
        .and_then(|a| a.downcast_ref::<Inotify>())
        .expect("checked above");
    Ok(i.add_watch(&resolved, mask)? as u64)
}

/// inotify_rm_watch(fd, wd)
pub fn inotify_rm_watch(p: &mut Process, fd: u64, wd: u64) -> Result<u64, Errno> {
    let f = inotify_of(p, fd)?;
    let i = f
        .file
        .as_any()
        .and_then(|a| a.downcast_ref::<crate::fs::inotify::Inotify>())
        .expect("checked above");
    i.rm_watch(wd as i32)?;
    Ok(0)
}

/// 開いたファイルに出来事 `mask` が起きた(パスを知っているものだけ。見張る人がいなければ何もしない)
fn notify_file(f: &OpenFile, mask: u32) {
    if crate::fs::inotify::active()
        && let Some(path) = &f.path
    {
        crate::fs::inotify::event(path, mask | dir_bit(&*f.file));
    }
}

/// パス `path` のものに出来事 `mask` が起きた
fn notify_path(p: &Process, path: &str, follow: bool, mask: u32) {
    if crate::fs::inotify::active()
        && let Ok(resolved) = p.vfs.resolve_path(path, follow)
    {
        let isdir = p.vfs.lookup_nofollow(&resolved).map_or(0, |f| dir_bit(&*f));
        crate::fs::inotify::event(&resolved, mask | isdir);
    }
}

fn dir_bit(f: &dyn vfs::File) -> u32 {
    if f.stat().kind == FileKind::Directory {
        crate::fs::inotify::IN_ISDIR
    } else {
        0
    }
}
