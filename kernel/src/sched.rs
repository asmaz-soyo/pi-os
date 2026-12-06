//! スケジューラ(タスクの切り替え)。
//!
//! タスクはそれぞれ自分のカーネルスタックと、保存した CPU の文脈(`SavedContext`)を持つ。
//! [`yield_now`] を呼ぶと、実行待ちの列(ラウンドロビン)から次のタスクを選び、文脈を切り替える。
//! 文脈の中身と切り替え方は CPU に依存するので、BSP が [`Platform`] として登録する。
//!
//! 実行待ちの列は全部のコアで 1 つ。どのコアも、自分のタスクが眠ったり譲ったりしたときに
//! 列から次を選ぶ。動けるタスクがなければ、そのコアのアイドルタスクに切り替えて眠る。
//!
//! 切り替えは、スケジューラのロックを持ったまま行い、切り替えた先のタスクが外す
//! (`finish_switch`)。外す前に、ほかのコアが「切り替えている途中のタスク」(文脈をまだ
//! 保存し終えていない)を選んで動かしてしまうのを防ぐため。

use crate::cputime::CpuClock;
use crate::percpu::{MAX_CPUS, cpu_id};
use crate::sync::SpinLock;
use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec::Vec;

pub type Tid = u32;

/// 実行待ちの列。
#[derive(Debug, Default)]
pub struct RunQueue {
    queue: VecDeque<Tid>,
}

impl RunQueue {
    pub const fn new() -> Self {
        Self {
            queue: VecDeque::new(),
        }
    }

    /// 合わせて `total` 個のタスクが並べるように、場所を取っておく
    pub fn reserve(&mut self, total: usize) {
        self.queue.reserve(total.saturating_sub(self.queue.len()));
    }

    pub fn push(&mut self, tid: Tid) {
        if !self.queue.contains(&tid) {
            self.queue.push_back(tid);
        }
    }

    pub fn pop(&mut self) -> Option<Tid> {
        self.queue.pop_front()
    }

    pub fn remove(&mut self, tid: Tid) {
        self.queue.retain(|&t| t != tid);
    }

