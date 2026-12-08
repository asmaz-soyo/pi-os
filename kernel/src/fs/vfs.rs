//! VFS(仮想ファイルシステム)。
//!
//! ファイル、ディレクトリ、端末など、中身の違うものを [`File`] という同じ形で扱う。
//! システムコールは `File` しか知らないので、ファイルシステムやデバイスを足しても変わらない。
//!
//! ```text
//! fd(数字) → FdTable → OpenFile(位置とフラグ) → Arc<dyn File>(実体)
//! ```

use crate::Errno;
use crate::sync::SpinLock;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

// open のフラグ(Linux と同じ値)
pub const O_RDONLY: u32 = 0;
pub const O_WRONLY: u32 = 1;
pub const O_RDWR: u32 = 2;
pub const O_ACCMODE: u32 = 3;
pub const O_CREAT: u32 = 0o100;
pub const O_EXCL: u32 = 0o200;
pub const O_TRUNC: u32 = 0o1000;
/// AArch64 の値(x86 の 0o200000 とは違う。x86 の値を使っていたのを互換テストで見つけた)
pub const O_DIRECTORY: u32 = 0o40000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FileKind {
    #[default]
    Regular,
    Directory,
    CharDevice,
    /// パイプ
    Fifo,
    /// シンボリックリンク(中身は別のパス)
    Symlink,
    /// ソケット
    Socket,
}

/// ファイルシステム全体の情報(statfs)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatFs {
    /// 種類(Linux と同じマジック番号:ext2 は 0xEF53 など)
    pub kind: u64,
    pub block_size: u64,
    /// ブロックの数:全体、空き、一般ユーザーが使える空き
    pub blocks: u64,
    pub free_blocks: u64,
    pub avail_blocks: u64,
    /// inode(ファイル)の数:全体、空き
    pub files: u64,
    pub free_files: u64,
    /// ファイル名の最大の長さ
    pub name_max: u64,
}

impl StatFs {
    /// 大きさを数えないファイルシステム(メモリの上のものなど)
    pub const fn of_kind(kind: u64) -> Self {
        Self {
            kind,
            block_size: 4096,
            blocks: 0,
            free_blocks: 0,
            avail_blocks: 0,
            files: 0,
            free_files: 0,
            name_max: 255,
        }
    }
}

/// 時刻(1970 年からの秒とナノ秒)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Timespec {
    pub sec: i64,
    pub nsec: u32,
}

