//! プロセス(ユーザープログラムの実行単位)。
//!
//! フェーズ1では同時に動くプロセスは1つだけ(qjs は1プロセスで動く)。
//! マルチタスクはフェーズ2で、ここにスケジューラを足す。

use crate::cred::Credentials;
use crate::exec::Loaded;
use crate::fs::vfs::{FdTable, File, O_RDWR, OpenFile, Vfs};
use crate::mm::user::UserMemory;
use crate::sync::SpinLock;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// mmap で場所を選ぶときに使い始めるアドレス
pub const MMAP_BASE: u64 = 0x0000_4000_0000_0000;

/// プロセスの終わり方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitStatus {
    /// exit(n) で終わった
    Code(i32),
    /// シグナルで終わった(フォールト、強制終了)
    Signal(i32),
    /// シグナルで止まった(ジョブ制御。wait4 の WUNTRACED への報告だけに使う)
    Stopped(i32),
    /// SIGCONT で続いた(wait4 の WCONTINUED への報告だけに使う)
    Continued,
}

impl ExitStatus {
    /// wait4 が返す値(Linux と同じ形:終了コードは 8 ビット左、シグナルは下位 7 ビット)
    pub fn wait_status(self) -> u32 {
        match self {
            Self::Code(n) => ((n as u32) & 0xff) << 8,
            Self::Signal(s) => (s as u32) & 0x7f,
            Self::Stopped(s) => (((s as u32) & 0xff) << 8) | 0x7f,
            Self::Continued => 0xffff,
        }
    }

    /// シェルが `$?` に入れる値(シグナルなら 128 + 番号)
    pub fn shell_code(self) -> i32 {
        match self {
            Self::Code(n) => n,
            Self::Signal(s) | Self::Stopped(s) => 128 + s,
            Self::Continued => 0,
        }
    }
}

/// 新しいユーザー空間を作る関数(BSP が用意する。fork と execve で使う)
pub type SpaceFactory = fn() -> Result<alloc::boxed::Box<dyn hal::mmu::AddressSpace>, crate::Errno>;

fn no_space() -> Result<alloc::boxed::Box<dyn hal::mmu::AddressSpace>, crate::Errno> {
    Err(crate::Errno::ENOMEM)
}

pub struct Process {
    /// スレッドの番号(gettid)。タスクの番号と同じ
    pub pid: Pid,
    /// スレッドのグループ(= プロセス)の番号(getpid)。最初のスレッドの番号
    pub tgid: Pid,
    /// スレッドが終わるときに 0 を書いて futex で起こす場所(set_tid_address、CLONE_CHILD_CLEARTID)
    pub clear_child_tid: u64,
    /// プログラムの名前(/proc/<pid>/status の Name)
    pub name: String,
    /// 実行しているプログラムのファイル(リンクをたどり切った絶対パス。/proc/<pid>/exe)。
    /// カーネルが直接作り、まだ execve していないものは空
    pub exe: String,
    /// 親のプロセス(カーネルが直接動かしたものは 0)
    pub ppid: Pid,
    pub new_space: SpaceFactory,
    pub mem: UserMemory,
    /// プログラムの入口と初期スタック
    pub entry: Loaded,
    pub fds: FdTable,
    /// 今のディレクトリと umask(CLONE_FS のスレッドどうしで共有する)
    fs: Arc<SpinLock<FsInfo>>,
    pub vfs: Arc<Vfs>,
    /// 誰として動いているか(ADR-0005)
    pub cred: Credentials,
    /// シグナルのハンドラの設定(スレッドで共有する。CLONE_SIGHAND)
    pub sig_actions: Arc<SpinLock<crate::signal::Actions>>,
    /// マスクしているシグナル(スレッドごと)
    pub sig_blocked: u64,
    /// シグナル用の別のスタック(sigaltstack):(場所, フラグ, 大きさ)。大きさ 0 はなし
    pub sig_altstack: (u64, i32, u64),
    /// rt_sigsuspend で差し替える前のマスク(ハンドラから戻るときに、これに戻す)
    pub saved_mask: Option<u64>,
    /// シグナルで EINTR になったシステムコール:(番号, 元の x0)。SA_RESTART ならやり直す
    pub restart: Option<(u64, u64)>,
    /// リアルタイム優先度(0 = 通常 SCHED_OTHER、1〜99 = SCHED_FIFO)
    pub rt_priority: u8,
    /// 動いてよいコア(ビット。sched_setaffinity。fork とスレッドは受け継ぐ)
    pub cpu_affinity: u64,
    /// 資源の上限(スレッドで共有する。fork は写す)
    pub rlimits: Arc<SpinLock<crate::rlimit::Limits>>,
    /// vfork の子なら、親が待っている印。execve でメモリが替わるか、終わって捨てられると親を起こす
    pub vfork_release: Option<VforkRelease>,
}

/// vfork(clone の CLONE_VFORK)の親が、子がメモリを使い終わるまで待つための印
pub struct Vfork {
    done: core::sync::atomic::AtomicBool,
    wq: crate::wait::WaitQueue,
}

impl Vfork {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            done: core::sync::atomic::AtomicBool::new(false),
            wq: crate::wait::WaitQueue::new(),
        })
    }

    /// 子がもう execve したか、終わったか
    pub fn is_done(&self) -> bool {
        self.done.load(core::sync::atomic::Ordering::SeqCst)
    }

    /// 子が execve するか終わるまで待つ。Linux と同じく、シグナルでは中断しない
    pub fn wait(&self) {
        crate::wait::wait_event(&[&self.wq], None, || self.is_done().then_some(()));
    }
}

/// vfork の子が持つ。捨てると(execve で新しいメモリに替えたとき、終わったとき)親を起こす
pub struct VforkRelease(Arc<Vfork>);

impl VforkRelease {
    pub fn new(v: Arc<Vfork>) -> Self {
        Self(v)
    }
}

impl Drop for VforkRelease {
    fn drop(&mut self) {
        self.0
            .done
            .store(true, core::sync::atomic::Ordering::SeqCst);
        self.0.wq.wake_all();
    }
}