    pub fn len(&self) -> usize {
        self.queue.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = Tid> + '_ {
        self.queue.iter().copied()
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// 優先度を考えて次に動かすタスクを選ぶ。`prio` はタスクの優先度(大きいほど先)。
    /// 一番高い優先度のうち、先に並んだものを選ぶ。今のタスクがまだ動けて、
    /// それより優先度が高ければ `None`(今のタスクが動き続ける)。
    pub fn next_by(
        &mut self,
        current: Tid,
        current_runnable: bool,
        prio: impl Fn(Tid) -> u8,
        allowed: impl Fn(Tid) -> bool,
    ) -> Option<Tid> {
        let best = self
            .queue
            .iter()
            .copied()
            .filter(|&t| allowed(t))
            .max_by(|a, b| {
                // max_by は同じなら後ろを選ぶので、比べ方を逆にして先頭を選ばせる
                prio(*a).cmp(&prio(*b)).then(core::cmp::Ordering::Greater)
            })?;
        if current_runnable && prio(current) > prio(best) {
            return None;
        }
        self.remove(best);
        if current_runnable {
            self.push(current);
        }
        Some(best)
    }

    /// 次に動かすタスクを選ぶ。今のタスク `current` がまだ動けるなら列の最後に回す。
    /// ほかに動けるタスクがなければ `None`(今のタスクが動き続ける、またはするべきことがない)。
    pub fn next(
        &mut self,
        current: Tid,
        current_runnable: bool,
        allowed: impl Fn(Tid) -> bool,
    ) -> Option<Tid> {
        // 先頭から見て、このコアで動いてよい最初のタスク(CPU の指定 = sched_setaffinity)
        let pos = self.queue.iter().position(|&t| allowed(t))?;
        let next = self.queue.remove(pos).expect("found above");
        if current_runnable {
            self.push(current);
        }
        Some(next)
    }
}

/// 保存した CPU の文脈。中身は CPU 依存で、カーネルは触らない。
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct SavedContext {
    pub regs: [u64; 24],
}

/// 新しいスレッドの文脈を作る関数:`(スタックの一番上, entry, arg, exit)`
pub type NewContext = fn(usize, fn(usize), usize, fn()) -> SavedContext;

/// CPU 依存の操作。BSP が [`init`] で登録する。
#[derive(Clone, Copy)]
pub struct Platform {
    /// 今の文脈を `from` に保存し、`to` の文脈に切り替える
    pub switch: unsafe fn(from: *mut SavedContext, to: *const SavedContext),
    /// `stack_top` のスタックで `entry(arg)` から始まる文脈を作る。`entry` が戻ったら `exit` を呼ぶ
    pub new_context: NewContext,
    /// カーネルスタックを確保する(戻り値は (一番下, 一番上))
    pub alloc_stack: fn() -> Option<(usize, usize)>,
    pub free_stack: fn(bottom: usize),
    /// タスクに切り替わった直後に、そのタスクの上で呼ばれる(ユーザー空間の切り替えなど)
    pub before_switch: fn(next: Tid),
    /// アイドルタスクが、割り込みが来るまで眠る(割り込みを止めたまま呼ぶ。来ていれば
    /// すぐ戻る。受け付けるのは、呼び出し元が割り込みを許したとき)
    pub idle_wait: fn(),
    /// コア `cpu` に「選び直して」と頼む(コア間割り込み)
    pub resched_cpu: fn(cpu: usize),
}

/// 列に入れたタスク(優先度 `prio`)のために、どのコアを割り込みで起こすか。`running` は
/// (コア, そこで動いているタスクの優先度。アイドルなら None)、`me` は呼んだコア。
/// - 呼んだコアがアイドルなら、自分で拾うので None
/// - アイドルのコアがあれば、そこ(wfi で眠っているので、割り込みで起こす)
/// - 呼んだコアのタスクより上なら、呼んだコアが切り替えるので None
/// - ほかに `prio` より低いコアがあれば、一番低いコア(普通のタスクはほかのコアを止めない)
pub fn cpu_to_wake(running: &[(usize, Option<u8>)], me: usize, prio: u8) -> Option<usize> {
    let mine = running.iter().find(|(cpu, _)| *cpu == me).map(|&(_, p)| p);
    if mine == Some(None) {
        return None;
    }
    if let Some(&(cpu, _)) = running.iter().find(|(cpu, p)| *cpu != me && p.is_none()) {
        return Some(cpu);
    }
    if matches!(mine, Some(Some(p)) if p < prio) {
        return None;
    }
    running
        .iter()
        .filter(|(cpu, _)| *cpu != me)
        .filter_map(|&(cpu, p)| p.map(|p| (cpu, p)))
        .filter(|&(_, p)| p < prio)
        .min_by_key(|&(cpu, p)| (p, cpu))
        .map(|(cpu, _)| cpu)
}

/// 優先度 `prio` のタスクを列に入れたときに起こすコア。スケジューラのロックの中で呼ぶ
fn wake_target(s: &Scheduler, prio: u8, affinity: u64) -> Option<usize> {
    let priority_on = |cpu: usize| {
        let cur = s.current[cpu];
        if Some(cur) == s.idle[cpu] {
            None
        } else {
            Some(s.tasks.get(&cur).map_or(0, |t| t.priority))
        }
    };
    // 割り込みのハンドラからも呼ばれるので、ヒープを使わない
    let mut running = [(0, None); MAX_CPUS];
    let mut n = 0;
    // 動いてよいコアの中から選ぶ
    for cpu in (0..MAX_CPUS)
        .filter(|&cpu| crate::percpu::ONLINE.is_online(cpu) && affinity & (1 << cpu) != 0)
    {
        running[n] = (cpu, priority_on(cpu));
        n += 1;
    }
    cpu_to_wake(&running[..n], cpu_id(), prio)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Ready,
    Running,
    Blocked,
    Dead,
}

struct Task {
    state: State,
    ctx: SavedContext,
    /// カーネルスタックの一番下(起動時のタスクは持たない)
    stack: Option<usize>,
    /// 優先度(0 = 通常、1〜99 = リアルタイム)
    priority: u8,
    /// 眠っているなら、起きる時刻(起動からのナノ秒)
    wake_at: Option<u64>,
    /// 待ちのループで譲った(次に動くまで、優先度を 0 として扱う)
    yielded: bool,
    /// 眠っていないときに `wake` された(次の眠りをすぐ終わらせる。起こしたことを失わない)
    woken: bool,
    /// CPU 時間(ユーザーとカーネル)
    cpu: CpuClock,
    /// まだ一度も動いていないタスクの入口と引数(`task_start` が呼ぶ)
    start: Option<(fn(usize), usize)>,
    /// 動いてよいコア(ビット。sched_setaffinity。作ったタスクの分を受け継ぐ)
    affinity: u64,
}

struct Scheduler {
    tasks: BTreeMap<Tid, Box<Task>>,
    rq: RunQueue,
    /// コアごとの、今動いているタスク
    current: [Tid; MAX_CPUS],
    /// コアごとのアイドルタスク(列には入れない。動けるタスクがないときだけ動く)
    idle: [Option<Tid>; MAX_CPUS],
    next_tid: Tid,
    /// 終わったが、まだスタックを返していないタスク
    dead: Vec<Tid>,
}

/// すべてのコア(sched_setaffinity をしていないタスク)
pub const ALL_CPUS: u64 = u64::MAX;

/// アイドルタスクの番号(プロセスの番号と重ならないよう、一番上の方を使う)
pub const fn idle_tid(cpu: usize) -> Tid {
    Tid::MAX - MAX_CPUS as Tid + cpu as Tid
}

/// アイドルタスクか
pub fn is_idle(tid: Tid) -> bool {
    tid >= idle_tid(0)
}

static PLATFORM: spin::Once<Platform> = spin::Once::new();
/// 割り込みの中(`wake`)からも取るので、割り込みを止めて取る(`lock_irqsave` か、`sync::irq_save` のあと)
static SCHED: SpinLock<Option<Scheduler>> = SpinLock::new(None);

fn platform() -> &'static Platform {
    PLATFORM.get().expect("scheduler is initialized")
}