impl Timespec {
    /// 今の時刻(CLOCK_REALTIME と同じ:起動時の時刻 + 起動からの時間)
    pub fn now() -> Self {
        let ns = crate::time::realtime_ns();
        Self {
            sec: (ns / 1_000_000_000) as i64,
            nsec: (ns % 1_000_000_000) as u32,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Stat {
    pub kind: FileKind,
    /// パーミッション(下位 9 ビット)
    pub mode: u32,
    pub size: u64,
    pub ino: u64,
    /// 所有者
    pub uid: u32,
    pub gid: u32,
    /// ハードリンクの数(名前がいくつあるか)。0 は「数えていない」で、1 として見せる
    pub nlink: u32,
    /// 最後に読んだ時刻、中身を変えた時刻、属性(権限や持ち主)を変えた時刻
    pub atime: Timespec,
    pub mtime: Timespec,
    pub ctime: Timespec,
}

/// ファイルの実体。読み書きは位置を引数で受け取る(位置は `OpenFile` が持つ)。
pub trait File: Send + Sync {
    fn stat(&self) -> Stat;

    fn read(&self, _offset: u64, _buf: &mut [u8]) -> Result<usize, Errno> {
        Err(Errno::EINVAL)
    }

    fn write(&self, _offset: u64, _buf: &[u8]) -> Result<usize, Errno> {
        Err(Errno::EINVAL)
    }

    /// 端末か(`isatty`、TIOCGWINSZ に答えるか)
    fn is_tty(&self) -> bool {
        false
    }

    /// 中身がメモリにそのままあれば、その全体(mmap で写すため)
    fn contents(&self) -> Option<&[u8]> {
        None
    }

    /// 今読んでも待たずに済むか(select / poll 用)。普通のファイルは常に読める
    fn poll_readable(&self) -> bool {
        true
    }

    /// 今書いても待たずに済むか(poll の POLLOUT、epoll の EPOLLOUT)。普通のファイルは常に書ける
    fn poll_writable(&self) -> bool {
        true
    }

    /// 待ち行列で起こされずに、時間で読めるようになる時刻(timerfd の満了など)。
    /// poll / select / epoll は、この時刻までに目を覚まして見直す
    fn next_event_at(&self) -> Option<u64> {
        None
    }

    /// 端末の設定(端末だけ)
    fn termios(&self) -> Option<crate::tty::Termios> {
        None
    }

    fn set_termios(&self, _t: crate::tty::Termios) -> Result<(), Errno> {
        Err(Errno::ENOTTY)
    }

    /// 大きさを変える(書けるファイルだけ)
    fn truncate(&self, _len: u64) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    /// 開くと別のファイルになるもの(`/dev/ptmx` を開くと新しい pty のマスター)。
    /// None なら、このファイルをそのまま開く
    fn open(&self) -> Option<Result<Arc<dyn File>, Errno>> {
        None
    }

    /// 端末のジョブ制御(制御端末のセッションと前面のグループ)。端末だけ
    fn job_control(&self) -> Option<&crate::sync::SpinLock<crate::tty::JobControl>> {
        None
    }

    /// 共有のマップ(MAP_SHARED)で、マップした全員が同じフレームを見られる中身。
    /// 中身をフレームに置くファイル(tmpfs、memfd)だけ。ないファイルは、マップしたときの
    /// 写しになる(書いてもファイルに戻らない。ページキャッシュができるまでの制限)
    fn shared_pages(&self) -> Option<Arc<dyn crate::mm::shared::SharedPages>> {
        None
    }

    /// 中身を写して使うためのページ(MAP_PRIVATE のマップ、ELF のセグメント)。触ったページだけ
    /// ここから取り、書いたら写す。共有のマップのページ(tmpfs)か、ページキャッシュ(ext2)。
    /// ないファイルは、マップしたときに全部写す
    fn private_pages(&self) -> Option<Arc<dyn crate::mm::shared::SharedPages>> {
        self.shared_pages()
    }

    /// 書き込めないファイルシステムのファイルか(open で書き込みを求められたら EROFS にする)
    fn is_read_only(&self) -> bool {
        false
    }

    /// 権限のビット(下の 12 ビット:rwx と setuid・setgid・スティッキー)を変える
    fn set_mode(&self, _mode: u32) -> Result<(), Errno> {
        Err(Errno::EROFS)
    }

    /// 持ち主を変える
    fn set_owner(&self, _uid: u32, _gid: u32) -> Result<(), Errno> {
        Err(Errno::EROFS)
    }

    /// 最後に読んだ時刻と、中身を変えた時刻を設定する(None は変えない)
    fn set_times(&self, _atime: Option<Timespec>, _mtime: Option<Timespec>) -> Result<(), Errno> {
        Err(Errno::EROFS)
    }

    /// 読む。`nonblock`(開いたファイルの O_NONBLOCK)なら、待つ代わりに EAGAIN を返す。
    /// 待つことのないファイル(普通のファイルなど)は `read` のまま
    fn read_with(&self, offset: u64, buf: &mut [u8], nonblock: bool) -> Result<usize, Errno> {
        let _ = nonblock;
        self.read(offset, buf)
    }

    /// 書く。`nonblock` なら、待つ代わりに書けた分だけ(1 バイトも書けなければ EAGAIN)
    fn write_with(&self, offset: u64, buf: &[u8], nonblock: bool) -> Result<usize, Errno> {
        let _ = nonblock;
        self.write(offset, buf)
    }

    /// シンボリックリンクなら、指す先のパス。リンクでなければ EINVAL
    fn readlink(&self) -> Result<String, Errno> {
        Err(Errno::EINVAL)
    }

    /// マジックリンク(/proc/<pid>/exe のように、カーネルが指す先を決めるリンク)か。
    /// openat2 の RESOLVE_NO_MAGICLINKS などで見分ける
    fn is_magic_link(&self) -> bool {
        false
    }

    /// ソケットなら、ソケットの操作(bind、connect など)
    fn as_socket(&self) -> Option<&dyn crate::net::Socket> {
        None
    }

    /// 具体的な型として取り出す(timerfd や epoll の操作で使う)
    fn as_any(&self) -> Option<&dyn core::any::Any> {
        None
    }
}

/// ディレクトリの中の1項目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub kind: FileKind,
    pub ino: u64,
}

/// 開いたファイル。読み書きの位置とフラグを持つ。
pub struct OpenFile {
    pub file: Arc<dyn File>,
    pub flags: u32,
    pub offset: SpinLock<u64>,
    /// 開いたときの絶対パス(ディレクトリの一覧に使う)
    pub path: Option<String>,
    /// 追記(O_APPEND):書くときは毎回ファイルの終わりから。fcntl(F_SETFL)で変えられる
    pub append: core::sync::atomic::AtomicBool,
    /// 非ブロッキング(O_NONBLOCK):待つ代わりに EAGAIN。fcntl(F_SETFL)と ioctl(FIONBIO)で変えられる
    nonblock: core::sync::atomic::AtomicBool,
    /// flock で持っているロックのファイル(捨てられるときに外す)
    pub flock: SpinLock<Option<crate::fs::flock::Key>>,
    /// ディレクトリを位置 0 から読み始めたときの一覧(getdents64 の続きはここから返す)。
    /// 読みながら消しても(rm -rf)、残りが前に詰まって飛ばされないように
    pub dir_snapshot: SpinLock<Option<Vec<DirEntry>>>,
}

/// 最後の fd が閉じられて開いたファイルが捨てられるとき、flock のロックを外す
impl Drop for OpenFile {
    fn drop(&mut self) {
        if let Some(key) = self.flock.get_mut().take() {
            crate::fs::flock::unlock(key, self as *const Self as usize);
        }
        // inotify:最後に閉じられた(書けるように開いていたかで、CLOSE_WRITE か CLOSE_NOWRITE)
        if crate::fs::inotify::active()
            && let Some(path) = &self.path
        {
            use crate::fs::inotify::{IN_CLOSE_NOWRITE, IN_CLOSE_WRITE, IN_ISDIR};
            let mut mask = if self.flags & O_ACCMODE != O_RDONLY {
                IN_CLOSE_WRITE
            } else {
                IN_CLOSE_NOWRITE
            };
            if self.file.stat().kind == FileKind::Directory {
                mask |= IN_ISDIR;
            }
            crate::fs::inotify::event(path, mask);
        }
    }
}

/// 追記で開く(書くときは毎回ファイルの終わりから)
pub const O_APPEND: u32 = 0o2000;
/// 待たない(読むものがない、書く場所がないときは EAGAIN)
pub const O_NONBLOCK: u32 = 0o4000;

impl OpenFile {
    pub fn new(file: Arc<dyn File>, flags: u32) -> Arc<Self> {
        Arc::new(Self {
            file,
            flags,
            offset: SpinLock::new(0),
            path: None,
            append: core::sync::atomic::AtomicBool::new(flags & O_APPEND != 0),
            nonblock: core::sync::atomic::AtomicBool::new(flags & O_NONBLOCK != 0),
            flock: SpinLock::new(None),
            dir_snapshot: SpinLock::new(None),
        })
    }

    pub fn with_path(file: Arc<dyn File>, flags: u32, path: String) -> Arc<Self> {
        Arc::new(Self {
            file,
            flags,
            offset: SpinLock::new(0),
            path: Some(path),
            append: core::sync::atomic::AtomicBool::new(flags & O_APPEND != 0),
            nonblock: core::sync::atomic::AtomicBool::new(flags & O_NONBLOCK != 0),
            flock: SpinLock::new(None),
            dir_snapshot: SpinLock::new(None),
        })
    }

    /// 今の状態のフラグ(fcntl の F_GETFL)
    pub fn status_flags(&self) -> u32 {
        let append = self.append.load(core::sync::atomic::Ordering::Relaxed);
        let nonblock = self.nonblocking();
        (self.flags & !(O_APPEND | O_NONBLOCK))
            | if append { O_APPEND } else { 0 }
            | if nonblock { O_NONBLOCK } else { 0 }
    }

    /// 非ブロッキングか(O_NONBLOCK)
    pub fn nonblocking(&self) -> bool {
        self.nonblock.load(core::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_nonblocking(&self, on: bool) {
        self.nonblock
            .store(on, core::sync::atomic::Ordering::Relaxed);
    }

    pub fn readable(&self) -> bool {
        self.flags & O_ACCMODE != O_WRONLY
    }

    pub fn writable(&self) -> bool {
        self.flags & O_ACCMODE != O_RDONLY
    }
}

/// ファイル記述子の表。複製すると(fork、`clone`)、開いたファイルは共有されるが、表は別になる。
/// スレッドどうしは [`FdTable::share`] で同じ表を使う(Linux の CLONE_FILES)
pub struct FdTable {
    inner: Arc<crate::sync::SpinLock<Table>>,
}

#[derive(Clone)]
struct Table {
    fds: Vec<Option<Arc<OpenFile>>>,
    /// close-on-exec の印が付いた番号(execve で閉じる)
    cloexec: alloc::collections::BTreeSet<usize>,
    /// 使ってよい番号の上限(この番号から先は使えない。RLIMIT_NOFILE の soft)
    limit: usize,
}

/// 1つのプロセスが開けるファイルの数
pub const MAX_FDS: usize = 256;

/// fork:表を写す(番号ごとの開いたファイルは共有)
impl Clone for FdTable {
    fn clone(&self) -> Self {
        let table = self.inner.lock().clone();
        Self {
            inner: Arc::new(crate::sync::SpinLock::new(table)),
        }
    }
}

impl FdTable {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(crate::sync::SpinLock::new(Table {
                fds: Vec::new(),
                cloexec: alloc::collections::BTreeSet::new(),
                limit: MAX_FDS,
            })),
        }
    }

    /// 同じ表をもう 1 つ持つ(スレッドを作るとき)
    pub fn share(&self) -> FdTable {
        Self {
            inner: self.inner.clone(),
        }
    }

    /// 空いている一番小さい番号に入れる。
    pub fn insert(&mut self, file: Arc<OpenFile>) -> Result<usize, Errno> {
        self.insert_from(0, file)
    }

    /// `min` 以上で空いている一番小さい番号に入れる。`min` が上限以上なら EINVAL(fcntl の F_DUPFD)
    pub fn insert_from(&mut self, min: usize, file: Arc<OpenFile>) -> Result<usize, Errno> {
        let mut t = self.inner.lock();
        if min >= t.limit {
            return Err(Errno::EINVAL);
        }
        let fd = (min..t.limit)
            .find(|&i| t.fds.get(i).is_none_or(Option::is_none))
            .ok_or(Errno::EMFILE)?;
        let old = t.put(fd, file)?;
        drop(t);
        drop(old);
        Ok(fd)
    }

    /// 使ってよい番号を `limit` 未満にする(RLIMIT_NOFILE)。開いているものは閉じない(Linux と同じ)
    pub fn set_limit(&mut self, limit: usize) {
        self.inner.lock().limit = limit.min(MAX_FDS);
    }

    /// 番号 `fd` に入れる(開いていれば閉じてから)。
    pub fn insert_at(&mut self, fd: usize, file: Arc<OpenFile>) -> Result<(), Errno> {
        let old = self.inner.lock().put(fd, file)?;
        drop(old); // 閉じたファイルの後片付けは、表のロックの外で
        Ok(())
    }

    pub fn get(&self, fd: u64) -> Result<Arc<OpenFile>, Errno> {
        self.inner
            .lock()
            .fds
            .get(fd as usize)
            .and_then(Clone::clone)
            .ok_or(Errno::EBADF)
    }

    pub fn close(&mut self, fd: u64) -> Result<(), Errno> {
        let taken = {
            let mut t = self.inner.lock();
            t.cloexec.remove(&(fd as usize));
            t.fds.get_mut(fd as usize).and_then(Option::take)
        };
        // 最後の参照なら、ここでファイルが閉じられる(ソケットなら FIN を送るなど。表のロックの外で)
        taken.map(drop).ok_or(Errno::EBADF)
    }

    pub fn set_cloexec(&mut self, fd: u64, on: bool) -> Result<(), Errno> {
        self.get(fd)?;
        let mut t = self.inner.lock();
        if on {
            t.cloexec.insert(fd as usize);
        } else {
            t.cloexec.remove(&(fd as usize));
        }
        Ok(())
    }

    pub fn is_cloexec(&self, fd: u64) -> bool {
        self.inner.lock().cloexec.contains(&(fd as usize))
    }

    /// close-on-exec の印が付いたものを閉じる(execve の成功時)。
    pub fn close_on_exec(&mut self) {
        let mut closed = Vec::new();
        {
            let mut t = self.inner.lock();
            for fd in core::mem::take(&mut t.cloexec) {
                if let Some(slot) = t.fds.get_mut(fd) {
                    closed.push(slot.take());
                }
            }
        }
        drop(closed);
    }
}

impl Table {
    /// 番号 `fd` に入れ、前に入っていたものを返す
    fn put(&mut self, fd: usize, file: Arc<OpenFile>) -> Result<Option<Arc<OpenFile>>, Errno> {
        if fd >= self.limit {
            return Err(Errno::EBADF);
        }
        if self.fds.len() <= fd {
            self.fds.resize(fd + 1, None);
        }
        self.cloexec.remove(&fd);
        Ok(self.fds[fd].replace(file))
    }
}

impl Default for FdTable {
    fn default() -> Self {
        Self::new()
    }
}

/// `cwd` を基準に `path` を絶対パスにし、`.` と `..` と重なった `/` を取り除く。
pub fn normalize(cwd: &str, path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let full = if path.starts_with('/') {
        [path, ""]
    } else {
        [cwd, path]
    };
    for piece in full.iter().flat_map(|p| p.split('/')) {
        match piece {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            name => parts.push(name),
        }
    }
    let mut out = String::from("/");
    out.push_str(&parts.join("/"));
    out
}

/// パスから実体を探すファイルシステム。
pub trait FileSystem: Send + Sync {
    /// `path` はこのファイルシステムの中の絶対パス(`/` で始まる)
    fn lookup(&self, path: &str) -> Result<Arc<dyn File>, Errno>;

    /// ファイルシステム全体の情報(statfs)
    fn statfs(&self) -> Result<StatFs, Errno> {
        Ok(StatFs::of_kind(0))
    }

    /// まだ本来の場所に書いていないもの(ジャーナルにコミットしただけのもの)を書く
    fn sync(&self) -> Result<(), Errno> {
        Ok(())
    }

    /// まとめていた変更を、ジャーナルにコミットする(電源が切れても失わないように)。
    /// 本来の場所に書くのは `sync`
    fn commit(&self) -> Result<(), Errno> {
        Ok(())
    }

    /// 見つけた名前を VFS の dentry キャッシュに覚えてよいか。名前が VFS を通らずに変わる
    /// ファイルシステム(/proc のプロセス、/dev のデバイス)は false
    fn cacheable(&self) -> bool {
        false
    }

    /// ディレクトリ `dir`(このファイルシステムの中のパス `dir_path`)の中の `name` を探す。
    /// ファイルシステムは、`dir` の実体から探せばルートからたどり直さずに済む
    fn lookup_child(
        &self,
        _dir: &Arc<dyn File>,
        dir_path: &str,
        name: &str,
    ) -> Result<Arc<dyn File>, Errno> {
        self.lookup(&normalize(dir_path, name))
    }

    /// 新しいファイルを作る
    fn create(&self, _path: &str, _mode: u32) -> Result<Arc<dyn File>, Errno> {
        Err(Errno::EROFS)
    }

    fn mkdir(&self, _path: &str, _mode: u32) -> Result<(), Errno> {
        Err(Errno::EROFS)
    }

    /// ファイル(`dir` なら空のディレクトリ)を消す
    fn unlink(&self, _path: &str, _dir: bool) -> Result<(), Errno> {
        Err(Errno::EROFS)
    }

    /// ディレクトリの中身(名前の順)
    fn readdir(&self, _path: &str) -> Result<Vec<DirEntry>, Errno> {
        Err(Errno::ENOTDIR)
    }

    /// 特別なファイル(今は名前付きパイプ:`FileKind::Fifo` だけ)を作る
    fn mknod(&self, _path: &str, _kind: FileKind, _mode: u32) -> Result<(), Errno> {
        Err(Errno::EROFS)
    }

    /// `path` に、`target` を指すシンボリックリンクを作る
    fn symlink(&self, _path: &str, _target: &str) -> Result<(), Errno> {
        Err(Errno::EROFS)
    }

    /// `new` を `old` と同じファイルの、もう 1 つの名前にする(ハードリンク)
    fn link(&self, _old: &str, _new: &str) -> Result<(), Errno> {
        Err(Errno::EROFS)
    }

    /// `old` を `new` に移す(名前を変える)。`new` があれば置き換える。
    /// 同じパスや、自分の下への移動は呼ぶ側(`Vfs::rename`)が先に扱う。
    fn rename(&self, _old: &str, _new: &str) -> Result<(), Errno> {
        Err(Errno::EROFS)
    }
}

/// rename で `old` が `new` を置き換えてよいか(`new_empty`:`new` が空のディレクトリか)。
/// ファイルはファイルを、ディレクトリは空のディレクトリだけを置き換えられる。
pub fn check_replace(old: FileKind, new: FileKind, new_empty: bool) -> Result<(), Errno> {
    match (old == FileKind::Directory, new == FileKind::Directory) {
        (false, true) => Err(Errno::EISDIR),
        (true, false) => Err(Errno::ENOTDIR),
        (true, true) if !new_empty => Err(Errno::ENOTEMPTY),
        _ => Ok(()),
    }
}

/// マウントの表。長いマウントポイントから順に調べる。
/// マウントの番号(st_dev)を振る。マウントのたびに 1 つずつ増やす(Linux の、ディスクのない
/// ファイルシステムに割り当てる番号と同じ考え方)。起動のたびにマウントの順は同じなので、番号も同じになる。
/// VFS が別でも番号は重ならないので、(st_dev, inode 番号) で見分ける名前付きパイプやソケットが混ざらない
fn next_device() -> u64 {
    static NEXT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, core::sync::atomic::Ordering::Relaxed)
}

/// openat2 の `resolve`:パスのたどり方の制限(Linux の RESOLVE_*)
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Resolve {
    /// RESOLVE_NO_XDEV:マウントをまたがない(EXDEV)
    pub no_xdev: bool,
    /// RESOLVE_NO_MAGICLINKS:マジックリンクを通らない(ELOOP)
    pub no_magiclinks: bool,
    /// RESOLVE_NO_SYMLINKS:どのリンクも通らない(ELOOP)
    pub no_symlinks: bool,
    /// RESOLVE_BENEATH:基準のディレクトリの外に出ない(EXDEV)
    pub beneath: bool,
    /// RESOLVE_IN_ROOT:基準のディレクトリを根(/)として扱う
    pub in_root: bool,
}

/// マウントの表の 1 行:(マウント先, ファイルシステム, 番号(st_dev))
type Mount = (String, Arc<dyn FileSystem>, u64);

pub struct Vfs {
    /// マウントの表(長いマウント先から順に並べる)。動いている間も mount / umount で変わるので
    /// ロックに入れる。引くときは Arc を複製してすぐ放す(ファイルシステムの操作の間は持たない)
    mounts: crate::sync::SpinLock<Vec<Mount>>,
    /// dentry キャッシュ:リンクを含まない絶対パス → (実体, 種類)。見つかったものだけを覚える。
    /// 名前を変える操作(作る、消す、動かす、リンク)は全部 Vfs を通るので、そこで古い項目を消す
    dentries: crate::sync::SpinLock<Dentries>,
}

/// dentry キャッシュの中身:パス → (実体, 種類)。None は「その名前はない」(negative dentry)
type Dentries = alloc::collections::BTreeMap<String, Option<(Arc<dyn File>, FileKind)>>;

/// dentry キャッシュに覚える数の上限(超えたら全部忘れて覚え直す)
const DENTRY_LIMIT: usize = 1024;

impl Vfs {
    pub fn new(root: Arc<dyn FileSystem>) -> Self {
        Self {
            mounts: crate::sync::SpinLock::new(alloc::vec![(
                String::from("/"),
                root,
                next_device()
            )]),
            dentries: crate::sync::SpinLock::new(alloc::collections::BTreeMap::new()),
        }
    }

