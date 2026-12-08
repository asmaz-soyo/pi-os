//! inotify:ファイルやディレクトリの変化(作られた、消された、書かれた、…)を、読める出来事として受け取る。
//!
//! Linux の inotify は inode を見張るが、Pi-OS は **パス**(リンクを解決した絶対パス)で見張る。
//! 名前を変える操作は全部 Vfs を通るので、そこで知らせる(作る、消す、移す)。中身と属性の変化
//! (書く、chmod、開く・閉じる)は、パスを知っているシステムコールの側で知らせる。
//! 見張っているディレクトリを移すと、見張りのパスも書き換える。
//!
//! 出来事は、見張っているもの自身(名前なし)と、その親のディレクトリ(名前つき)の両方に届く。
//! ただし作る・消す・移すは親だけに、DELETE_SELF・MOVE_SELF は自身だけに届く(Linux と同じ)。

use crate::Errno;
use crate::fs::vfs::{File, FileKind, Stat};
use crate::sync::SpinLock;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

pub const IN_ACCESS: u32 = 0x1;
pub const IN_MODIFY: u32 = 0x2;
pub const IN_ATTRIB: u32 = 0x4;
pub const IN_CLOSE_WRITE: u32 = 0x8;
pub const IN_CLOSE_NOWRITE: u32 = 0x10;
pub const IN_OPEN: u32 = 0x20;
pub const IN_MOVED_FROM: u32 = 0x40;
pub const IN_MOVED_TO: u32 = 0x80;
pub const IN_CREATE: u32 = 0x100;
pub const IN_DELETE: u32 = 0x200;
pub const IN_DELETE_SELF: u32 = 0x400;
pub const IN_MOVE_SELF: u32 = 0x800;
pub const IN_Q_OVERFLOW: u32 = 0x4000;
pub const IN_IGNORED: u32 = 0x8000;
pub const IN_ONLYDIR: u32 = 0x0100_0000;
pub const IN_DONT_FOLLOW: u32 = 0x0200_0000;
pub const IN_EXCL_UNLINK: u32 = 0x0400_0000;
pub const IN_MASK_CREATE: u32 = 0x1000_0000;
pub const IN_MASK_ADD: u32 = 0x2000_0000;
pub const IN_ISDIR: u32 = 0x4000_0000;
pub const IN_ONESHOT: u32 = 0x8000_0000;
/// 見張れる出来事の全部
pub const IN_ALL_EVENTS: u32 = 0xfff;

/// 親のディレクトリに(名前つきで)届く出来事
const CHILD_EVENTS: u32 = IN_ACCESS
    | IN_MODIFY
    | IN_ATTRIB
    | IN_CLOSE_WRITE
    | IN_CLOSE_NOWRITE
    | IN_OPEN
    | IN_MOVED_FROM
    | IN_MOVED_TO
    | IN_CREATE
    | IN_DELETE;
/// 見張っているもの自身に届く出来事
const SELF_EVENTS: u32 = IN_ACCESS
    | IN_MODIFY
    | IN_ATTRIB
    | IN_CLOSE_WRITE
    | IN_CLOSE_NOWRITE
    | IN_OPEN
    | IN_DELETE_SELF
    | IN_MOVE_SELF;

/// ためておける出来事の数(超えたら IN_Q_OVERFLOW を 1 つ置いて捨てる。Linux の既定と同じ)
pub const MAX_QUEUED: usize = 16384;
/// 1 つの inotify が持てる見張りの数
pub const MAX_WATCHES: usize = 8192;

/// 1 つの出来事(struct inotify_event)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub wd: i32,
    pub mask: u32,
    pub cookie: u32,
    pub name: String,
}

impl Event {
    /// 名前の長さ(NUL を含め、16 バイトの倍数に詰める。名前がなければ 0)
    fn name_len(&self) -> usize {
        if self.name.is_empty() {
            0
        } else {
            (self.name.len() + 1).div_ceil(16) * 16
        }
    }

    /// 読み出したときの大きさ
    pub fn size(&self) -> usize {
        16 + self.name_len()
    }