/// スケジューラを始める。呼んだ文脈(起動処理)がタスク 0 になる。
pub fn init(p: Platform) {
    PLATFORM.call_once(|| p);
    let mut tasks = BTreeMap::new();
    tasks.insert(
        0,
        Box::new(Task {
            state: State::Running,
            ctx: SavedContext::default(),
            stack: None,
            priority: 0,
            wake_at: None,
            yielded: false,
            woken: false,
            cpu: CpuClock::new(crate::time::now_ns()),
            start: None,
            affinity: ALL_CPUS,
        }),
    );
    *SCHED.lock_irqsave() = Some(Scheduler {
        tasks,
        rq: RunQueue::new(),
        current: [0; MAX_CPUS],
        idle: [None; MAX_CPUS],
        next_tid: 1,
        dead: Vec::new(),
    });
    // コア 0 のアイドルタスク(ほかのコアは、起きたときの文脈がアイドルタスクになる)
    let idle = idle_tid(0);
    let task = new_task(idle_loop, 0, idle, false).expect("stack for the idle task");
    let mut guard = SCHED.lock_irqsave();
    let s = guard.as_mut().expect("just set");
    s.tasks.insert(idle, task);
    s.idle[0] = Some(idle);
}

/// このコアの、今の文脈をアイドルタスクにして、スケジューラに加わる(コア 1〜3 が起きたときに)
pub fn run_idle_on_this_cpu() -> ! {
    let cpu = cpu_id();
    let idle = idle_tid(cpu);
    {
        let mut guard = SCHED.lock_irqsave();
        let s = guard.as_mut().expect("scheduler is initialized");
        s.tasks.insert(
            idle,
            Box::new(Task {
                state: State::Running,
                ctx: SavedContext::default(),
                stack: None, // 起動のときにもらったスタック(返さない)
                priority: 0,
                wake_at: None,
                yielded: false,
                woken: false,
                cpu: CpuClock::new(crate::time::now_ns()),
                start: None,
                affinity: 1 << cpu,
            }),
        );
        s.current[cpu] = idle;
        s.idle[cpu] = Some(idle);
    }
    crate::sync::irq_restore(true);
    idle_loop(0);
    unreachable!("the idle loop does not return")
}

/// 実行待ちの列の長さの写し。アイドルタスクが、ロックを取らずに「拾うものがあるか」を見る
/// (列が空なのに 3 つのコアが代わる代わるロックを取りに来ると、仕事をしているコアが
/// ロックを取れなくなる)
static QUEUED: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// 列を変えたら、ロックを持ったまま呼ぶ
fn publish_queue_len(s: &Scheduler) {
    QUEUED.store(s.rq.len(), core::sync::atomic::Ordering::Release);
}

/// アイドルタスク:列に拾うものがあれば譲り、なければ起こされるまで眠る。
/// タイマの割り込み(眠っているタスクの起きる時刻)は、割り込みの戻り道で切り替えを試す
fn idle_loop(_: usize) {
    let p = platform();
    let queued = || QUEUED.load(core::sync::atomic::Ordering::Acquire) > 0;
    loop {
        if queued() {
            schedule(State::Running, None, Pick::ByPriority);
        }
        // 列を見てから眠るまでの間に起こされても取りこぼさないよう、割り込みを止めて見てから
        // 眠る(wfi は、止めてある割り込みが来ても目を覚ます)
        let flags = crate::sync::irq_save();
        if !queued() {
            (p.idle_wait)();
        }
        crate::sync::irq_restore(flags);
    }
}