    /// `at`(リンクを含まない絶対パス)に `fs` をマウントする
    pub fn mount(&self, at: &str, fs: Arc<dyn FileSystem>) {
        {
            let mut mounts = self.mounts.lock();
            mounts.push((String::from(at), fs, next_device()));
            mounts.sort_by_key(|(p, _, _)| core::cmp::Reverse(p.len()));
        }
        self.dentries.lock().clear();
    }

    /// `at` がマウントポイントか
    pub fn is_mount_point(&self, at: &str) -> bool {
        self.mounts.lock().iter().any(|(p, _, _)| p == at)
    }

    /// `at` のマウントを外し、外したファイルシステムを返す。マウントポイントでなければ EINVAL、
    /// ルートや、下にまだマウントがあるものは EBUSY
    pub fn unmount(&self, at: &str) -> Result<Arc<dyn FileSystem>, Errno> {
        let fs = {
            let mut mounts = self.mounts.lock();
            let i = mounts
                .iter()
                .position(|(p, _, _)| p == at)
                .ok_or(Errno::EINVAL)?;
            let below = alloc::format!("{at}/");
            if at == "/" || mounts.iter().any(|(p, _, _)| p.starts_with(&below)) {
                return Err(Errno::EBUSY);
            }
            mounts.remove(i).1
        };
        self.dentries.lock().clear();
        Ok(fs)
    }