    /// `out` に struct inotify_event として書く
    fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.wd.to_le_bytes());
        out.extend_from_slice(&self.mask.to_le_bytes());
        out.extend_from_slice(&self.cookie.to_le_bytes());
        out.extend_from_slice(&(self.name_len() as u32).to_le_bytes());
        let start = out.len();
        out.extend_from_slice(self.name.as_bytes());
        out.resize(start + self.name_len(), 0);
    }
}

struct Watch {
    path: String,
    mask: u32,
}

#[derive(Default)]
struct State {
    watches: BTreeMap<i32, Watch>,
    next_wd: i32,
    queue: VecDeque<Event>,
}

impl State {
    fn push(&mut self, ev: Event) {
        // 読まれていない最後の出来事と同じなら、まとめる(Linux と同じ)
        if self.queue.back() == Some(&ev) {
            return;
        }
        if self.queue.len() >= MAX_QUEUED {
            if self.queue.back().is_some_and(|e| e.mask != IN_Q_OVERFLOW) {
                self.queue.push_back(Event {
                    wd: -1,
                    mask: IN_Q_OVERFLOW,
                    cookie: 0,
                    name: String::new(),
                });
            }
            return;
        }
        self.queue.push_back(ev);
    }

    /// 見張りを外し、IN_IGNORED を置く
    fn drop_watch(&mut self, wd: i32) {
        if self.watches.remove(&wd).is_some() {
            self.push(Event {
                wd,
                mask: IN_IGNORED,
                cookie: 0,
                name: String::new(),
            });
        }
    }
}

/// inotify のインスタンス(inotify_init1 が返す fd の中身)
pub struct Inotify {
    state: SpinLock<State>,
    /// 出来事が来るのを待つタスク
    wq: crate::wait::WaitQueue,
}

/// 生きている inotify(出来事を配る先)。見張りを持つものだけを数える
static INSTANCES: SpinLock<Vec<Weak<Inotify>>> = SpinLock::new(Vec::new());
/// INSTANCES の数(0 なら、出来事を作る手間を省く)
static ACTIVE: AtomicUsize = AtomicUsize::new(0);
/// 名前を移すときの cookie(MOVED_FROM と MOVED_TO を組にする)
static COOKIE: AtomicU32 = AtomicU32::new(1);

impl Inotify {
    pub fn new() -> Arc<Self> {
        let me = Arc::new(Self {
            state: SpinLock::new(State {
                next_wd: 1,
                ..State::default()
            }),
            wq: crate::wait::WaitQueue::new(),
        });
        let mut all = INSTANCES.lock();
        all.retain(|w| w.strong_count() > 0);
        all.push(Arc::downgrade(&me));
        ACTIVE.store(all.len(), Ordering::Relaxed);
        me
    }

    /// `path`(解決済みの絶対パス)を見張る。同じパスをもう見張っていれば、その番号のまま
    /// マスクを替える(IN_MASK_ADD なら足す、IN_MASK_CREATE なら EEXIST)
    pub fn add_watch(&self, path: &str, mask: u32) -> Result<i32, Errno> {
        if mask & IN_ALL_EVENTS == 0 || mask & IN_MASK_ADD != 0 && mask & IN_MASK_CREATE != 0 {
            return Err(Errno::EINVAL);
        }
        let mut s = self.state.lock();
        if let Some((&wd, w)) = s.watches.iter_mut().find(|(_, w)| w.path == path) {
            if mask & IN_MASK_CREATE != 0 {
                return Err(Errno::EEXIST);
            }
            w.mask = if mask & IN_MASK_ADD != 0 {
                w.mask | mask
            } else {
                mask
            };
            return Ok(wd);
        }
        if s.watches.len() >= MAX_WATCHES {
            return Err(Errno::ENOSPC);
        }
        let wd = s.next_wd;
        s.next_wd += 1;
        s.watches.insert(
            wd,
            Watch {
                path: String::from(path),
                mask,
            },
        );
        Ok(wd)
    }

    /// 見張りを外す(IN_IGNORED が読める)。なければ EINVAL
    pub fn rm_watch(&self, wd: i32) -> Result<(), Errno> {
        let mut s = self.state.lock();
        if !s.watches.contains_key(&wd) {
            return Err(Errno::EINVAL);
        }
        s.drop_watch(wd);
        drop(s);
        self.wq.wake_all();
        Ok(())
    }