/// 新しいタスクの最初の文脈:前のタスクが持ったままのスケジューラのロックを外し、
/// 割り込みを許してから入口を呼ぶ
fn task_start(tid: usize) {
    finish_switch();
    let start = SCHED
        .lock_irqsave()
        .as_mut()
        .and_then(|s| s.tasks.get_mut(&(tid as Tid)))
        .and_then(|t| t.start.take());
    crate::sync::irq_restore(true);
    if let Some((entry, arg)) = start {
        entry(arg);
    }
}

/// 切り替えた先のタスクの上で:前のタスクが持ったままのロックを外し、ユーザー空間を切り替える
fn finish_switch() {
    // SAFETY: schedule が、ロックの印を忘れて持ったまま切り替えてきた
    unsafe { SCHED.unlock_after_switch() };
    (platform().before_switch)(current());
}

/// タスクを 1 つ作る(表にはまだ入れない)
fn new_task(entry: fn(usize), arg: usize, tid: Tid, run: bool) -> Option<Box<Task>> {
    let p = platform();
    let (bottom, top) = (p.alloc_stack)()?;
    let ctx = (p.new_context)(top, task_start, tid as usize, thread_exit);
    Some(Box::new(Task {
        // 止めたままのタスクは、起きる時刻のない眠り(wake でだけ起きる)
        state: if run { State::Ready } else { State::Blocked },
        ctx,
        stack: Some(bottom),
        priority: 0,
        wake_at: None,
        yielded: false,
        woken: false,
        // 選ばれるまで CPU の上にいない
        cpu: CpuClock::stopped(),
        start: Some((entry, arg)),
        affinity: ALL_CPUS,
    }))
}

/// 今動いているタスクの番号。
pub fn current() -> Tid {
    // 割り込みを止めて読むので、読んでいる間にほかのコアへ移されることはない
    SCHED
        .lock_irqsave()
        .as_ref()
        .map_or(0, |s| s.current[cpu_id()])
}

fn thread_exit() {
    exit_current()
}

/// カーネルスレッドを作り、実行待ちの列に入れる。
pub fn spawn(entry: fn(usize), arg: usize) -> Option<Tid> {
    spawn_in(entry, arg, true)
}

/// 止めたままタスクを作る。`wake(tid)` で動き出す。
/// 作ってから表(プロセスの表など)に入れるまでのあいだに、割り込みで切り替わって
/// 先に動き出さないようにするため
pub fn spawn_paused(entry: fn(usize), arg: usize) -> Option<Tid> {
    spawn_in(entry, arg, false)
}

fn spawn_in(entry: fn(usize), arg: usize, run: bool) -> Option<Tid> {
    let tid = {
        let mut guard = SCHED.lock_irqsave();
        let s = guard.as_mut()?;
        let tid = s.next_tid;
        s.next_tid += 1;
        tid
    };
    let task = new_task(entry, arg, tid, run)?;
    let mut target = None;
    {
        let mut guard = SCHED.lock_irqsave();
        let s = guard.as_mut()?;
        let mut task = task;
        // 作ったタスクの、動いてよいコアを受け継ぐ(Linux の fork と同じ)
        task.affinity = s.tasks.get(&s.current[cpu_id()]).map_or(ALL_CPUS, |t| {
            if is_idle(s.current[cpu_id()]) {
                ALL_CPUS
            } else {
                t.affinity
            }
        });
        let affinity = task.affinity;
        s.tasks.insert(tid, task);
        // 割り込みの中の wake が列を伸ばす(ヒープから確保する)ことがないよう、
        // タスクを作るとき(割り込みの外)に、全部のタスクが並べるだけの場所を取っておく
        s.rq.reserve(s.tasks.len());
        if run {
            s.rq.push(tid);
            publish_queue_len(s);
            target = wake_target(s, 0, affinity);
        }
    }
    if let Some(cpu) = target {
        (platform().resched_cpu)(cpu);
    }
    Some(tid)
}

/// 起きる時刻を過ぎた眠りのタスクを、実行待ちの列に戻す。
/// まだ眠っているタスクのうち一番早い起床時刻に、タイマの割り込みを頼む
/// (ティックを待たずに起こせるので、遅れがティックの間隔に縛られない)。
fn wake_expired(s: &mut Scheduler) {
    let now = crate::time::now_ns();
    let mut earliest = None::<u64>;
    for (&tid, task) in s.tasks.iter_mut() {
        if task.state != State::Blocked {
            continue;
        }
        match task.wake_at {
            Some(w) if w <= now => {
                task.state = State::Ready;
                task.wake_at = None;
                s.rq.push(tid);
            }
            Some(w) => earliest = Some(earliest.map_or(w, |e| e.min(w))),
            None => {}
        }
    }
    if let Some(w) = earliest {
        crate::time::wake_at(w);
    }
    // 起こしたタスクは、このあと schedule が拾う。残りはほかのコアに(schedule の `more`)
}