/// 今のディレクトリと umask(Linux の fs_struct)
#[derive(Clone)]
pub struct FsInfo {
    pub cwd: String,
    pub umask: u32,
}

impl Process {
    /// 今のディレクトリ(絶対パス)
    pub fn cwd(&self) -> String {
        self.fs.lock().cwd.clone()
    }

    pub fn set_cwd(&self, cwd: String) {
        self.fs.lock().cwd = cwd;
    }

    pub fn umask(&self) -> u32 {
        self.fs.lock().umask
    }

    pub fn set_umask(&self, umask: u32) {
        self.fs.lock().umask = umask;
    }

    /// 今のディレクトリと umask を、ほかのスレッドと共有せず、自分だけの写しにする(CLONE_FS なし)
    pub fn unshare_fs(&mut self) {
        let copy = self.fs.lock().clone();
        self.fs = Arc::new(SpinLock::new(copy));
    }

    /// `stdio` を fd 0, 1, 2(標準入力・出力・エラー出力)にしたプロセスを作る。
    pub fn new(mut mem: UserMemory, entry: Loaded, vfs: Arc<Vfs>, stdio: Arc<dyn File>) -> Self {
        mem.set_brk(entry.brk);
        mem.set_mmap_next(MMAP_BASE);
        let mut fds = FdTable::new();
        for _ in 0..3 {
            fds.insert(OpenFile::new(stdio.clone(), O_RDWR))
                .expect("empty fd table");
        }
        Self {
            pid: 0,
            tgid: 0,
            clear_child_tid: 0,
            name: String::new(),
            exe: String::new(),
            ppid: 0,
            new_space: no_space,
            mem,
            entry,
            fds,
            fs: Arc::new(SpinLock::new(FsInfo {
                cwd: String::from("/"),
                umask: 0o022,
            })),
            vfs,
            cred: Credentials::root(),
            sig_actions: Arc::new(SpinLock::new(crate::signal::Actions::default())),
            sig_blocked: 0,
            sig_altstack: (0, 0, 0),
            saved_mask: None,
            restart: None,
            rt_priority: 0,
            cpu_affinity: crate::sched::ALL_CPUS,
            rlimits: Arc::new(SpinLock::new(crate::rlimit::Limits::default())),
            vfork_release: None,
        }
    }

    /// マスクを変える(SIGKILL と SIGSTOP は外す)。待ちを中断するかを判断するため、プロセスの
    /// 表にも写しを置く(システムコールの途中は、`Process` が表から取り出されているので)
    pub fn set_sig_blocked(&mut self, mask: u64) {
        self.sig_blocked = mask & !crate::signal::UNBLOCKABLE;
        PROCESSES.set_blocked(self.pid, self.sig_blocked);
    }

    /// 同じグループのスレッドを作る(clone の CLONE_VM | CLONE_FILES | CLONE_THREAD)。
    /// メモリと fd の表は共有し、親(wait4 で待つのは親のプロセスの親)も同じ
    pub fn thread(&self) -> Process {
        Process {
            pid: 0,
            tgid: self.tgid,
            clear_child_tid: 0,
            name: self.name.clone(),
            exe: self.exe.clone(),
            ppid: self.ppid,
            new_space: self.new_space,
            mem: self.mem.share(),
            entry: self.entry,
            fds: self.fds.share(),
            fs: self.fs.clone(), // CLONE_FS:共有する(clone が写しに変えることもある)
            vfs: self.vfs.clone(),
            sig_actions: self.sig_actions.clone(),
            sig_blocked: self.sig_blocked,
            sig_altstack: (0, 0, 0), // 別のスタックはスレッドごと(新しいスレッドは持たない)
            saved_mask: None,
            restart: None,
            cred: self.cred.clone(),
            rt_priority: self.rt_priority,
            cpu_affinity: self.cpu_affinity,
            rlimits: self.rlimits.clone(),
            vfork_release: None,
        }
    }

    /// 自分の複製を作る(fork)。メモリは写し、開いたファイルは共有する。
    pub fn fork(&mut self) -> Result<Process, crate::Errno> {
        let space = (self.new_space)()?;
        let mem = self.mem.fork(space)?;
        Ok(self.child_with(mem))
    }

    /// vfork の子(clone の CLONE_VM):メモリを写さずに共有する。ほかは fork と同じく写す。
    /// 子は execve か _exit しかしない約束で、そのあいだ親は待つ(CLONE_VFORK)
    pub fn vfork_child(&self) -> Process {
        self.child_with(self.mem.share())
    }

    /// プロセス(スレッドのグループ)の番号。グループがまだ決まっていなければ自分の番号
    pub fn process_id(&self) -> Pid {
        if self.tgid == 0 { self.pid } else { self.tgid }
    }

    /// 子のプロセス(fork と vfork):メモリは `mem`、ほかは自分の写し
    fn child_with(&self, mem: UserMemory) -> Process {
        Process {
            pid: 0,
            tgid: 0, // 新しいグループ(番号が決まったら、それと同じにする)
            clear_child_tid: 0,
            name: self.name.clone(),
            exe: self.exe.clone(),
            // 親はプロセス(どのスレッドが fork しても同じ。SIGCHLD もプロセスに届き、
            // どのスレッドも wait4 で待てる)
            ppid: self.process_id(),
            new_space: self.new_space,
            mem,
            entry: self.entry,
            fds: self.fds.clone(),
            fs: Arc::new(SpinLock::new(self.fs.lock().clone())), // fork:写す
            vfs: self.vfs.clone(),
            sig_actions: Arc::new(SpinLock::new(self.sig_actions.lock().clone())),
            sig_blocked: self.sig_blocked,
            sig_altstack: self.sig_altstack, // fork は受け継ぐ
            saved_mask: None,
            restart: None,
            cred: self.cred.clone(),
            rt_priority: self.rt_priority,
            cpu_affinity: self.cpu_affinity,
            rlimits: Arc::new(SpinLock::new(self.rlimits.lock().clone())),
            vfork_release: None,
        }
    }
}

/// プロセスの番号(タスクの番号と同じ)
pub type Pid = crate::sched::Tid;