    /// `path` に出来事 `mask` が起きた(SELF と CHILD の振り分けは、ここでする)
    fn deliver(&self, path: &str, mask: u32, cookie: u32) {
        self.deliver_to(path, mask, cookie, false)
    }

    /// `self_only` なら、親のディレクトリには届けない
    fn deliver_to(&self, path: &str, mask: u32, cookie: u32, self_only: bool) {
        let isdir = mask & IN_ISDIR;
        let (parent, name) = split(path);
        let mut s = self.state.lock();
        let mut fired = Vec::new();
        for (&wd, w) in &s.watches {
            let (bits, name) = if w.path == path {
                (mask & SELF_EVENTS & w.mask, "")
            } else if w.path == parent && path != "/" && !self_only {
                (mask & CHILD_EVENTS & w.mask, name)
            } else {
                continue;
            };
            if bits != 0 {
                fired.push((wd, w.mask, bits | isdir, String::from(name)));
            }
        }
        if fired.is_empty() {
            return;
        }
        for (wd, wmask, bits, name) in fired {
            let cookie = if bits & (IN_MOVED_FROM | IN_MOVED_TO) != 0 {
                cookie
            } else {
                0
            };
            s.push(Event {
                wd,
                mask: bits,
                cookie,
                name,
            });
            // 消えたもの、1 回だけの見張り:見張りを外す
            if bits & IN_DELETE_SELF != 0 || wmask & IN_ONESHOT != 0 {
                s.drop_watch(wd);
            }
        }
        drop(s);
        self.wq.wake_all();
    }

    /// `old` から `new` へ移った:その下を見張っているパスを書き換える
    fn moved(&self, old: &str, new: &str) {
        for w in self.state.lock().watches.values_mut() {
            if let Some(rest) = w.path.strip_prefix(old)
                && (rest.is_empty() || rest.starts_with('/'))
            {
                w.path = alloc::format!("{new}{rest}");
            }
        }
    }

    /// 読めるだけの出来事を取り出す。最初の 1 つも入らなければ EINVAL
    fn take(&self, room: usize) -> Option<Result<Vec<u8>, Errno>> {
        let mut s = self.state.lock();
        let first = s.queue.front()?;
        if first.size() > room {
            return Some(Err(Errno::EINVAL));
        }
        let mut out = Vec::new();
        while let Some(ev) = s.queue.front() {
            if out.len() + ev.size() > room {
                break;
            }
            ev.write(&mut out);
            s.queue.pop_front();
        }
        Some(Ok(out))
    }

    /// まだ読まれていないバイト数(ioctl FIONREAD)
    pub fn pending_bytes(&self) -> usize {
        self.state.lock().queue.iter().map(Event::size).sum()
    }
}

/// `/a/b` → (`/a`, `b`)、`/a` → (`/`, `a`)
fn split(path: &str) -> (&str, &str) {
    match path.rfind('/') {
        Some(0) => ("/", &path[1..]),
        Some(i) => (&path[..i], &path[i + 1..]),
        None => ("", path),
    }
}

/// 見張っている人がいるか(いなければ、出来事を作らなくてよい)
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed) > 0
}

fn each(f: impl Fn(&Inotify)) {
    let all: Vec<Arc<Inotify>> = INSTANCES.lock().iter().filter_map(Weak::upgrade).collect();
    for i in all {
        f(&i);
    }
}

/// `path`(解決済みの絶対パス)に出来事 `mask` が起きたことを知らせる
pub fn event(path: &str, mask: u32) {
    if active() {
        each(|i| i.deliver(path, mask, 0));
    }
}

/// `path` 自身にだけ知らせる(リンク数が変わったときの IN_ATTRIB。親には届かない。Linux と同じ)
pub fn event_self(path: &str, mask: u32) {
    if active() {
        each(|i| i.deliver_to(path, mask, 0, true));
    }
}

/// `old` を `new` に移したことを知らせる(MOVED_FROM / MOVED_TO を同じ cookie で、MOVE_SELF も)
pub fn rename(old: &str, new: &str, isdir: bool) {
    if !active() {
        return;
    }
    let cookie = COOKIE.fetch_add(1, Ordering::Relaxed);
    let dir = if isdir { IN_ISDIR } else { 0 };
    each(|i| {
        i.deliver(old, IN_MOVED_FROM | IN_MOVE_SELF | dir, cookie);
        i.deliver(new, IN_MOVED_TO | dir, cookie);
        i.moved(old, new);
    });
}