/// 次のタスクの選び方
#[derive(Clone, Copy, PartialEq)]
enum Pick {
    /// 優先度の高いものから
    ByPriority,
    /// 優先度に関係なく、列の先頭(待ちの間に譲るとき。高い優先度のタスクが
    /// 待ちのループで CPU を独り占めすると、待っている相手が永遠に動けない)
    Anyone,
}

/// 次のタスクに切り替える。`new_state` が Running なら今のタスクはまだ動ける。
/// Blocked なら `wake_at` まで眠る。Dead なら終わる。
fn schedule(new_state: State, wake_at: Option<u64>, pick: Pick) {
    // ロックを持ったまま切り替えると、数(preempt_count)が次のタスクに持ち越され、
    // 同じロックを待つタスクが回り続ける
    debug_assert_eq!(
        crate::sync::preempt_count(),
        0,
        "switching tasks while holding a lock"
    );
    let p = platform();
    // 切り替えをまたいで割り込みを止めておく(戻ってきたタスクが元に戻す)。
    // 止めている間は、このコアから動かない
    let flags = crate::sync::irq_save();
    let cpu = cpu_id();
    let switch = loop {
        let mut guard = SCHED.lock();
        let s = guard.as_mut().expect("scheduler is initialized");
        // 前に終わったタスクのスタックを返す(どのコアでも動いていないものだけ。
        // 自分のスタックの上では返せないので、ほかのタスクが返す)
        for tid in core::mem::take(&mut s.dead) {
            if s.current.contains(&tid) {
                s.dead.push(tid);
            } else if let Some(task) = s.tasks.remove(&tid)
                && let Some(bottom) = task.stack
            {
                (p.free_stack)(bottom);
            }
        }
        let cur = s.current[cpu];
        let idle = s.idle[cpu];
        let cur_is_idle = Some(cur) == idle;
        let runnable = new_state == State::Running;
        let now = crate::time::now_ns();
        // 眠るなら、眠っている間(動けるタスクがなくて待つ間も)を CPU 時間に数えない
        if !runnable {
            s.tasks
                .get_mut(&cur)
                .expect("current task")
                .cpu
                .switch_out(now);
        }
        // 待ちのループにいる間は優先度を手放す。そうしないと、高い優先度のタスクが
        // 待つたびに選ばれ続け、待っている相手(低い優先度)がほとんど動けない
        s.tasks.get_mut(&cur).expect("current task").yielded = pick == Pick::Anyone;
        if !runnable {
            let cur_task = s.tasks.get_mut(&cur).expect("current task");
            if cur_task.state == State::Running {
                cur_task.state = new_state;
                cur_task.wake_at = wake_at;
                // 眠る前に起こされていたら、すぐ起きる(下の wake_expired が列に戻す)
                if new_state == State::Blocked && core::mem::take(&mut cur_task.woken) {
                    cur_task.wake_at = Some(0);
                }
                if new_state == State::Dead {
                    s.dead.push(cur);
                }
            }
        }
        wake_expired(s);
        let tasks = &s.tasks;
        let allowed = |t: Tid| tasks.get(&t).is_some_and(|t| t.affinity & (1 << cpu) != 0);
        // アイドルタスクは列に戻さない(動けるタスクがないときだけ動く)
        let requeue = runnable && !cur_is_idle;
        // 今のタスクがこのコアで動いてはいけなくなった(sched_setaffinity):列に戻してほかのコアに任せる
        let migrate = requeue && !allowed(cur);
        let picked = match pick {
            Pick::ByPriority => s.rq.next_by(
                cur,
                requeue && !migrate,
                |t| {
                    tasks
                        .get(&t)
                        .map_or(0, |t| if t.yielded { 0 } else { t.priority })
                },
                allowed,
            ),
            Pick::Anyone => s.rq.next(cur, requeue && !migrate, allowed),
        };
        if migrate {
            s.rq.push(cur);
        }
        // 動けるタスクがなく、今のタスクも眠る(か移る)なら、このコアのアイドルタスクへ
        let next = match picked {
            None if !runnable || migrate => idle,
            other => other,
        };
        publish_queue_len(s);
        match next {
            None if runnable => break None,
            // 眠っていた自分がもう起きる時刻になった
            Some(next) if next == cur => {
                let cur_task = s.tasks.get_mut(&cur).expect("current task");
                cur_task.state = State::Running;
                cur_task.cpu.switch_in(now);
                break None;
            }
            Some(next) => {
                let cur_task = s.tasks.get_mut(&cur).expect("current task");
                if runnable {
                    cur_task.state = State::Ready;
                }
                cur_task.cpu.switch_out(now);
                // スケジューラのロックの中なので、タスクの番号は自分で渡す
                crate::trace::record_as(cur, crate::trace::Kind::Switch, next as u64, 0, 0);
                let from: *mut SavedContext = &mut cur_task.ctx;
                let next_task = s.tasks.get_mut(&next).expect("queued task");
                next_task.state = State::Running;
                next_task.yielded = false;
                next_task.cpu.switch_in(now);
                let to: *const SavedContext = &next_task.ctx;
                s.current[cpu] = next;
                // 列にまだ残っていれば、眠っているほかのコアに拾ってもらう
                let more = if s.rq.is_empty() {
                    None
                } else {
                    let any =
                        s.rq.iter()
                            .filter_map(|t| s.tasks.get(&t))
                            .fold(0, |m, t| m | t.affinity);
                    wake_target(s, 0, any)
                };
                // ロックは持ったまま切り替える(切り替えた先が finish_switch で外す)
                core::mem::forget(guard);
                break Some((from, to, more));
            }
            None => {
                // アイドルタスクがまだない(起動の途中):眠っているタスクが起きるまで待つ
                assert!(
                    s.tasks.values().any(|t| t.wake_at.is_some()),
                    "no task to run"
                );
                drop(guard);
                core::hint::spin_loop();
            }
        }
    };
    if let Some((from, to, more)) = switch {
        if let Some(cpu) = more {
            (p.resched_cpu)(cpu);
        }
        // SAFETY: タスクは Box に入っているので、文脈の場所は動かない。ロックを持っている
        // 間は、ほかのコアはこの 2 つのタスクに触らない
        unsafe { (p.switch)(from, to) };
        // ここに戻るのは、ほかのタスクがこのタスクに切り替えてきたとき
        finish_switch();
    }
    crate::sync::irq_restore(flags);
}