    /// マウントしているファイルシステム(ロックを持たずに順に操作するための写し)
    fn filesystems(&self) -> Vec<Arc<dyn FileSystem>> {
        self.mounts
            .lock()
            .iter()
            .map(|(_, fs, _)| fs.clone())
            .collect()
    }

    /// `path` のあるファイルシステムの番号(stat の st_dev)。マウントごとに違う
    /// `follow`:最後の要素がリンクなら追う
    pub fn device_of(&self, path: &str, follow: bool) -> Result<u64, Errno> {
        let path = self.resolve_path(path, follow)?;
        let (fs, _) = self.resolve(&path)?;
        let dev = self
            .mounts
            .lock()
            .iter()
            .find(|(_, m, _)| Arc::ptr_eq(m, &fs))
            .map(|(_, _, dev)| *dev)
            .ok_or(Errno::ENOENT)?;
        Ok(dev)
    }

    /// `path` のあるファイルシステムの情報(リンクは追う)
    pub fn statfs(&self, path: &str) -> Result<StatFs, Errno> {
        let path = self.resolve_path(path, true)?;
        self.lookup(&path)?;
        let (fs, _) = self.resolve(&path)?;
        fs.statfs()
    }

    /// マウントしているすべてのファイルシステムの、まとめていた変更をコミットする
    pub fn commit(&self) -> Result<(), Errno> {
        for fs in self.filesystems() {
            fs.commit()?;
        }
        Ok(())
    }

    /// マウントしているすべてのファイルシステムを sync する
    pub fn sync(&self) -> Result<(), Errno> {
        for fs in self.filesystems() {
            fs.sync()?;
        }
        Ok(())
    }

    /// `path` と、その下のすべての名前をキャッシュから消す
    fn forget(&self, path: &str) {
        let below = alloc::format!("{}/", path.trim_end_matches('/'));
        self.dentries
            .lock()
            .retain(|k, _| k != path && !k.starts_with(&below));
    }

    /// 絶対パスを、担当するファイルシステムとその中のパスに分ける。
    fn resolve<'a>(&self, path: &'a str) -> Result<(Arc<dyn FileSystem>, &'a str), Errno> {
        for (at, fs, _) in self.mounts.lock().iter() {
            let rest = if at == "/" {
                Some(path)
            } else {
                path.strip_prefix(at.as_str())
                    .filter(|r| r.is_empty() || r.starts_with('/'))
            };
            if let Some(rest) = rest {
                let inner = if rest.is_empty() { "/" } else { rest };
                return Ok((fs.clone(), inner));
            }
        }
        Err(Errno::ENOENT)
    }

    /// マウントの表だけで探す(シンボリックリンクは追わない)。`path` にリンクは含まれない前提
    fn lookup_raw(&self, path: &str) -> Result<Arc<dyn File>, Errno> {
        let (fs, inner) = self.resolve(path)?;
        fs.lookup(inner)
    }

    /// パスの途中のシンボリックリンクを追って、リンクを含まない絶対パスにする。
    /// `follow_last` なら最後の要素がリンクでも追う(open、stat)。追わないのは lstat、unlink、rename など。
    /// 最後の要素がなくてもよい(作るときのため)。追ったリンクが 40 を超えたら `ELOOP`。
    pub fn resolve_path(&self, path: &str, follow_last: bool) -> Result<String, Errno> {
        Ok(self.walk(path, follow_last)?.0)
    }

    /// openat2 の解決:ディレクトリ `dir`(絶対パス)から `path` をたどる。`rules` で、たどり方を
    /// 制限する(リンクを通らない、`dir` の外に出ない、マウントをまたがない、など)
    pub fn resolve_scoped(
        &self,
        dir: &str,
        path: &str,
        follow_last: bool,
        rules: Resolve,
    ) -> Result<String, Errno> {
        // 基準のディレクトリは、リンクを含まない形にしてから比べる
        let root = self.walk(dir, true)?.0;
        Ok(self.walk_from(&root, path, follow_last, rules)?.0)
    }

    /// `path` のあるファイルシステム(マウント)を見分ける印
    fn mount_of(&self, path: &str) -> Result<*const (), Errno> {
        Ok(Arc::as_ptr(&self.resolve(path)?.0) as *const ())
    }