/// プロセスの表。動いているプロセスと、終わって終了ステータスだけが残ったもの(ゾンビ)を持つ。
/// 子が終わるのを待つ(wait4)タスクの待ち行列
pub static CHILD_WQ: crate::wait::WaitQueue = crate::wait::WaitQueue::new();

/// 表から取り出されている間も引ける、スレッドの情報
struct ThreadInfo {
    ppid: Pid,
    name: String,
    /// スレッドのグループ(= プロセス)
    tgid: Pid,
    /// 実行しているプログラムのファイル(空ならなし)
    exe: String,
    /// 実と保存のユーザー ID(シグナルを送ってよいかの確認に使う)
    ids: crate::cred::Ids,
}

/// wait4 で、終わった子のほかに何を報告してほしいか
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WaitFor {
    /// 止まった子(WUNTRACED)
    pub stopped: bool,
    /// 続いた子(WCONTINUED)
    pub continued: bool,
}

/// 止まっているプロセスが、続けられるのを待つ待ち行列
pub static STOP_WQ: crate::wait::WaitQueue = crate::wait::WaitQueue::new();

/// プロセス(スレッドのグループ)の、止まっているかと、親にまだ報告していない変化
#[derive(Clone, Copy, Default)]
struct StopState {
    stopped: bool,
    /// 親への報告(Stopped か Continued)。wait4 で 1 度だけ取る
    report: Option<ExitStatus>,
}

/// プロセス(スレッドのグループ)ごとの、プロセスグループとセッション
#[derive(Clone, Copy)]
struct Job {
    pgid: Pid,
    sid: Pid,
    /// execve した(親は、exec したあとの子のグループを変えられない)
    execed: bool,
}

pub struct ProcessTable {
    live: SpinLock<BTreeMap<Pid, Process>>,
    /// プロセス(tgid)→ グループとセッション。fork で親から受け継ぐ
    jobs: SpinLock<BTreeMap<Pid, Job>>,
    /// 動いているスレッドの情報。システムコールで取り出されている間も
    /// 引ける(/proc 用、グループのスレッドを探すため)
    info: SpinLock<BTreeMap<Pid, ThreadInfo>>,
    /// 保留中のシグナル(スレッドごとのビットの集まり。ユーザーに戻る直前に配る)。
    /// システムコールの途中で表から取り出されているスレッドにも送れるように、表とは別に持つ
    signals: SpinLock<BTreeMap<Pid, u64>>,
    /// スレッドのマスクの写し(`Process::set_sig_blocked` が書く)
    masks: SpinLock<BTreeMap<Pid, u64>>,
    /// 保留中のシグナルに添えた情報(スレッド, 番号)。タイマのシグナルだけ
    details: SpinLock<BTreeMap<(Pid, u32), crate::signal::SigDetail>>,
    /// 終わったプロセス:番号 → (親の番号, 終わり方)
    zombies: SpinLock<BTreeMap<Pid, (Pid, ExitStatus)>>,
    /// exit_group で終わり方をもう残したグループ(最初のスレッドが exit したら外す)。
    /// ゾンビがあるかで決めると、その間に親が回収したとき、exit がもう一度ゾンビを残してしまう
    group_exited: SpinLock<alloc::collections::BTreeSet<Pid>>,
    /// 止まっている、または止まった・続いたことを親にまだ報告していないプロセス(tgid)
    stops: SpinLock<BTreeMap<Pid, StopState>>,
    /// プロセス(tgid)ごとの、もういない CPU 時間(終わったスレッドの分と、回収した子の分)
    usage: SpinLock<BTreeMap<Pid, Usage>>,
}

/// CPU 時間の (ユーザー, カーネル)(ナノ秒)
pub type CpuTimes = (u64, u64);

fn add(a: CpuTimes, b: CpuTimes) -> CpuTimes {
    (a.0 + b.0, a.1 + b.1)
}

/// プロセスの、もう動いていないスレッドの CPU 時間
#[derive(Clone, Copy, Default)]
struct Usage {
    /// 終わったスレッドの分
    exited: CpuTimes,
    /// wait4 で回収した子(とその子孫)の分
    children: CpuTimes,
}

impl ProcessTable {
    pub const fn new() -> Self {
        Self {
            live: SpinLock::new(BTreeMap::new()),
            jobs: SpinLock::new(BTreeMap::new()),
            info: SpinLock::new(BTreeMap::new()),
            signals: SpinLock::new(BTreeMap::new()),
            masks: SpinLock::new(BTreeMap::new()),
            details: SpinLock::new(BTreeMap::new()),
            zombies: SpinLock::new(BTreeMap::new()),
            group_exited: SpinLock::new(alloc::collections::BTreeSet::new()),
            stops: SpinLock::new(BTreeMap::new()),
            usage: SpinLock::new(BTreeMap::new()),
        }
    }

    /// プロセス `tgid` を止める(止めるシグナル `sig` を配ったとき)。親に報告して SIGCHLD を送る。
    /// もう止まっていれば false
    pub fn stop_group(&self, tgid: Pid, sig: u32) -> bool {
        {
            let mut stops = self.stops.lock();
            let st = stops.entry(tgid).or_default();
            if st.stopped {
                return false;
            }
            *st = StopState {
                stopped: true,
                report: Some(ExitStatus::Stopped(sig as i32)),
            };
        }
        self.notify_parent(tgid);
        true
    }

    /// 止まっているプロセス `tgid` を続ける(SIGCONT を送ったとき)。親に報告して SIGCHLD を送る
    pub fn continue_group(&self, tgid: Pid) {
        {
            let mut stops = self.stops.lock();
            match stops.get_mut(&tgid) {
                Some(st) if st.stopped => {
                    *st = StopState {
                        stopped: false,
                        report: Some(ExitStatus::Continued),
                    }
                }
                _ => return,
            }
        }
        STOP_WQ.wake_all();
        self.notify_parent(tgid);
    }

    pub fn is_stopped(&self, tgid: Pid) -> bool {
        self.stops.lock().get(&tgid).is_some_and(|s| s.stopped)
    }