/// 今のタスクが EL0 からカーネルに入った(例外の入口で呼ぶ)
pub fn account_enter_kernel() {
    with_current_cpu(CpuClock::enter_kernel);
}

/// 今のタスクが EL0 に戻る(戻る前の 1 か所で、最後に呼ぶ)
pub fn account_return_to_user() {
    with_current_cpu(CpuClock::return_to_user);
}

fn with_current_cpu(f: fn(&mut CpuClock, u64)) {
    let now = crate::time::now_ns();
    let mut guard = SCHED.lock_irqsave();
    if let Some(s) = guard.as_mut() {
        let cur = s.current[cpu_id()];
        if let Some(t) = s.tasks.get_mut(&cur) {
            f(&mut t.cpu, now);
        }
    }
}

/// タスク `tid` の (ユーザー, カーネル) の CPU 時間(ナノ秒)。いなければ 0
pub fn cpu_time(tid: Tid) -> (u64, u64) {
    let now = crate::time::now_ns();
    SCHED
        .lock_irqsave()
        .as_ref()
        .and_then(|s| s.tasks.get(&tid))
        .map_or((0, 0), |t| t.cpu.times(now))
}

/// 時刻 `deadline`(起動からのナノ秒)まで、今のタスクを眠らせる。
/// スケジューラが動いていなければ、その場で待つ。
pub fn sleep_until(deadline: u64) {
    if PLATFORM.get().is_none() || SCHED.lock_irqsave().is_none() {
        while crate::time::now_ns() < deadline {
            core::hint::spin_loop();
        }
        return;
    }
    if crate::time::now_ns() < deadline {
        schedule(State::Blocked, Some(deadline), Pick::ByPriority);
    }
}

/// `deadline` まで必ず眠る(起こされても、期限の前なら眠り直す。nanosleep 用)
pub fn sleep_through(deadline: u64) {
    while crate::time::now_ns() < deadline {
        sleep_until(deadline);
    }
}

/// 眠っているタスク `tid` を、起きる時刻の前に起こす(割り込みのハンドラから呼んでよい)。
/// まだ眠っていなければ、次の眠りをすぐ終わらせる。ないタスクなら何もしない
pub fn wake(tid: Tid) {
    if PLATFORM.get().is_none() {
        return;
    }
    let mut target = None;
    if let Some(s) = SCHED.lock_irqsave().as_mut() {
        let queued = match s.tasks.get_mut(&tid) {
            Some(task) if task.state == State::Blocked => {
                task.state = State::Ready;
                task.wake_at = None;
                Some((task.priority, task.affinity))
            }
            Some(task) if task.state != State::Dead => {
                task.woken = true;
                None
            }
            _ => None,
        };
        if let Some((prio, affinity)) = queued {
            s.rq.push(tid);
            publish_queue_len(s);
            target = wake_target(s, prio, affinity);
        }
    }
    if let Some(cpu) = target {
        (platform().resched_cpu)(cpu);
    }
    request_resched();
}