impl File for Inotify {
    fn stat(&self) -> Stat {
        Stat {
            kind: FileKind::Regular,
            mode: 0o600,
            ino: 0x2_0003,
            ..Default::default()
        }
    }

    fn read(&self, offset: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        self.read_with(offset, buf, false)
    }

    fn read_with(&self, _offset: u64, buf: &mut [u8], nonblock: bool) -> Result<usize, Errno> {
        let out = match self.take(buf.len()) {
            Some(r) => r?,
            None if nonblock => return Err(Errno::EAGAIN),
            None => crate::wait::wait_event_intr(&[&self.wq], || self.take(buf.len()))??,
        };
        buf[..out.len()].copy_from_slice(&out);
        Ok(out.len())
    }

    fn poll_readable(&self) -> bool {
        !self.state.lock().queue.is_empty()
    }

    fn is_read_only(&self) -> bool {
        false
    }

    fn as_any(&self) -> Option<&dyn core::any::Any> {
        Some(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;

    /// 読める出来事を全部取り出す
    fn events(i: &Inotify) -> Vec<Event> {
        let mut buf = vec![0u8; 4096];
        let n = i.read_with(0, &mut buf, true).unwrap_or(0);
        let mut out = Vec::new();
        let mut at = 0;
        while at < n {
            let w = |k: usize| u32::from_le_bytes(buf[at + k..at + k + 4].try_into().unwrap());
            let len = w(12) as usize;
            let raw = &buf[at + 16..at + 16 + len];
            let name = core::str::from_utf8(raw).unwrap().trim_end_matches('\0');
            out.push(Event {
                wd: w(0) as i32,
                mask: w(4),
                cookie: w(8),
                name: String::from(name),
            });
            at += 16 + len;
        }
        out
    }

    fn ev(wd: i32, mask: u32, name: &str) -> Event {
        Event {
            wd,
            mask,
            cookie: 0,
            name: String::from(name),
        }
    }

    #[test]
    fn a_watched_directory_hears_about_its_children_with_names() {
        let i = Inotify::new();
        let wd = i.add_watch("/u1/dir", IN_ALL_EVENTS).unwrap();
        i.deliver("/u1/dir/a.txt", IN_CREATE, 0);
        i.deliver("/u1/dir/a.txt", IN_MODIFY, 0);
        i.deliver("/u1/dir/sub", IN_CREATE | IN_ISDIR, 0);
        i.deliver("/u1/other/b", IN_CREATE, 0);
        i.deliver("/u1/dir/sub/deep", IN_CREATE, 0);
        assert_eq!(
            events(&i),
            [
                ev(wd, IN_CREATE, "a.txt"),
                ev(wd, IN_MODIFY, "a.txt"),
                ev(wd, IN_CREATE | IN_ISDIR, "sub"),
            ]
        );
    }

    #[test]
    fn a_watched_file_hears_self_events_without_a_name() {
        let i = Inotify::new();
        let wd = i.add_watch("/u2/f", IN_MODIFY | IN_DELETE_SELF).unwrap();
        // 見張っていない出来事は届かない。作る・消すは親だけに届く
        i.deliver("/u2/f", IN_OPEN, 0);
        i.deliver("/u2/f", IN_MODIFY, 0);
        i.deliver("/u2/f", IN_MODIFY, 0); // 同じものが続けばまとめる
        i.deliver("/u2/f", IN_DELETE | IN_DELETE_SELF, 0);
        assert_eq!(
            events(&i),
            [
                ev(wd, IN_MODIFY, ""),
                ev(wd, IN_DELETE_SELF, ""),
                ev(wd, IN_IGNORED, ""),
            ]
        );
        assert_eq!(i.rm_watch(wd), Err(Errno::EINVAL), "already gone");
    }

    #[test]
    fn the_same_path_keeps_its_watch_descriptor() {
        let i = Inotify::new();
        let wd = i.add_watch("/u3", IN_CREATE).unwrap();
        assert_eq!(i.add_watch("/u3", IN_DELETE | IN_MASK_ADD), Ok(wd));
        assert_eq!(
            i.add_watch("/u3", IN_DELETE | IN_MASK_CREATE),
            Err(Errno::EEXIST)
        );
        assert_eq!(
            i.add_watch("/u3", IN_ONLYDIR),
            Err(Errno::EINVAL),
            "no events"
        );
        assert_eq!(i.add_watch("/u3b", IN_CREATE), Ok(wd + 1));
        i.deliver("/u3/x", IN_CREATE, 0);
        i.deliver("/u3/x", IN_DELETE, 0);
        assert_eq!(events(&i), [ev(wd, IN_CREATE, "x"), ev(wd, IN_DELETE, "x")]);
        assert_eq!(i.rm_watch(wd), Ok(()));
        assert_eq!(events(&i), [ev(wd, IN_IGNORED, "")]);
    }

    #[test]
    fn a_rename_pairs_moved_from_and_to_and_follows_the_watch() {
        let i = Inotify::new();
        let dir = i.add_watch("/u4", IN_ALL_EVENTS).unwrap();
        let sub = i.add_watch("/u4/old", IN_ALL_EVENTS).unwrap();
        let all = |i: &Inotify| {
            i.deliver("/u4/old", IN_MOVED_FROM | IN_MOVE_SELF | IN_ISDIR, 7);
            i.deliver("/u4/new", IN_MOVED_TO | IN_ISDIR, 7);
            i.moved("/u4/old", "/u4/new");
        };
        all(&i);
        let got = events(&i);
        assert_eq!(got.len(), 3);
        assert_eq!(
            (got[0].wd, got[0].mask, got[0].cookie),
            (dir, IN_MOVED_FROM | IN_ISDIR, 7)
        );
        assert_eq!((got[1].wd, got[1].mask), (sub, IN_MOVE_SELF | IN_ISDIR));
        assert_eq!(
            (got[2].wd, got[2].mask, got[2].cookie),
            (dir, IN_MOVED_TO | IN_ISDIR, 7)
        );
        assert_eq!(got[2].name, "new");
        // 移ったあとも、同じ見張りで中の出来事が届く
        i.deliver("/u4/new/f", IN_CREATE, 0);
        assert_eq!(events(&i), [ev(sub, IN_CREATE, "f")]);
    }

    #[test]
    fn oneshot_watches_fire_once() {
        let i = Inotify::new();
        let wd = i.add_watch("/u5", IN_CREATE | IN_ONESHOT).unwrap();
        i.deliver("/u5/a", IN_CREATE, 0);
        i.deliver("/u5/b", IN_CREATE, 0);
        assert_eq!(events(&i), [ev(wd, IN_CREATE, "a"), ev(wd, IN_IGNORED, "")]);
    }

    #[test]
    fn reads_return_whole_padded_events_only() {
        let i = Inotify::new();
        let wd = i.add_watch("/u6", IN_CREATE).unwrap();
        i.deliver("/u6/abc", IN_CREATE, 0);
        i.deliver("/u6/0123456789abcdef", IN_CREATE, 0);
        // 名前は NUL を含めて 16 バイトの倍数:16 + 16、16 + 32
        assert_eq!(i.pending_bytes(), 32 + 48);
        let mut small = [0u8; 20];
        assert_eq!(i.read_with(0, &mut small, true), Err(Errno::EINVAL));
        let mut one = [0u8; 40];
        assert_eq!(i.read_with(0, &mut one, true), Ok(32));
        assert_eq!(&one[16..20], b"abc\0");
        assert_eq!(events(&i), [ev(wd, IN_CREATE, "0123456789abcdef")]);
        let mut buf = [0u8; 64];
        assert_eq!(i.read_with(0, &mut buf, true), Err(Errno::EAGAIN));
        assert!(!i.poll_readable());
    }

    #[test]
    fn a_full_queue_ends_with_one_overflow_event() {
        let i = Inotify::new();
        i.add_watch("/u7", IN_CREATE).unwrap();
        for n in 0..MAX_QUEUED + 10 {
            i.deliver(&alloc::format!("/u7/{n}"), IN_CREATE, 0);
        }
        let s = i.state.lock();
        assert_eq!(s.queue.len(), MAX_QUEUED + 1);
        assert_eq!(
            s.queue.back().map(|e| (e.wd, e.mask)),
            Some((-1, IN_Q_OVERFLOW))
        );
    }
}