    /// 子が ptrace で止まった:wait4 で待っている親を起こし、SIGCHLD を送る
    pub fn child_changed(&self, tid: Pid) {
        self.notify_parent(self.group_of(tid).unwrap_or(tid));
    }

    /// 子の様子が変わった(止まった・続いた):wait4 で待っている親を起こし、SIGCHLD を送る
    fn notify_parent(&self, tgid: Pid) {
        CHILD_WQ.wake_all();
        let ppid = self.info.lock().get(&tgid).map_or(0, |i| i.ppid);
        if ppid != 0 {
            let _ = self.send_group(ppid, crate::signal::SIGCHLD);
        }
    }

    /// 止まっているスレッド `tid` を、続けられるか SIGKILL が来るまで眠らせる
    pub fn wait_while_stopped(&self, tid: Pid) {
        let tgid = self.group_of(tid).unwrap_or(tid);
        let kill = crate::signal::bit(crate::signal::SIGKILL);
        crate::wait::wait_event(&[&STOP_WQ], None, || {
            (!self.is_stopped(tgid) || self.pending(tid) & kill != 0).then_some(())
        });
    }

    /// 終わったスレッドの CPU 時間を、そのプロセス(`tgid`)に残す
    pub fn add_thread_time(&self, tgid: Pid, t: CpuTimes) {
        let mut usage = self.usage.lock();
        let u = usage.entry(tgid).or_default();
        u.exited = add(u.exited, t);
    }

    /// プロセスの CPU 時間:今いるスレッドと、終わったスレッドの和(getrusage の RUSAGE_SELF)
    pub fn cpu_time(&self, tgid: Pid) -> CpuTimes {
        let live = self
            .threads_of(tgid)
            .into_iter()
            .map(crate::sched::cpu_time)
            .fold((0, 0), add);
        let exited = self.usage.lock().get(&tgid).map_or((0, 0), |u| u.exited);
        add(live, exited)
    }

    /// 回収した子の CPU 時間の和(RUSAGE_CHILDREN)
    pub fn children_cpu_time(&self, tgid: Pid) -> CpuTimes {
        self.usage.lock().get(&tgid).map_or((0, 0), |u| u.children)
    }

    pub fn insert(&self, pid: Pid, mut p: Process) {
        if p.tgid == 0 {
            p.tgid = pid; // グループがまだない:スレッドが 1 つのプロセス
        }
        if p.tgid == pid {
            // 新しいプロセス:親のグループとセッションを受け継ぐ。親がいなければ(init が動かした)
            // 自分が長の、新しいグループとセッション
            let mut jobs = self.jobs.lock();
            let job = jobs.get(&p.ppid).copied().map_or(
                Job {
                    pgid: pid,
                    sid: pid,
                    execed: false,
                },
                |j| Job { execed: false, ..j },
            );
            jobs.insert(pid, job);
        }
        self.info.lock().insert(
            pid,
            ThreadInfo {
                ppid: p.ppid,
                name: p.name.clone(),
                tgid: p.tgid,
                exe: p.exe.clone(),
                ids: p.cred.ids(),
            },
        );
        self.masks.lock().insert(pid, p.sig_blocked);
        self.live.lock().insert(pid, p);
    }

    pub fn add_info(&self, pid: Pid, ppid: Pid, name: &str) {
        self.info.lock().insert(
            pid,
            ThreadInfo {
                ppid,
                name: String::from(name),
                tgid: pid,
                exe: String::new(),
                ids: Default::default(),
            },
        );
    }

    /// スレッドのユーザー ID が変わった(setuid などと execve のとき)
    pub fn set_ids(&self, pid: Pid, ids: crate::cred::Ids) {
        if let Some(info) = self.info.lock().get_mut(&pid) {
            info.ids = ids;
        }
    }

    /// スレッド `tid` のユーザー ID
    pub fn ids_of(&self, tid: Pid) -> Option<crate::cred::Ids> {
        self.info.lock().get(&tid).map(|i| i.ids)
    }

    /// 実行しているプログラムのファイルを変える(execve のとき)
    pub fn set_exe(&self, pid: Pid, exe: &str) {
        if let Some(info) = self.info.lock().get_mut(&pid) {
            info.exe = String::from(exe);
        }
    }

    /// 実行しているプログラムのファイル(/proc/<pid>/exe)。なければ None
    pub fn exe_of(&self, pid: Pid) -> Option<String> {
        self.info
            .lock()
            .get(&pid)
            .map(|i| i.exe.clone())
            .filter(|e| !e.is_empty())
    }

    /// グループ `tgid` のスレッドの番号
    pub fn threads_of(&self, tgid: Pid) -> alloc::vec::Vec<Pid> {
        self.info
            .lock()
            .iter()
            .filter(|(_, i)| i.tgid == tgid)
            .map(|(pid, _)| *pid)
            .collect()
    }

    /// スレッド `tid` にシグナルを送る(保留にして、眠っていれば起こす)
    pub fn send(&self, tid: Pid, sig: u32) {
        use crate::signal::{SIGCONT, SIGKILL, SIGSTOP, SIGTSTP, SIGTTIN, SIGTTOU, bit, is_stop};
        let tgid = self.group_of(tid).unwrap_or(tid);
        if sig == SIGCONT || is_stop(sig) {
            // SIGCONT と止めるシグナルは打ち消し合う:保留中の相手を、グループのどのスレッドからも捨てる
            let drop: u64 = if sig == SIGCONT {
                bit(SIGSTOP) | bit(SIGTSTP) | bit(SIGTTIN) | bit(SIGTTOU)
            } else {
                bit(SIGCONT)
            };
            let threads = self.threads_of(tgid);
            let mut signals = self.signals.lock();
            for t in threads.iter().chain(core::iter::once(&tid)) {
                if let Some(p) = signals.get_mut(t) {
                    *p &= !drop;
                }
            }
        }
        if sig == SIGCONT {
            // 続けるのは、配る前(ブロックや無視されていても続く)
            self.continue_group(tgid);
        }
        *self.signals.lock().entry(tid).or_default() |= bit(sig);
        if sig == SIGKILL {
            STOP_WQ.wake_all(); // 止まっていても、起きて終わる
        }
        crate::sched::wake(tid);
        crate::wait::POLL_WQ.wake_all();
    }