/// タスクが動いてよいコアを変える(ビット)。タスクがなければ false。
/// 今のコアが外れたタスクは、次に切り替えるときにほかのコアへ移る(自分なら `yield_now` で移る)
pub fn set_affinity(tid: Tid, mask: u64) -> bool {
    let (found, target) = match SCHED.lock_irqsave().as_mut() {
        Some(s) => match s.tasks.get_mut(&tid) {
            Some(t) => {
                t.affinity = mask;
                let queued = t.state == State::Ready;
                (
                    true,
                    if queued {
                        wake_target(s, 0, mask)
                    } else {
                        None
                    },
                )
            }
            None => (false, None),
        },
        None => (false, None),
    };
    if let Some(cpu) = target {
        (platform().resched_cpu)(cpu);
    }
    found
}

/// タスクの優先度を変える(0 = 通常、1〜99 = リアルタイム)。タスクがなければ false。
pub fn set_priority(tid: Tid, priority: u8) -> bool {
    SCHED
        .lock_irqsave()
        .as_mut()
        .and_then(|s| s.tasks.get_mut(&tid))
        .map(|t| t.priority = priority)
        .is_some()
}

pub fn priority(tid: Tid) -> u8 {
    SCHED
        .lock_irqsave()
        .as_ref()
        .and_then(|s| s.tasks.get(&tid))
        .map_or(0, |t| t.priority)
}

/// ほかに動けるタスクがあれば譲る。
pub fn yield_now() {
    schedule(State::Running, None, Pick::ByPriority);
}

/// スケジューラが動いているか(動いていなければ、待つときは回って待つ)
pub fn running() -> bool {
    PLATFORM.get().is_some() && SCHED.lock_irqsave().is_some()
}

/// タスクが眠っている(Blocked)か。/proc/<pid>/status の State に使う
pub fn is_sleeping(tid: Tid) -> bool {
    SCHED
        .lock_irqsave()
        .as_ref()
        .and_then(|s| s.tasks.get(&tid))
        .is_some_and(|t| t.state == State::Blocked)
}

/// 何かを待っている間に呼ぶ:スケジューラが動いていれば譲り、なければその場で少し待つ。
pub fn relax() {
    if running() {
        schedule(State::Running, None, Pick::Anyone);
    } else {
        core::hint::spin_loop();
    }
}

/// 今のタスクを終える。
pub fn exit_current() -> ! {
    schedule(State::Dead, None, Pick::ByPriority);
    unreachable!("a dead task was scheduled again");
}

/// 切り替えが必要という印(コアごと)
static RESCHED: crate::percpu::PerCpu<core::sync::atomic::AtomicBool> = crate::percpu::PerCpu::new(
    [const { core::sync::atomic::AtomicBool::new(false) }; crate::percpu::MAX_CPUS],
);

/// 今のコアに、切り替えが必要という印を付ける(タイマ割り込みから)。
pub fn request_resched() {
    RESCHED
        .get()
        .store(true, core::sync::atomic::Ordering::Relaxed);
}

/// 今のコアの印を見て消す。
pub fn take_resched() -> bool {
    RESCHED
        .get()
        .swap(false, core::sync::atomic::Ordering::Relaxed)
}

/// タスクが生きているか(終わっていないか)。
pub fn is_alive(tid: Tid) -> bool {
    SCHED
        .lock_irqsave()
        .as_ref()
        .is_some_and(|s| s.tasks.get(&tid).is_some_and(|t| t.state != State::Dead))
}