    /// `resolve_path` の中身。たどり着いた実体も返す(最後の要素がなければ None)。
    /// たどっている途中のディレクトリの実体を覚えておき、次の要素はその中から探す
    /// (ファイルシステムが `lookup_child` で、ルートからたどり直さずに済む)
    fn walk(
        &self,
        path: &str,
        follow_last: bool,
    ) -> Result<(String, Option<Arc<dyn File>>), Errno> {
        self.walk_from("/", path, follow_last, Resolve::default())
    }

    /// `walk` の中身。`root`(リンクを含まない絶対パス)から、相対の `path` をたどる。
    /// 範囲を決めた解決(beneath、in_root)では、`root` がその範囲の根になる
    fn walk_from(
        &self,
        root: &str,
        path: &str,
        follow_last: bool,
        rules: Resolve,
    ) -> Result<(String, Option<Arc<dyn File>>), Errno> {
        const MAX_LINKS: usize = 40;
        let scoped = rules.beneath || rules.in_root;
        let start_mount = if rules.no_xdev {
            Some(self.mount_of(root)?)
        } else {
            None
        };
        // 絶対パス(とリンク):beneath では外に出るので EXDEV、in_root では root から
        let jump = |cur: &mut String| -> Result<(), Errno> {
            if rules.beneath {
                return Err(Errno::EXDEV);
            }
            *cur = String::from(if rules.in_root { root } else { "/" });
            Ok(())
        };
        let mut todo: alloc::collections::VecDeque<String> = path
            .split('/')
            .filter(|c| !c.is_empty())
            .map(String::from)
            .collect();
        let mut cur = String::from(root);
        if path.starts_with('/') {
            jump(&mut cur)?;
        }
        // cur の実体(None なら、必要になったときにマウントの表から探す)
        let mut cur_file: Option<Arc<dyn File>> = None;
        let mut links = 0;
        // no_xdev:たどっている場所が、始めのマウントから出ていないか
        let check_mount = |cur: &str| -> Result<(), Errno> {
            match start_mount {
                Some(m) if self.mount_of(cur)? != m => Err(Errno::EXDEV),
                _ => Ok(()),
            }
        };
        check_mount(&cur)?;
        while let Some(comp) = todo.pop_front() {
            match comp.as_str() {
                "." => continue,
                ".." => {
                    // 範囲の根より上には行かない(beneath は誤り、in_root は根にとどまる)
                    if scoped && cur == root {
                        if rules.beneath {
                            return Err(Errno::EXDEV);
                        }
                        continue;
                    }
                    cur = normalize(&cur, "..");
                    cur_file = None;
                    check_mount(&cur)?;
                    continue;
                }
                _ => {}
            }
            let next = normalize(&cur, &comp);
            let last = todo.is_empty();
            if last && !follow_last {
                let file = self.child(&cur, &mut cur_file, &comp, &next).ok();
                return Ok((next, file.map(|(f, _)| f)));
            }
            match self.child(&cur, &mut cur_file, &comp, &next) {
                Ok((f, FileKind::Symlink)) => {
                    links += 1;
                    if links > MAX_LINKS || rules.no_symlinks {
                        return Err(Errno::ELOOP);
                    }
                    if f.is_magic_link() {
                        if rules.no_magiclinks {
                            return Err(Errno::ELOOP);
                        }
                        // 範囲を決めた解決では、範囲の外へ飛べてしまうので使えない(Linux と同じ)
                        if scoped {
                            return Err(Errno::EXDEV);
                        }
                    }
                    let target = f.readlink()?;
                    // 絶対のリンクはルートから、相対のリンクはリンクのあるディレクトリから
                    if target.starts_with('/') {
                        jump(&mut cur)?;
                        cur_file = None;
                        check_mount(&cur)?;
                    }
                    for c in target.split('/').filter(|c| !c.is_empty()).rev() {
                        todo.push_front(String::from(c));
                    }
                }
                Ok((f, kind)) => {
                    if !last && kind != FileKind::Directory {
                        return Err(Errno::ENOTDIR);
                    }
                    cur = next;
                    cur_file = Some(f);
                    check_mount(&cur)?;
                }
                Err(Errno::ENOENT) if last => return Ok((next, None)),
                Err(e) => return Err(e),
            }
        }
        let file = match cur_file {
            Some(f) => f,
            None => self.lookup_raw(&cur)?,
        };
        Ok((cur, Some(file)))
    }

    /// ディレクトリ `cur`(実体は `cur_file`)の中の `name`(絶対パスでは `next`)を探し、
    /// 実体と種類を返す。dentry キャッシュにあればディスクを読まない
    fn child(
        &self,
        cur: &str,
        cur_file: &mut Option<Arc<dyn File>>,
        name: &str,
        next: &str,
    ) -> Result<(Arc<dyn File>, FileKind), Errno> {
        use crate::trace::{Lookup, record_lookup};
        let hit = self.dentries.lock().get(next).cloned();
        if let Some(hit) = hit {
            record_lookup(next, Lookup::Hit, 0);
            return hit.ok_or(Errno::ENOENT);
        }
        let (fs, inner) = self.resolve(next)?;
        let (parent_fs, parent_inner) = self.resolve(cur)?;
        let started = crate::time::now_ns();
        let found = self.find(&*fs, inner, &*parent_fs, parent_inner, cur_file, name);
        let took = crate::time::now_ns().saturating_sub(started);
        record_lookup(
            next,
            Lookup::Miss {
                found: found.is_ok(),
            },
            took,
        );
        let entry = match found {
            Ok(file) => {
                // 種類は変わらないので、実体と一緒に覚える(たどるたびに inode を読まずに済む)
                let kind = file.stat().kind;
                Some((file, kind))
            }
            Err(Errno::ENOENT) => None,
            Err(e) => return Err(e),
        };
        if fs.cacheable() {
            let mut d = self.dentries.lock();
            if d.len() >= DENTRY_LIMIT {
                d.clear();
            }
            d.insert(String::from(next), entry.clone());
        }
        entry.ok_or(Errno::ENOENT)
    }

    /// `child` の中身:ファイルシステムに聞く
    fn find(
        &self,
        fs: &dyn FileSystem,
        inner: &str,
        parent_fs: &dyn FileSystem,
        parent_inner: &str,
        cur_file: &mut Option<Arc<dyn File>>,
        name: &str,
    ) -> Result<Arc<dyn File>, Errno> {
        // マウントポイントをまたぐときは、マウントの表から探す
        if inner == "/" || !core::ptr::addr_eq(fs, parent_fs) {
            fs.lookup(inner)
        } else {
            let dir = match cur_file {
                Some(d) => d.clone(),
                None => {
                    let d = parent_fs.lookup(parent_inner)?;
                    *cur_file = Some(d.clone());
                    d
                }
            };
            fs.lookup_child(&dir, parent_inner, name)
        }
    }

    /// 絶対パスの実体を探す(リンクは最後まで追う)。
    pub fn lookup(&self, path: &str) -> Result<Arc<dyn File>, Errno> {
        self.walk(path, true)?.1.ok_or(Errno::ENOENT)
    }

    /// 最後の要素がリンクなら、リンクそのものを返す(lstat、readlink)
    pub fn lookup_nofollow(&self, path: &str) -> Result<Arc<dyn File>, Errno> {
        self.walk(path, false)?.1.ok_or(Errno::ENOENT)
    }

    /// ファイルを作る。最後がリンク(指す先がない)なら、指す先に作る
    pub fn create(&self, path: &str, mode: u32) -> Result<Arc<dyn File>, Errno> {
        let path = self.resolve_path(path, true)?;
        let (fs, inner) = self.resolve(&path)?;
        self.forget(&path);
        let new = crate::fs::inotify::active() && fs.lookup(inner).is_err();
        let file = fs.create(inner, mode)?;
        if new {
            crate::fs::inotify::event(&path, crate::fs::inotify::IN_CREATE);
        }
        Ok(file)
    }