    /// プロセス(スレッドのグループ `tgid`)に送る。受け取るのは、そのシグナルをブロックしていない
    /// スレッド(最初のスレッドを先に見る。Linux と同じ)。全部がブロックしていれば最初のスレッドで
    /// 保留にする。`sig` が 0 なら、いるかを確かめるだけ。いなければ ESRCH
    pub fn send_group(&self, tgid: Pid, sig: u32) -> Result<(), crate::Errno> {
        let target = self.group_target(tgid, sig)?;
        if sig != 0 {
            self.send(target, sig);
        }
        Ok(())
    }

    /// プロセスに送るシグナルを受け取るスレッド(send_group を見よ)
    fn group_target(&self, tgid: Pid, sig: u32) -> Result<Pid, crate::Errno> {
        let mut threads = self.threads_of(tgid);
        if threads.is_empty() {
            return Err(crate::Errno::ESRCH);
        }
        // 最初のスレッド(番号がグループと同じ)を先頭に
        threads.sort_by_key(|&t| t != tgid);
        let blocked = |t: &Pid| {
            sig != 0
                && self.masks.lock().get(t).copied().unwrap_or(0) & crate::signal::bit(sig) != 0
        };
        Ok(threads
            .iter()
            .copied()
            .find(|t| !blocked(t))
            .unwrap_or(threads[0]))
    }

    /// タイマのシグナルを送る:プロセス `tgid` に(`thread` があればそのスレッドに)、情報を添えて。
    /// 同じタイマのシグナルがまだ保留中なら、送らずにその取りこぼしの回数を増やす(Linux と同じ)。
    /// そのシグナルに残った取りこぼしの回数を返す(相手がいなければ None)
    pub fn send_timer(
        &self,
        tgid: Pid,
        thread: Option<Pid>,
        sig: u32,
        detail: crate::signal::SigDetail,
    ) -> Option<u32> {
        let target = match thread {
            Some(t) if self.group_of(t) == Some(tgid) => t,
            Some(_) => return None,
            None => self.group_target(tgid, sig).ok()?,
        };
        let pending = self.pending(target) & crate::signal::bit(sig) != 0;
        {
            let mut details = self.details.lock();
            if let Some(d) = details.get_mut(&(target, sig))
                && pending
                && d.code == detail.code
                && d.pid == detail.pid
            {
                d.uid = d.uid.saturating_add(1).saturating_add(detail.uid);
                return Some(d.uid);
            }
            details.insert((target, sig), detail);
        }
        self.send(target, sig);
        Some(detail.uid)
    }

    /// スレッド `tid` のグループ
    pub fn group_of(&self, tid: Pid) -> Option<Pid> {
        self.info.lock().get(&tid).map(|i| i.tgid)
    }

    /// 保留中のシグナル(マスクされたものも)
    pub fn pending(&self, tid: Pid) -> u64 {
        self.signals.lock().get(&tid).copied().unwrap_or(0)
    }

    /// マスクされていない保留中のシグナルを 1 つ取り出す(いちばん小さい番号)
    pub fn take_signal(&self, tid: Pid, blocked: u64) -> Option<u32> {
        self.take_signal_detail(tid, blocked).map(|(sig, _)| sig)
    }

    /// プロセス `tgid` のタイマ `id` の、まだ受け取られていないシグナルを捨てる
    /// (timer_settime と timer_delete。古い設定のシグナルが後から届かないように。Linux と同じ)
    pub fn cancel_timer_signal(&self, tgid: Pid, id: u32) {
        let stale: Vec<(Pid, u32)> = self
            .details
            .lock()
            .iter()
            .filter(|(_, d)| d.code == crate::signal::SI_TIMER && d.pid == id)
            .map(|(&key, _)| key)
            .filter(|&(tid, _)| self.group_of(tid) == Some(tgid))
            .collect();
        for (tid, sig) in stale {
            self.details.lock().remove(&(tid, sig));
            if let Some(p) = self.signals.lock().get_mut(&tid) {
                *p &= !crate::signal::bit(sig);
            }
        }
    }

    /// `take_signal` と同じく取り出し、添えた情報(タイマのシグナルなら)も返す
    pub fn take_signal_detail(
        &self,
        tid: Pid,
        blocked: u64,
    ) -> Option<(u32, Option<crate::signal::SigDetail>)> {
        let sig = {
            let mut signals = self.signals.lock();
            let pending = signals.get_mut(&tid)?;
            let sig = crate::signal::next(*pending, blocked)?;
            *pending &= !crate::signal::bit(sig);
            sig
        };
        let detail = self.details.lock().remove(&(tid, sig));
        if let Some(d) = detail
            && d.code == crate::signal::SI_TIMER
        {
            crate::itimer::delivered(self.group_of(tid).unwrap_or(tid), d.pid, d.uid);
        }
        Some((sig, detail))
    }

    /// マスクの写しを書く
    pub fn set_blocked(&self, tid: Pid, mask: u64) {
        self.masks.lock().insert(tid, mask);
    }

    /// 待っているスレッド `tid` を中断するか(マスクされていない保留中のシグナルがある。マスクは写しで見る)
    pub fn interrupted(&self, tid: Pid) -> bool {
        let blocked = self.masks.lock().get(&tid).copied().unwrap_or(0);
        self.has_signal(tid, blocked)
    }

    /// マスクされていない保留中のシグナルがあるか(待っているシステムコールを中断するか)
    pub fn has_signal(&self, tid: Pid, blocked: u64) -> bool {
        crate::signal::next(self.pending(tid), blocked).is_some()
    }

    /// 名前を変える(execve のとき)
    pub fn rename(&self, pid: Pid, name: &str) {
        if let Some(info) = self.info.lock().get_mut(&pid) {
            info.name = String::from(name);
        }
    }