/// 動いているタスクの数(テストとデバッグ用)。
pub fn task_count() -> usize {
    SCHED.lock_irqsave().as_ref().map_or(0, |s| {
        s.tasks.values().filter(|t| t.state != State::Dead).count()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_woken_task_asks_the_core_running_the_lowest_priority_below_it() {
        // (コア, そのコアで動いているタスクの優先度。None はアイドル)。呼ぶのはコア 0
        let busy = [(0, Some(50)), (1, Some(0)), (2, Some(5)), (3, Some(0))];
        // 優先度 10 のタスク:コア 1 と 3(優先度 0)のどちらか。番号の小さい方
        assert_eq!(cpu_to_wake(&busy, 0, 10), Some(1));
        // 優先度 3:0 のコアだけが下
        assert_eq!(cpu_to_wake(&busy, 0, 3), Some(1));
        // 普通のタスク(0)は、ほかのコアを止めない(ティックで順番が来る)
        assert_eq!(cpu_to_wake(&busy, 0, 0), None);
        // どのコアも上なら頼まない
        assert_eq!(cpu_to_wake(&[(0, Some(50)), (1, Some(60))], 0, 10), None);
    }

    #[test]
    fn an_idle_core_is_woken_first_even_for_a_normal_task() {
        // アイドルのコアは wfi で眠っているので、割り込みで起こす。優先度に関係なく、まずそこへ
        let some_idle = [(0, Some(50)), (1, Some(0)), (2, None), (3, None)];
        assert_eq!(cpu_to_wake(&some_idle, 0, 0), Some(2));
        assert_eq!(cpu_to_wake(&some_idle, 0, 10), Some(2));
        // 自分(呼んだコア)がアイドルなら、自分で拾うので、ほかのアイドルのコアを起こさない
        assert_eq!(cpu_to_wake(&[(0, None), (1, None)], 0, 0), None);
    }

    #[test]
    fn a_reserved_run_queue_does_not_grow_while_tasks_are_queued() {
        // 割り込みの中の wake は push するので、そこで確保しないよう先に場所を取る
        let mut rq = RunQueue::new();
        rq.reserve(8);
        let cap = rq.queue.capacity();
        assert!(cap >= 8);
        for tid in 0..8 {
            rq.push(tid);
        }
        assert_eq!(rq.queue.capacity(), cap);
    }

    #[test]
    fn run_queue_skips_tasks_not_allowed_on_this_cpu() {
        let mut rq = RunQueue::new();
        rq.push(1);
        rq.push(2);
        rq.push(3);
        // 1 はほかのコアに決められている:2 を選び、1 は列の先頭に残る
        assert_eq!(rq.next(9, false, |t| t != 1), Some(2));
        assert_eq!(rq.next_by(9, false, |t| t as u8, |t| t != 3), Some(1));
        assert_eq!(rq.next(9, false, |t| t != 3), None);
        assert_eq!(rq.pop(), Some(3));
    }

    #[test]
    fn run_queue_is_round_robin() {
        let mut rq = RunQueue::new();
        rq.push(1);
        rq.push(2);
        rq.push(3);
        assert_eq!(rq.pop(), Some(1));
        rq.push(1);
        assert_eq!(rq.pop(), Some(2));
        assert_eq!(rq.pop(), Some(3));
        assert_eq!(rq.pop(), Some(1));
        assert_eq!(rq.pop(), None);
    }

    #[test]
    fn a_task_is_queued_only_once() {
        let mut rq = RunQueue::new();
        rq.push(7);
        rq.push(7);
        assert_eq!(rq.len(), 1);
    }

    #[test]
    fn removed_tasks_are_not_picked() {
        let mut rq = RunQueue::new();
        rq.push(1);
        rq.push(2);
        rq.remove(1);
        assert_eq!(rq.pop(), Some(2));
        assert_eq!(rq.pop(), None);
    }

    #[test]
    fn next_skips_the_current_task_when_others_are_ready() {
        let mut rq = RunQueue::new();
        rq.push(2);
        // 今のタスク(1)がまだ動けるなら、列の最後に回して次を選ぶ
        assert_eq!(rq.next(1, true, |_| true), Some(2));
        assert_eq!(rq.pop(), Some(1));
    }

    #[test]
    fn next_keeps_the_current_task_when_nothing_else_is_ready() {
        let mut rq = RunQueue::new();
        assert_eq!(rq.next(1, true, |_| true), None, "keep running");
        assert_eq!(rq.next(1, false, |_| true), None, "nothing to run");
    }

    fn prio(p: &[(Tid, u8)]) -> impl Fn(Tid) -> u8 + '_ {
        move |t| p.iter().find(|(x, _)| *x == t).map_or(0, |(_, pr)| *pr)
    }

    #[test]
    fn the_highest_priority_ready_task_runs_first() {
        let mut rq = RunQueue::new();
        rq.push(2);
        rq.push(3);
        rq.push(4);
        let p = [(3, 50)];
        assert_eq!(rq.next_by(1, true, prio(&p), |_| true), Some(3));
        // 同じ優先度どうしは並んだ順(1 は列の最後に回った)
        assert_eq!(rq.next_by(3, false, prio(&p), |_| true), Some(2));
    }

    #[test]
    fn a_higher_priority_current_task_keeps_running() {
        let mut rq = RunQueue::new();
        rq.push(2);
        let p = [(1, 10)];
        assert_eq!(
            rq.next_by(1, true, prio(&p), |_| true),
            None,
            "1 outranks 2"
        );
        assert_eq!(rq.len(), 1);
        // 動けなくなったら、低くても次を選ぶ
        assert_eq!(rq.next_by(1, false, prio(&p), |_| true), Some(2));
    }
}