    pub fn mkdir(&self, path: &str, mode: u32) -> Result<(), Errno> {
        let path = self.resolve_path(path, false)?;
        let (fs, inner) = self.resolve(&path)?;
        // もうあれば EEXIST(読み出し専用のファイルシステムでも、EROFS より先に答える)
        if fs.lookup(inner).is_ok() {
            return Err(Errno::EEXIST);
        }
        self.forget(&path);
        fs.mkdir(inner, mode)?;
        use crate::fs::inotify::{IN_CREATE, IN_ISDIR};
        crate::fs::inotify::event(&path, IN_CREATE | IN_ISDIR);
        Ok(())
    }

    /// 消す(最後がリンクなら、リンクそのものを消す)
    pub fn unlink(&self, path: &str, dir: bool) -> Result<(), Errno> {
        let path = self.resolve_path(path, false)?;
        let (fs, inner) = self.resolve(&path)?;
        let r = fs.unlink(inner, dir);
        self.forget(&path);
        r?;
        use crate::fs::inotify::{IN_ATTRIB, IN_DELETE, IN_DELETE_SELF, IN_ISDIR};
        if !dir {
            // ファイルはリンク数が減る(自身に IN_ATTRIB)
            crate::fs::inotify::event_self(&path, IN_ATTRIB);
        }
        let isdir = if dir { IN_ISDIR } else { 0 };
        crate::fs::inotify::event(&path, IN_DELETE | IN_DELETE_SELF | isdir);
        Ok(())
    }

    /// 名前付きパイプなどを作る
    pub fn mknod(&self, path: &str, kind: FileKind, mode: u32) -> Result<(), Errno> {
        let path = self.resolve_path(path, false)?;
        let (fs, inner) = self.resolve(&path)?;
        if fs.lookup(inner).is_ok() {
            return Err(Errno::EEXIST);
        }
        self.forget(&path);
        fs.mknod(inner, kind, mode)?;
        crate::fs::inotify::event(&path, crate::fs::inotify::IN_CREATE);
        Ok(())
    }

    /// `path` に `target` を指すシンボリックリンクを作る
    pub fn symlink(&self, target: &str, path: &str) -> Result<(), Errno> {
        let path = self.resolve_path(path, false)?;
        let (fs, inner) = self.resolve(&path)?;
        if fs.lookup(inner).is_ok() {
            return Err(Errno::EEXIST);
        }
        self.forget(&path);
        fs.symlink(inner, target)?;
        crate::fs::inotify::event(&path, crate::fs::inotify::IN_CREATE);
        Ok(())
    }

    /// `new` を `old` のハードリンクにする。`follow` なら `old` が最後にリンクでも追う
    pub fn link(&self, old: &str, new: &str, follow: bool) -> Result<(), Errno> {
        let old = &self.resolve_path(old, follow)?;
        let new = &self.resolve_path(new, false)?;
        let (old_fs, old_inner) = self.resolve(old)?;
        let (new_fs, new_inner) = self.resolve(new)?;
        let file = old_fs.lookup(old_inner)?;
        if !Arc::ptr_eq(&old_fs, &new_fs) {
            return Err(Errno::EXDEV);
        }
        if file.stat().kind == FileKind::Directory {
            return Err(Errno::EPERM);
        }
        if new_fs.lookup(new_inner).is_ok() {
            return Err(Errno::EEXIST);
        }
        self.forget(new);
        old_fs.link(old_inner, new_inner)?;
        // リンク数が増える(元のパスに IN_ATTRIB)、新しい名前は親に IN_CREATE
        crate::fs::inotify::event_self(old, crate::fs::inotify::IN_ATTRIB);
        crate::fs::inotify::event(new, crate::fs::inotify::IN_CREATE);
        Ok(())
    }

    /// `old` を `new` に移す。`noreplace` なら、`new` があるときは `EEXIST`。
    /// どちらも最後の要素は追わない(リンクを動かすと、リンクそのものが動く)。
    pub fn rename(&self, old: &str, new: &str, noreplace: bool) -> Result<(), Errno> {
        let old = &self.resolve_path(old, false)?;
        let new = &self.resolve_path(new, false)?;
        let (old_fs, old_inner) = self.resolve(old)?;
        let (new_fs, new_inner) = self.resolve(new)?;
        let isdir = old_fs.lookup(old_inner)?.stat().kind == FileKind::Directory;
        // マウントポイントを動かすことも、ファイルシステムをまたぐこともできない
        if !Arc::ptr_eq(&old_fs, &new_fs) || old_inner == "/" || new_inner == "/" {
            return Err(Errno::EXDEV);
        }
        if old == new {
            return Ok(());
        }
        // 自分の下には移せない(/a → /a/b)
        if new.starts_with(old.as_str()) && new.as_bytes().get(old.len()) == Some(&b'/') {
            return Err(Errno::EINVAL);
        }
        if noreplace && new_fs.lookup(new_inner).is_ok() {
            return Err(Errno::EEXIST);
        }
        let r = old_fs.rename(old_inner, new_inner);
        self.forget(old);
        self.forget(new);
        r?;
        crate::fs::inotify::rename(old, new, isdir);
        Ok(())
    }