    /// 動いているプロセスの一覧:(番号, 親, 名前)
    pub fn infos(&self) -> alloc::vec::Vec<(Pid, Pid, String)> {
        self.info
            .lock()
            .iter()
            .map(|(pid, i)| (*pid, i.ppid, i.name.clone()))
            .collect()
    }

    pub fn contains(&self, pid: Pid) -> bool {
        self.live.lock().contains_key(&pid)
    }

    /// プロセスを表から取り出す。システムコールの間は表のロックを持たずに済む
    /// (待つシステムコールの間に、ほかのタスクが表を使えるように)。
    pub fn take(&self, pid: Pid) -> Option<Process> {
        self.live.lock().remove(&pid)
    }

    pub fn put_back(&self, pid: Pid, p: Process) {
        self.live.lock().insert(pid, p);
    }

    /// 表に入ったままのプロセスに `f` を使う。
    pub fn with<R>(&self, pid: Pid, f: impl FnOnce(&mut Process) -> R) -> Option<R> {
        self.live.lock().get_mut(&pid).map(f)
    }

    /// スレッドを終える。メモリはここで返し(ほかのスレッドが使っていなければ)、グループの
    /// 最初のスレッドなら終わり方を残す(親が wait4 で受け取る)。ほかのスレッドは何も残さない
    /// execve した(グループの印)
    pub fn mark_execed(&self, tgid: Pid) {
        if let Some(j) = self.jobs.lock().get_mut(&tgid) {
            j.execed = true;
        }
    }

    /// (プロセスグループ, セッション)。`pid` はスレッドの番号でもよい
    pub fn job_of(&self, pid: Pid) -> Option<(Pid, Pid)> {
        let tgid = self.group_of(pid).unwrap_or(pid);
        self.jobs.lock().get(&tgid).map(|j| (j.pgid, j.sid))
    }

    /// プロセスグループ `pgid` のプロセス(tgid)
    pub fn members_of(&self, pgid: Pid) -> alloc::vec::Vec<Pid> {
        self.jobs
            .lock()
            .iter()
            .filter(|(_, j)| j.pgid == pgid)
            .map(|(t, _)| *t)
            .collect()
    }

    /// すべてのプロセス(tgid)
    pub fn all_processes(&self) -> alloc::vec::Vec<Pid> {
        self.jobs.lock().keys().copied().collect()
    }

    /// setpgid:`caller` が、自分か子の `target` をグループ `pgid` に入れる(Linux と同じ確かめ)
    pub fn setpgid(&self, caller: Pid, target: Pid, pgid: Pid) -> Result<(), crate::Errno> {
        use crate::Errno;
        let parent = self.info.lock().get(&target).map(|i| i.ppid);
        let mut jobs = self.jobs.lock();
        let me = *jobs.get(&caller).ok_or(Errno::ESRCH)?;
        let it = *jobs.get(&target).ok_or(Errno::ESRCH)?;
        if target != caller {
            // 自分の子だけ。exec したあとの子は変えられない
            if parent != Some(caller) {
                return Err(Errno::ESRCH);
            }
            if it.execed {
                return Err(Errno::EACCES);
            }
        }
        // 別のセッションの子、セッションの長は変えられない
        if it.sid != me.sid || it.sid == target {
            return Err(Errno::EPERM);
        }
        // 自分の番号でない(新しくない)グループは、同じセッションにもうあること
        if pgid != target && !jobs.values().any(|j| j.pgid == pgid && j.sid == me.sid) {
            return Err(Errno::EPERM);
        }
        jobs.get_mut(&target).expect("checked above").pgid = pgid;
        Ok(())
    }

    /// setsid:新しいセッションとグループを作って、その長になる。もうグループの長なら EPERM
    pub fn setsid(&self, caller: Pid) -> Result<Pid, crate::Errno> {
        let mut jobs = self.jobs.lock();
        if jobs.values().any(|j| j.pgid == caller) {
            return Err(crate::Errno::EPERM);
        }
        let j = jobs.get_mut(&caller).ok_or(crate::Errno::ESRCH)?;
        j.pgid = caller;
        j.sid = caller;
        Ok(caller)
    }

    pub fn exit(&self, pid: Pid, status: ExitStatus) {
        let tgid_of = self.info.lock().get(&pid).map_or(pid, |i| i.tgid);
        self.add_thread_time(tgid_of, crate::sched::cpu_time(pid));
        let info = self.info.lock().remove(&pid);
        crate::ptrace::forget(pid);
        self.signals.lock().remove(&pid);
        self.masks.lock().remove(&pid);
        self.details.lock().retain(|&(t, _), _| t != pid);
        let process = self.live.lock().remove(&pid);
        // 表から取り出されたまま終わることもあるので、親は info からも引く
        let ppid = process
            .as_ref()
            .map(|p| p.ppid)
            .or(info.as_ref().map(|i| i.ppid))
            .unwrap_or(0);
        let tgid = process
            .as_ref()
            .map(|p| p.tgid)
            .or(info.as_ref().map(|i| i.tgid))
            .unwrap_or(pid);
        drop(process);
        // グループとセッション(jobs)は、ゾンビが回収されるまで残す(`reaped`)
        if tgid == pid {
            self.stops.lock().remove(&pid);
            crate::itimer::forget(pid); // 区間タイマもプロセスのもの
        }
        // pidfd で終わるのを待っている人(poll / epoll)を起こす
        crate::wait::POLL_WQ.wake_all();
        // exit_group で、終わり方はもう残してある(親がもう回収したかもしれない)
        if tgid == pid && !self.group_exited.lock().remove(&pid) {
            self.add_zombie(pid, ppid, status);
        }
    }

    /// スレッドのグループ全体を終える(exit_group)。終わり方をすぐ残し、ほかのスレッドには
    /// 強制終了の印を付けて起こす(眠っていれば、目を覚まして印に気づく)。呼んだスレッドは
    /// このあと自分で `exit` する
    pub fn exit_group(&self, me: Pid, tgid: Pid, status: ExitStatus) {
        let ppid = self.info.lock().get(&tgid).map_or(0, |i| i.ppid);
        // 2 つのスレッドが同時に exit_group しても、残すのは最初の 1 回だけ。
        // 印は最初のスレッドの exit で外すので、最初のスレッドがもういなければ付けない
        // (付けたままだと、番号を使い回した次のプロセスがゾンビを残せない)
        let first = {
            let mut done = self.group_exited.lock();
            if self.info.lock().contains_key(&tgid) {
                done.insert(tgid)
            } else {
                !self.zombies.lock().contains_key(&tgid)
            }
        };
        if first {
            self.add_zombie(tgid, ppid, status);
        }
        for t in self.threads_of(tgid) {
            if t != me {
                self.send(t, crate::signal::SIGKILL);
            }
        }
    }

    pub fn add_zombie(&self, pid: Pid, ppid: Pid, status: ExitStatus) {
        self.zombies.lock().insert(pid, (ppid, status));
        CHILD_WQ.wake_all(); // wait4 で待っている親
        // 親に SIGCHLD(既定は無視。シェルはハンドラで受ける)
        if ppid != 0 {
            let _ = self.send_group(ppid, crate::signal::SIGCHLD);
        }
    }

    /// 終わっていれば終わり方を返し、ゾンビを片付ける。
    pub fn try_wait(&self, pid: Pid) -> Option<ExitStatus> {
        let status = self.zombies.lock().remove(&pid).map(|(_, s)| s);
        if status.is_some() {
            self.reaped(pid);
        }
        status
    }

    /// ゾンビが回収された:ここで初めてグループから抜ける。Linux と同じく、終わっても回収されるまでは
    /// グループの一員(パイプラインの先頭がすぐ終わっても、次のコマンドをそのグループに入れられる)
    fn reaped(&self, pid: Pid) {
        self.jobs.lock().remove(&pid);
    }

    /// `ppid` の子(`pid` が Some ならその子だけ)のうち、終わったものを1つ片付けて返す。
    /// `want` で頼まれていれば、止まった・続いた子も報告する(1 度だけ)。
    /// まだ終わっていなければ `Ok(None)`、当てはまる子がいなければ `ECHILD`。
    pub fn wait_child(
        &self,
        ppid: Pid,
        pid: Option<Pid>,
        want: WaitFor,
    ) -> Result<Option<(Pid, ExitStatus, CpuTimes)>, crate::Errno> {
        let matches = |child: Pid| pid.is_none_or(|p| p == child);
        if want.stopped || want.continued {
            let children: Vec<Pid> = self
                .info
                .lock()
                .iter()
                .filter(|(c, i)| i.ppid == ppid && i.tgid == **c && matches(**c))
                .map(|(c, _)| *c)
                .collect();
            let mut stops = self.stops.lock();
            for child in children {
                let Some(st) = stops.get_mut(&child) else {
                    continue;
                };
                let wanted = match st.report {
                    Some(ExitStatus::Stopped(_)) => want.stopped,
                    Some(ExitStatus::Continued) => want.continued,
                    _ => false,
                };
                if wanted {
                    let report = st.report.take().expect("checked above");
                    return Ok(Some((child, report, (0, 0))));
                }
            }
        }
        // ptrace で止まった子(WUNTRACED がなくても報告する)
        if let Some((child, sig)) = crate::ptrace::take_report(ppid, pid) {
            return Ok(Some((child, ExitStatus::Stopped(sig as i32), (0, 0))));
        }
        let found = {
            let mut zombies = self.zombies.lock();
            let found = zombies
                .iter()
                .find(|(child, (parent, _))| *parent == ppid && matches(**child))
                .map(|(child, _)| *child);
            found.map(|child| (child, zombies.remove(&child).expect("found above").1))
        };
        if let Some((child, status)) = found {
            self.reaped(child);
            // 子の時間(子自身と、子が回収した子孫)を親の「子の合計」に移す。
            // exit_group のあとまだ終わっていないスレッドの分も入れる
            let live = self
                .threads_of(child)
                .into_iter()
                .map(crate::sched::cpu_time)
                .fold((0, 0), add);
            let mut usage = self.usage.lock();
            let u = usage.remove(&child).unwrap_or_default();
            let total = add(live, add(u.exited, u.children));
            let parent = usage.entry(ppid).or_default();
            parent.children = add(parent.children, total);
            return Ok(Some((child, status, total)));
        }
        // 子はシステムコールの途中で表(live)の外にいることがあるので、取り出している間も
        // 残る info(番号 → 親)で調べる
        let alive = self
            .info
            .lock()
            .iter()
            // 子のプロセスのスレッドも親は同じなので、グループの最初のスレッドだけを数える
            .any(|(child, i)| i.ppid == ppid && i.tgid == *child && matches(*child));
        // 番号を指定されたときは、スケジューラのタスクとして生きているかでも確かめる
        let alive = alive || pid.is_some_and(crate::sched::is_alive);
        if alive {
            Ok(None)
        } else {
            Err(crate::Errno::ECHILD)
        }
    }
}

impl Default for ProcessTable {
    fn default() -> Self {
        Self::new()
    }
}

/// カーネル全体のプロセスの表。
pub static PROCESSES: ProcessTable = ProcessTable::new();