    /// ディレクトリの中身。マウントポイントもその名前の項目として見せる。
    pub fn readdir(&self, path: &str) -> Result<Vec<DirEntry>, Errno> {
        let path = &self.resolve_path(path, true)?;
        let (fs, inner) = self.resolve(path)?;
        let mut entries = fs.readdir(inner)?;
        let points: Vec<String> = self
            .mounts
            .lock()
            .iter()
            .map(|(at, _, _)| at.clone())
            .collect();
        for at in &points {
            if let Some(name) = at.strip_prefix(path).map(|r| r.trim_start_matches('/'))
                && !name.is_empty()
                && !name.contains('/')
                && at.as_str() != path
                && !entries.iter().any(|e| e.name == name)
            {
                entries.push(DirEntry {
                    name: String::from(name),
                    kind: FileKind::Directory,
                    ino: 0,
                });
            }
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Errno;

    #[test]
    fn a_shared_fd_table_is_one_table_but_a_clone_is_a_copy() {
        let f: alloc::sync::Arc<dyn File> = alloc::sync::Arc::new(Dummy);
        let mut a = FdTable::new();
        let mut shared = a.share(); // スレッド(CLONE_FILES)
        let mut copy = a.clone(); // fork
        assert_eq!(a.insert(OpenFile::new(f.clone(), O_RDONLY)), Ok(0));
        assert!(shared.get(0).is_ok(), "同じ表");
        assert!(copy.get(0).is_err(), "fork の前に作った写し");
        shared.close(0).unwrap();
        assert!(a.get(0).is_err());
        assert_eq!(copy.insert(OpenFile::new(f, O_RDONLY)), Ok(0));
        assert!(a.get(0).is_err());
    }

    #[test]
    fn normalize_resolves_dots_and_slashes() {
        assert_eq!(normalize("/", "etc//motd"), "/etc/motd");
        assert_eq!(normalize("/bin", "../etc/./motd"), "/etc/motd");
        assert_eq!(normalize("/", "/../../x"), "/x");
        assert_eq!(normalize("/a/b", "."), "/a/b");
        assert_eq!(normalize("/a/b", "/"), "/");
    }

    struct Dummy;
    impl File for Dummy {
        fn stat(&self) -> Stat {
            Stat {
                kind: FileKind::Regular,
                mode: 0o644,
                size: 0,
                ino: 1,
                uid: 0,
                gid: 0,
                ..Default::default()
            }
        }
    }

    #[test]
    fn fd_table_hands_out_the_lowest_free_number() {
        let mut fds = FdTable::new();
        let f: alloc::sync::Arc<dyn File> = alloc::sync::Arc::new(Dummy);
        assert_eq!(fds.insert(OpenFile::new(f.clone(), O_RDONLY)), Ok(0));
        assert_eq!(fds.insert(OpenFile::new(f.clone(), O_RDONLY)), Ok(1));
        assert_eq!(fds.insert(OpenFile::new(f.clone(), O_RDONLY)), Ok(2));
        fds.close(1).unwrap();
        assert_eq!(fds.insert(OpenFile::new(f.clone(), O_RDONLY)), Ok(1));
        assert_eq!(fds.close(9), Err(Errno::EBADF));
        assert!(fds.get(0).is_ok());
        assert_eq!(fds.get(5).err(), Some(Errno::EBADF));
    }

    #[test]
    fn default_file_operations_are_errors() {
        let mut buf = [0u8; 4];
        assert_eq!(Dummy.read(0, &mut buf), Err(Errno::EINVAL));
        assert_eq!(Dummy.write(0, b"x"), Err(Errno::EINVAL));
        assert!(!Dummy.is_tty());
    }

    /// 中身が外から変わるファイルシステム(/proc のプロセスのように)の代わり
    struct Changing(crate::sync::SpinLock<bool>);

    impl FileSystem for Changing {
        fn lookup(&self, path: &str) -> Result<Arc<dyn File>, Errno> {
            match (path, *self.0.lock()) {
                ("/", _) => crate::fs::tmpfs::Tmpfs::new().lookup("/"),
                ("/now", true) => crate::fs::tmpfs::Tmpfs::new().lookup("/"),
                _ => Err(Errno::ENOENT),
            }
        }
    }

    #[test]
    fn mkdir_of_an_existing_name_is_eexist_even_on_a_read_only_filesystem() {
        // mkdir -p は / から順に作り、EEXIST なら次へ進む。読み出し専用(initramfs)でも、
        // もうあるものには EROFS より先に EEXIST を答える(Linux と同じ)
        let vfs = Vfs::new(Arc::new(Changing(crate::sync::SpinLock::new(true))));
        assert_eq!(vfs.mkdir("/", 0o755), Err(Errno::EEXIST));
        assert_eq!(vfs.mkdir("/now", 0o755), Err(Errno::EEXIST));
        assert_eq!(vfs.mkdir("/other", 0o755), Err(Errno::EROFS));
    }

    fn tmp_vfs() -> Vfs {
        let tmp = crate::fs::tmpfs::Tmpfs::new();
        tmp.mkdir("/d", 0o755).unwrap();
        tmp.create("/d/x", 0o644).unwrap();
        tmp.create("/a", 0o644).unwrap();
        Vfs::new(Arc::new(tmp))
    }

    /// /proc/self/exe のような「マジックリンク」(中身が文字列ではなく、カーネルが直接指す先を決める)
    struct Magic;

    impl File for Magic {
        fn stat(&self) -> Stat {
            Stat {
                kind: FileKind::Symlink,
                mode: 0o777,
                size: 2,
                ino: 9,
                uid: 0,
                gid: 0,
                nlink: 1,
                atime: Timespec::default(),
                mtime: Timespec::default(),
                ctime: Timespec::default(),
            }
        }
        fn readlink(&self) -> Result<String, Errno> {
            Ok(String::from("/a"))
        }
        fn is_magic_link(&self) -> bool {
            true
        }
    }

    /// /proc の代わり:/exe がマジックリンク
    struct MagicFs;

    impl FileSystem for MagicFs {
        fn lookup(&self, path: &str) -> Result<Arc<dyn File>, Errno> {
            match path {
                "/" => crate::fs::tmpfs::Tmpfs::new().lookup("/"),
                "/exe" => Ok(Arc::new(Magic)),
                _ => Err(Errno::ENOENT),
            }
        }
    }

    /// openat2 の resolve を試すための木:
    /// /a、/d/x、/d/sub/、/d/rel → x、/d/up → ../a、/d/abs → /x、/d/link_to_d → /d、
    /// /m(別の tmpfs)/f、/proc/exe(マジックリンク)
    fn scoped_vfs() -> Vfs {
        let vfs = tmp_vfs();
        vfs.mkdir("/d/sub", 0o755).unwrap();
        vfs.symlink("x", "/d/rel").unwrap();
        vfs.symlink("../a", "/d/up").unwrap();
        vfs.symlink("/x", "/d/abs").unwrap();
        vfs.symlink("/d", "/d/link_to_d").unwrap();
        vfs.mkdir("/m", 0o755).unwrap();
        vfs.mkdir("/proc", 0o755).unwrap();
        let other = crate::fs::tmpfs::Tmpfs::new();
        other.create("/f", 0o644).unwrap();
        vfs.mount("/m", Arc::new(other));
        vfs.mount("/proc", Arc::new(MagicFs));
        vfs
    }

    #[test]
    fn a_shared_vfs_mounts_and_unmounts_while_running() {
        // 動いている間は Arc<Vfs> を全プロセスで共有するので、&self でマウントできる
        let vfs = Arc::new(tmp_vfs());
        vfs.mkdir("/m", 0o755).unwrap();
        vfs.create("/m/under", 0o644).unwrap();
        let other = crate::fs::tmpfs::Tmpfs::new();
        other.create("/f", 0o644).unwrap();
        let other: Arc<dyn FileSystem> = Arc::new(other);
        let root_dev = vfs.device_of("/", true).unwrap();
        // 下にあったものは隠れ、マウントしたものが見える(dentry キャッシュも古いものを返さない)
        assert!(vfs.lookup("/m/under").is_ok());
        vfs.mount("/m", other.clone());
        assert!(vfs.lookup("/m/f").is_ok());
        assert_eq!(vfs.lookup("/m/under").err(), Some(Errno::ENOENT));
        assert_ne!(vfs.device_of("/m/f", true).unwrap(), root_dev);
        assert!(vfs.is_mount_point("/m"));
        assert!(!vfs.is_mount_point("/m/f"));
        // 下にマウントがあるうちは外せない。ルートも外せない
        vfs.mkdir("/m/inner", 0o755).unwrap();
        vfs.mount("/m/inner", Arc::new(crate::fs::tmpfs::Tmpfs::new()));
        assert_eq!(vfs.unmount("/m").err(), Some(Errno::EBUSY));
        assert_eq!(vfs.unmount("/").err(), Some(Errno::EBUSY));
        assert_eq!(
            vfs.unmount("/m/f").err(),
            Some(Errno::EINVAL),
            "マウントポイントでない"
        );
        assert!(vfs.unmount("/m/inner").is_ok());
        // 外すと、外したファイルシステムが返り、下のものがまた見える
        let gone = vfs.unmount("/m").unwrap();
        assert!(Arc::ptr_eq(&gone, &other));
        assert!(vfs.lookup("/m/under").is_ok());
        assert_eq!(vfs.lookup("/m/f").err(), Some(Errno::ENOENT));
    }

    fn scoped(vfs: &Vfs, dir: &str, path: &str, rules: Resolve) -> Result<String, Errno> {
        vfs.resolve_scoped(dir, path, true, rules)
    }

    #[test]
    fn without_rules_scoped_resolution_is_the_usual_one() {
        let vfs = scoped_vfs();
        let none = Resolve::default();
        assert_eq!(scoped(&vfs, "/d", "rel", none).as_deref(), Ok("/d/x"));
        assert_eq!(scoped(&vfs, "/d", "up", none).as_deref(), Ok("/a"));
        assert_eq!(scoped(&vfs, "/d", "/a", none).as_deref(), Ok("/a"));
        assert_eq!(scoped(&vfs, "/d", "../m/f", none).as_deref(), Ok("/m/f"));
        assert_eq!(scoped(&vfs, "/", "proc/exe", none).as_deref(), Ok("/a"));
        // 最後がないもの(O_CREAT で作る)も、たどり着く先のパスを返す
        assert_eq!(scoped(&vfs, "/d", "new", none).as_deref(), Ok("/d/new"));
    }

    #[test]
    fn resolve_no_symlinks_refuses_every_link_on_the_way() {
        let vfs = scoped_vfs();
        let rules = Resolve {
            no_symlinks: true,
            ..Resolve::default()
        };
        assert_eq!(scoped(&vfs, "/d", "rel", rules), Err(Errno::ELOOP));
        assert_eq!(scoped(&vfs, "/d", "link_to_d/x", rules), Err(Errno::ELOOP));
        assert_eq!(scoped(&vfs, "/", "proc/exe", rules), Err(Errno::ELOOP));
        assert_eq!(scoped(&vfs, "/d", "sub/../x", rules).as_deref(), Ok("/d/x"));
        // 最後の要素を追わないなら(O_NOFOLLOW)、リンクそのものを指せる
        assert_eq!(
            vfs.resolve_scoped("/d", "rel", false, rules).as_deref(),
            Ok("/d/rel")
        );
    }

    #[test]
    fn resolve_beneath_keeps_the_walk_inside_the_directory() {
        let vfs = scoped_vfs();
        let rules = Resolve {
            beneath: true,
            ..Resolve::default()
        };
        assert_eq!(scoped(&vfs, "/d", "x", rules).as_deref(), Ok("/d/x"));
        assert_eq!(scoped(&vfs, "/d", "sub/../x", rules).as_deref(), Ok("/d/x"));
        assert_eq!(scoped(&vfs, "/d", "rel", rules).as_deref(), Ok("/d/x"));
        // 外に出るもの:絶対パス、.. で上へ、外を指すリンク、絶対パスのリンク
        assert_eq!(scoped(&vfs, "/d", "/a", rules), Err(Errno::EXDEV));
        assert_eq!(scoped(&vfs, "/d", "../a", rules), Err(Errno::EXDEV));
        assert_eq!(scoped(&vfs, "/d", "up", rules), Err(Errno::EXDEV));
        assert_eq!(scoped(&vfs, "/d", "abs", rules), Err(Errno::EXDEV));
        // 基準のディレクトリへのリンクを通っていても、外に出なければよい
        assert_eq!(
            scoped(&vfs, "/d/link_to_d", "x", rules).as_deref(),
            Ok("/d/x")
        );
        // マジックリンクは、範囲を決めた解決では使えない
        assert_eq!(scoped(&vfs, "/proc", "exe", rules), Err(Errno::EXDEV));
    }

    #[test]
    fn resolve_in_root_treats_the_directory_as_the_root() {
        let vfs = scoped_vfs();
        let rules = Resolve {
            in_root: true,
            ..Resolve::default()
        };
        assert_eq!(scoped(&vfs, "/d", "/x", rules).as_deref(), Ok("/d/x"));
        assert_eq!(scoped(&vfs, "/d", "../../x", rules).as_deref(), Ok("/d/x"));
        // 絶対パスのリンクも、この根から(/x → /d/x)
        assert_eq!(scoped(&vfs, "/d", "abs", rules).as_deref(), Ok("/d/x"));
        assert_eq!(scoped(&vfs, "/d", "up", rules).as_deref(), Ok("/d/a"));
        assert_eq!(scoped(&vfs, "/proc", "exe", rules), Err(Errno::EXDEV));
    }

    #[test]
    fn resolve_no_xdev_refuses_to_cross_a_mount() {
        let vfs = scoped_vfs();
        let rules = Resolve {
            no_xdev: true,
            ..Resolve::default()
        };
        assert_eq!(scoped(&vfs, "/", "m/f", rules), Err(Errno::EXDEV));
        assert_eq!(scoped(&vfs, "/m", "f", rules).as_deref(), Ok("/m/f"));
        assert_eq!(scoped(&vfs, "/m", "../a", rules), Err(Errno::EXDEV));
        assert_eq!(scoped(&vfs, "/m", "/m/f", rules), Err(Errno::EXDEV));
        assert_eq!(scoped(&vfs, "/d", "up", rules).as_deref(), Ok("/a"));
    }

    #[test]
    fn resolve_no_magiclinks_refuses_proc_links_only() {
        let vfs = scoped_vfs();
        let rules = Resolve {
            no_magiclinks: true,
            ..Resolve::default()
        };
        assert_eq!(scoped(&vfs, "/", "proc/exe", rules), Err(Errno::ELOOP));
        assert_eq!(scoped(&vfs, "/d", "up", rules).as_deref(), Ok("/a"));
    }

    #[test]
    fn cached_names_are_forgotten_when_they_change() {
        let vfs = tmp_vfs();
        assert!(vfs.lookup("/a").is_ok());
        assert!(vfs.lookup("/d/x").is_ok());
        vfs.unlink("/a", false).unwrap();
        assert_eq!(vfs.lookup("/a").err(), Some(Errno::ENOENT));
        // ディレクトリを動かすと、中の名前も古いパスでは見つからない
        vfs.rename("/d", "/e", false).unwrap();
        assert_eq!(vfs.lookup("/d/x").err(), Some(Errno::ENOENT));
        assert!(vfs.lookup("/e/x").is_ok());
        // 同じ名前で作り直したら、新しいほうが見える
        vfs.create("/a", 0o600).unwrap();
        assert_eq!(vfs.lookup("/a").unwrap().stat().mode, 0o600);
        vfs.symlink("/e", "/l").unwrap();
        assert!(vfs.lookup("/l/x").is_ok());
        vfs.unlink("/l", false).unwrap();
        assert_eq!(vfs.lookup("/l/x").err(), Some(Errno::ENOENT));
    }

    #[test]
    fn remembered_missing_names_are_forgotten_when_created() {
        let vfs = tmp_vfs();
        for (path, make) in [("/n1", 0), ("/n2", 1), ("/n3", 2), ("/n4", 3), ("/n5", 4)] {
            assert_eq!(vfs.lookup(path).err(), Some(Errno::ENOENT));
            match make {
                0 => drop(vfs.create(path, 0o644).unwrap()),
                1 => vfs.mkdir(path, 0o755).unwrap(),
                2 => vfs.symlink("/a", path).unwrap(),
                3 => vfs.link("/a", path, false).unwrap(),
                _ => vfs.rename("/a", path, false).unwrap(),
            }
            assert!(vfs.lookup(path).is_ok(), "{path}");
        }
        // 「ない」ディレクトリの下も「ない」
        assert_eq!(vfs.lookup("/nodir/x").err(), Some(Errno::ENOENT));
        vfs.mkdir("/nodir", 0o755).unwrap();
        vfs.create("/nodir/x", 0o644).unwrap();
        assert!(vfs.lookup("/nodir/x").is_ok());
    }

    #[test]
    fn filesystems_that_change_by_themselves_are_not_cached() {
        let fs = Arc::new(Changing(crate::sync::SpinLock::new(true)));
        let vfs = tmp_vfs();
        vfs.mount("/proc", fs.clone());
        assert!(vfs.lookup("/proc/now").is_ok());
        *fs.0.lock() = false; // プロセスが終わった
        assert_eq!(vfs.lookup("/proc/now").err(), Some(Errno::ENOENT));
    }
}