/// ユーザー空間に戻る直前に必ず呼ばれる(CLAUDE.md:戻る直前の処理は1か所にまとめる)。
///
/// プリエンプション(タイマで印が付いていれば、ほかのタスクに譲る)をここで行う。
/// シグナルの配送とトレースも、後でここに足す。
pub fn before_return_to_user() {
    if crate::sched::take_resched() {
        crate::sched::yield_now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syscall::tests::process;

    #[test]
    fn a_registered_process_is_used_by_with_process() {
        let table = ProcessTable::new();
        let (p, _) = process();
        table.insert(5, p);
        assert_eq!(
            table.with(5, |p| p.cwd()),
            Some(alloc::string::String::from("/"))
        );
        assert_eq!(table.with(6, |_| ()), None);
    }

    #[test]
    fn a_zombie_stays_in_its_group_until_it_is_reaped() {
        // シェルのパイプライン `echo x | nc ...`:1 つ目の子(グループの長)がすぐ終わっても、
        // 回収されるまではグループは残り、2 つ目の子はそこに入れる(Linux と同じ)
        let table = ProcessTable::new();
        let (shell, _) = process();
        table.insert(20, shell); // 親がいないので、自分がセッションの長
        for pid in [21, 22] {
            let (mut child, _) = process();
            child.ppid = 20;
            table.insert(pid, child);
        }
        table.setpgid(20, 21, 21).unwrap();
        table.exit(21, ExitStatus::Code(0));
        assert_eq!(table.job_of(21), Some((21, 20)), "ゾンビもグループにいる");
        assert_eq!(table.setpgid(20, 22, 21), Ok(()));
        // 回収すると、グループから消える
        assert!(
            table
                .wait_child(20, Some(21), WaitFor::default())
                .unwrap()
                .is_some()
        );
        assert_eq!(table.job_of(21), None);
        assert_eq!(table.members_of(21), [22]);
    }

    const STOPPED_TOO: WaitFor = WaitFor {
        stopped: true,
        continued: true,
    };

    #[test]
    fn a_stopped_child_is_reported_once_to_a_parent_that_asks_for_it() {
        // ジョブ制御:止まった子は wait4(WUNTRACED) に 1 度だけ報告される(終わってはいない)
        let table = ProcessTable::new();
        let (mut child, _) = process();
        child.ppid = 7;
        table.insert(8, child);
        assert!(table.stop_group(8, crate::signal::SIGTSTP));
        assert!(table.is_stopped(8));
        assert!(
            !table.stop_group(8, crate::signal::SIGSTOP),
            "もう止まっている"
        );
        // WUNTRACED を付けない待ちには見えない
        assert_eq!(table.wait_child(7, None, WaitFor::default()), Ok(None));
        let (pid, status, _) = table.wait_child(7, None, STOPPED_TOO).unwrap().unwrap();
        assert_eq!(
            (pid, status),
            (8, ExitStatus::Stopped(crate::signal::SIGTSTP as i32))
        );
        assert_eq!(status.wait_status(), 0x147f, "WIFSTOPPED、WSTOPSIG = 20");
        assert_eq!(
            table.wait_child(7, None, STOPPED_TOO),
            Ok(None),
            "報告は 1 度だけ"
        );
        // 続けると、WCONTINUED に報告される
        table.continue_group(8);
        assert!(!table.is_stopped(8));
        let (_, status, _) = table.wait_child(7, None, STOPPED_TOO).unwrap().unwrap();
        assert_eq!(status, ExitStatus::Continued);
        assert_eq!(status.wait_status(), 0xffff);
        table.exit(8, ExitStatus::Code(0));
    }

    #[test]
    fn sigcont_continues_when_it_is_sent_and_drops_pending_stops() {
        // SIGCONT は配られる前(送った時点)に続ける。保留中の止めるシグナルは捨てる。
        // 止めるシグナルを送ると、保留中の SIGCONT を捨てる
        let table = ProcessTable::new();
        let (child, _) = process();
        table.insert(9, child);
        table.send(9, crate::signal::SIGTSTP);
        table.send(9, crate::signal::SIGCONT);
        assert_eq!(table.pending(9), crate::signal::bit(crate::signal::SIGCONT));
        table.send(9, crate::signal::SIGTTIN);
        assert_eq!(table.pending(9), crate::signal::bit(crate::signal::SIGTTIN));
        assert!(table.stop_group(9, crate::signal::SIGTTIN));
        table.send(9, crate::signal::SIGCONT);
        assert!(!table.is_stopped(9));
        table.exit(9, ExitStatus::Code(0));
    }

    #[test]
    fn exit_turns_a_process_into_a_zombie_that_wait_collects_once() {
        let table = ProcessTable::new();
        let (p, _) = process();
        table.insert(5, p);
        assert_eq!(table.try_wait(5), None, "still running");
        table.exit(5, ExitStatus::Code(42));
        assert!(!table.contains(5), "memory is released at exit");
        assert_eq!(table.try_wait(5), Some(ExitStatus::Code(42)));
        assert_eq!(table.try_wait(5), None, "collected only once");
    }

    #[test]
    fn a_child_reaped_between_exit_group_and_exit_is_reported_once() {
        // _exit:exit_group で終わり方を残し、そのあとスレッドが exit する。その間に、親が
        // ほかのコアでゾンビを回収しても、exit がもう一度ゾンビを残してはいけない
        let table = ProcessTable::new();
        let (p, _) = process();
        table.insert(5, p);
        table.exit_group(5, 5, ExitStatus::Code(7));
        assert_eq!(table.try_wait(5), Some(ExitStatus::Code(7)));
        table.exit(5, ExitStatus::Code(7));
        assert_eq!(table.try_wait(5), None, "reported only once");
    }

    #[test]
    fn take_and_put_back_lets_a_syscall_run_without_holding_the_table() {
        let table = ProcessTable::new();
        let (p, _) = process();
        table.insert(1, p);
        let p = table.take(1).unwrap();
        assert!(!table.contains(1));
        p.set_cwd(alloc::string::String::from("/etc"));
        table.put_back(1, p);
        assert_eq!(table.with(1, |p| p.cwd()).unwrap(), "/etc");
    }

    #[test]
    fn a_child_in_the_middle_of_a_syscall_still_counts_as_a_child() {
        // 子が自分の子を待っている間(表から取り出されている間)も、親の wait4(-1) は
        // 「子がいない(ECHILD)」ではなく「まだ終わっていない」にならないといけない
        let table = ProcessTable::new();
        let (mut child, _) = process();
        child.ppid = 1;
        table.insert(2, child);
        let taken = table.take(2).unwrap();
        assert_eq!(table.wait_child(1, None, WaitFor::default()), Ok(None));
        // 取り出されたまま終わっても、親が分かる
        drop(taken);
        table.exit(2, ExitStatus::Code(3));
        assert_eq!(
            table.wait_child(1, None, WaitFor::default()),
            Ok(Some((2, ExitStatus::Code(3), (0, 0))))
        );
        assert_eq!(
            table.wait_child(1, None, WaitFor::default()),
            Err(crate::Errno::ECHILD)
        );
    }
}
