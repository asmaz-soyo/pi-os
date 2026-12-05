//! AArch64 ボード共通の起動処理(初期化の順番)と、BSP が埋める `Board` トレイト。
//!
//! BSP は「どのドライバをどのアドレスで使うか」だけを [`Board`] として書き、
//! 初期化の順番やパニックの処理はここで共通にする。
#![no_std]

extern crate alloc;

mod user;

pub use user::{STATUS_SEGV, kill, run_program, run_user, spawn_program, spawn_user, wait};
pub use userland;

use arch_aarch64::exception::{self, Handler};
use arch_aarch64::mmu::{LinearTableMemory, PageTable, phys_to_virt};
use arch_aarch64::timer::GenericTimer;
use arch_aarch64::trap::TrapFrame;
use core::marker::PhantomData;
use core::ops::Range;
use hal::addr::{PAGE_SIZE, PhysAddr};
use hal::console::Console;
use hal::irq::IrqController;
use hal::timer::Timer;
use kernel::mm::frame::FrameAllocator;
use kernel::sync::SpinLock;

/// ボードごとの定数とデバイス。BSP が実装する。
pub trait Board: 'static {
    /// ボードの名前(起動メッセージに出る)
    const NAME: &'static str;
    /// カーネルが使ってよい RAM(物理アドレス)。デバイスツリーがないときに使う
    const RAM: Range<u64>;
    /// ブートローダが x0 で DTB を渡さないとき、DTB を置く場所(物理アドレス)。ないボードは None
    const DTB_AT: Option<usize> = None;
    /// デバイスのレジスタがある範囲(物理アドレス)
    const DEVICES: &'static [Range<u64>];
    /// ARM Generic Timer の割り込み番号(割り込みコントローラでの番号)
    const TIMER_IRQ: u32;
    /// タイマ割り込みの頻度
    const TIMER_HZ: u64 = 100;
    /// デバイスツリーの `interrupts` を、割り込みコントローラの番号にする(読めなければ None)
    fn irq_from_devicetree(_cells: &[u32]) -> Option<u32> {
        None
    }
    /// GPIO コントローラの割り込み番号(ないボードは None)
    const GPIO_IRQ: Option<u32> = None;
    /// UART の受信割り込みの番号(なければ、端末の入力は 10ms ごとに確かめる)
    const UART_IRQ: Option<u32> = None;
    /// UART の受信割り込みを入れる・止める(割り込みのハンドラから呼ぶので、コンソールのロックを取らない)
    fn uart_rx_irq(_on: bool) {}
    /// GPIO の割り込みの要因(線のビット)を読んで消す
    fn gpio_take_pending() -> u32 {
        0
    }

    type Console: Console + Send;
    type Intc: IrqController + Send;

    fn console() -> &'static SpinLock<Self::Console>;
    fn intc() -> &'static SpinLock<Self::Intc>;
    /// UART と割り込みコントローラの初期化。MMU を有効にしたあとに呼ばれる。
    fn init_devices();
    /// コア `cpu` を、物理アドレス `entry` から動かし始める。できなければ false
    fn start_cpu(_cpu: usize, _entry: PhysAddr) -> bool {
        false
    }
    /// コア間割り込みの番号(ないボードは None)
    const IPI_IRQ: Option<u32> = None;
    /// コア `cpu` にコア間割り込みを送る。割り込みのハンドラからも呼ぶので、
    /// 割り込みコントローラのロック(`intc`)を取らない
    fn send_ipi(_cpu: usize) {}
}

/// デバイスの物理アドレスを、カーネルから見える仮想アドレスにする(BSP の static の初期化用)。
pub const fn device_va(pa: usize) -> usize {
    phys_to_virt(PhysAddr(pa as u64)).0 as usize
}

pub use devicetree;

/// 起動時に受け取ったデバイスツリー
static DEVICE_TREE: spin::Once<devicetree::Fdt<'static>> = spin::Once::new();
/// カーネルが使う RAM の範囲(デバイスツリーから。なければ `Board::RAM`)
static RAM: spin::Once<Range<u64>> = spin::Once::new();

/// 起動時に受け取ったデバイスツリー(なければ None)
pub fn device_tree() -> Option<&'static devicetree::Fdt<'static>> {
    DEVICE_TREE.get()
}

/// カーネルが使う RAM の範囲
pub fn ram() -> Range<u64> {
    RAM.get().cloned().unwrap_or(0..0)
}

/// 起動用のページテーブルで、通常のメモリとして読める範囲:カーネルのある 1GiB のうち、
/// デバイスより下
fn boot_visible<B: Board>() -> Range<u64> {
    const GIB: u64 = 1 << 30;
    let image = arch_aarch64::boot::kernel_image_phys();
    let start = image.start.0 & !(GIB - 1);
    let end = B::DEVICES
        .iter()
        .map(|d| d.start)
        .filter(|&d| d > image.start.0)
        .fold(start + GIB, u64::min);
    start..end
}

/// デバイスツリーを探す:x0 で渡されたもの(実機の Pi のファームウェア)、なければボードが知って
/// いる場所(QEMU の virt は RAM の先頭に置き、x0 には入れない)。起動用のマップで見える範囲に
/// あるものだけ読む
fn find_device_tree<B: Board>(x0: usize) {
    let visible = boot_visible::<B>();
    for pa in [Some(x0), B::DTB_AT].into_iter().flatten() {
        let pa = pa as u64;
        if pa == 0 || pa < visible.start || pa + 40 > visible.end {
            continue;
        }
        // SAFETY: pa は起動用のマップで読める RAM。マップの外まで続くものは下で捨てる
        let Ok(fdt) =
            (unsafe { devicetree::Fdt::from_ptr(phys_to_virt(PhysAddr(pa)).0 as *const u8) })
        else {
            continue;
        };
        if pa + fdt.size() as u64 <= visible.end {
            DEVICE_TREE.call_once(|| fdt);
            return;
        }
    }
}

/// 起動処理。`kernel_main` の最初に呼ぶ。`dtb` はブートローダが x0 で渡した値。順番に意味がある。
pub fn init<B: Board>(dtb: usize) {
    // 1. 例外ベクタ(以降の不具合を例外として捕まえられるように)
    exception::init();
    // コアの番号の知り方(ここまでの起動はコア 0 が 1 つで行う)
    kernel::percpu::set_cpu_id(arch_aarch64::cpu::id);
    kernel::percpu::ONLINE.mark(0);
    // CPU の機能(ID レジスタから)。プログラムに AT_HWCAP で渡す
    kernel::exec::set_hwcaps(arch_aarch64::hwcap::current());
    // 2. デバイスツリー(RAM の大きさと、あとで探すデバイスが分かる)
    find_device_tree::<B>(dtb);
    // 3. 物理メモリとページテーブル(デバイスのアドレスが見えるようになる)
    init_memory::<B>();
    // 3. カーネルヒープ(ここから Box や Vec が使える)
    init_heap();
    // 4. UART と割り込みコントローラ。ここから println! が使える
    B::init_devices();
    kernel::console::set_console(B::console());
    if let Some(fdt) = device_tree() {
        let ram = ram();
        kernel::println!(
            "devicetree: {} nodes, RAM {:#x}..{:#x} ({} MiB)",
            fdt.nodes().count(),
            ram.start,
            ram.end,
            (ram.end - ram.start) >> 20
        );
    }
    probe_virtio::<B>();
    // 5. スケジューラ(ここまでの起動処理がタスク 0 になる)
    init_scheduler();
    // 6. タイマ割り込み
    start_timer::<B>();
    // ほかのコアを起こす(今は起きたことを知らせて眠るだけ)
    start_secondaries::<B>();
    // 区間タイマ(setitimer、alarm)の期限を見て、SIGALRM を送るスレッド
    kernel::sched::spawn(kernel::itimer::run, 0).expect("start the itimer thread");
    // 7. キャッシュに残った書き込みを、後ろで少しずつディスクへ書くスレッド(ディスクがあるときだけ)
    if kernel::block::find("vda").is_some() {
        kernel::sched::spawn(flusher, 0).expect("start the flusher thread");
    }
    // 8. ネットワーク:見つけたカードをスタックにつなぎ、後ろで poll するスレッドを動かす
    if bring_up_network() {
        let tid = kernel::sched::spawn(net_poller, 0).expect("start the network poller");
        NET_POLLER.store(tid, core::sync::atomic::Ordering::Relaxed);
    }
    if cfg!(feature = "trace-syscalls") {
        kernel::syscall::TRACE.store(true, core::sync::atomic::Ordering::Relaxed);
    }
}

/// カーネルのイメージより後ろの RAM をフレーム割り当て器に渡し、
/// カーネルのページテーブルを作り直して切り替える。
fn init_memory<B: Board>() {
    let image = arch_aarch64::boot::kernel_image_phys();
    let image_range = image.start.0..image.end.0;
    // RAM の範囲:デバイスツリーにあればそこから(QEMU の -m や、実機の GPU との分け方で変わる)
    let ram = device_tree()
        .and_then(|f| kernel::mm::layout::usable_ram(f.memory(), &image_range, boot_visible::<B>()))
        .unwrap_or(B::RAM);
    RAM.call_once(|| ram.clone());
    let start = image.end.align_up();
    let end = PhysAddr(ram.end);
    let frames = ((end - start) / PAGE_SIZE) as usize;
    // 参照カウントの表は、管理する領域の先頭に置く
    // SAFETY: start 以降はカーネルのイメージの外の RAM で、起動用のマップで見えている
    let refs =
        unsafe { core::slice::from_raw_parts_mut(phys_to_virt(start).0 as *mut u16, frames) };
    refs.fill(0);
    let mut allocator = FrameAllocator::new(start, refs);
    allocator
        .reserve(start, (frames * 2) as u64)
        .expect("reference count table fits in RAM");
    // デバイスツリーがカーネルより後ろの RAM にあれば(実機の Pi)、上書きされないよう取っておく
    if let Some(fdt) = device_tree() {
        let va = fdt.as_bytes().as_ptr() as u64;
        let pa = PhysAddr(va - phys_to_virt(PhysAddr(0)).0).align_down();
        if pa >= start && pa < end {
            let _ = allocator.reserve(pa, fdt.size() as u64 + (va & (PAGE_SIZE - 1)));
        }
    }
    kernel::mm::init_frames(allocator);

    // SAFETY: フレームは RAM から取るので、線形マップで見える
    let mut mem = unsafe { LinearTableMemory::new(|| kernel::mm::alloc_frame().ok()) };
    let kernel_table = PageTable::new(&mut mem).expect("frame for kernel table");
    for m in kernel::mm::layout::kernel_mappings(ram, image_range, B::DEVICES) {
        kernel_table
            .map_range(&mut mem, phys_to_virt(m.pa), m.pa, m.len, m.flags)
            .expect("kernel mapping");
    }
    let user_table = PageTable::new(&mut mem).expect("frame for user table");
    *user::EMPTY_USER_TABLE.lock() = Some(user_table.root());
    KERNEL_TABLE.store(kernel_table.root().0, core::sync::atomic::Ordering::SeqCst);
    // SAFETY: 新しいテーブルはカーネルのイメージとスタックを同じ仮想アドレスでマップしている。
    // 下位アドレス(恒等マップ)はもう使っていない
    unsafe {
        arch_aarch64::cpu::set_kernel_table(kernel_table.root());
        arch_aarch64::cpu::set_user_table(user_table.root());
    }
}

/// カーネルヒープの大きさ
const HEAP_SIZE: usize = 4 * 1024 * 1024;

/// 連続したフレームを取ってヒープにする。
fn init_heap() {
    let frames = HEAP_SIZE / PAGE_SIZE as usize;
    let start = kernel::mm::alloc_frames(frames).expect("contiguous frames for the heap");
    // SAFETY: 割り当てたばかりのフレームで、線形マップで見えている
    unsafe { kernel::mm::HEAP.init(phys_to_virt(start).0 as usize, HEAP_SIZE) };
}

/// カーネルスタックの大きさ(64KiB。デバッグビルドでも余裕を持たせる)
const KERNEL_STACK_PAGES: usize = 16;

fn alloc_kernel_stack() -> Option<(usize, usize)> {
    let pa = kernel::mm::alloc_frames(KERNEL_STACK_PAGES).ok()?;
    let bottom = phys_to_virt(pa).0 as usize;
    Some((bottom, bottom + KERNEL_STACK_PAGES * PAGE_SIZE as usize))
}

fn free_kernel_stack(bottom: usize) {
    let pa = arch_aarch64::mmu::virt_to_phys(hal::addr::VirtAddr(bottom as u64));
    for i in 0..KERNEL_STACK_PAGES {
        let _ = kernel::mm::release_frame(pa + (i as u64) * PAGE_SIZE);
    }
}

unsafe fn switch_context(
    from: *mut kernel::sched::SavedContext,
    to: *const kernel::sched::SavedContext,
) {
    // SAFETY: SavedContext は repr(C) の [u64; 16]。スケジューラが正しい文脈を渡す
    unsafe { arch_aarch64::context::switch(from.cast(), to.cast()) }
}

fn new_context(
    stack_top: usize,
    entry: fn(usize),
    arg: usize,
    exit: fn(),
) -> kernel::sched::SavedContext {
    kernel::sched::SavedContext {
        regs: arch_aarch64::context::new_thread_context(stack_top, entry, arg, exit),
    }
}

/// 汚れてから 5 秒たったセクタを、1 秒ごとにディスクへ書く(Linux の dirty_expire と同じ考え)。
/// 書き込みをしばらくまとめつつ、急に電源が切れても失うのは最後の数秒分だけにする
fn flusher(_: usize) {
    const SEC: u64 = 1_000_000_000;
    let mut tick = 0u64;
    loop {
        kernel::sched::sleep_until(kernel::time::now_ns() + SEC);
        tick += 1;
        // 毎秒、まとめていた変更をジャーナルにコミットする(group commit。電源が切れて失うのは
        // 最後の 1 秒ほど)。5 秒ごとに、コミットしただけのものを本来の場所に書く(チェックポイント)
        let checkpoint = if tick % 5 == 0 {
            user::sync_filesystems()
        } else {
            user::commit_filesystems()
        };
        if let Err(e) = checkpoint.and_then(|_| kernel::block::flush_older_all(5 * SEC)) {
            kernel::println!("flusher: {e:?}");
        }
    }
}

/// eth0 をネットワークスタックにつなぐ。つないだら true。
/// アドレス、ゲートウェイ、DNS は DHCP でもらう(後ろの poll のスレッドが進める)
fn bring_up_network() -> bool {
    let Some(dev) = kernel::net::dev::take("eth0") else {
        return false;
    };
    kernel::net::inet::attach("eth0", dev, None, None);
    true
}

/// だれもシステムコールで待っていないときに届いたパケットや、再送のタイマーのために、
/// ネットワークを poll する。smoltcp が「次はいつ poll が要るか」を教えてくれるので、それまで眠る
/// (急ぎがなければ 50ms。フレームが届けば、受信の割り込みが起こす)。
/// NET のロックを持っているあいだは切り替わらないので、1 回起きたら 1 巡だけ poll する。まだやることが
/// あれば 1ms 後に起き直す(その間にリアルタイムのタスクなどが動ける)
fn net_poller(_: usize) {
    const MIN: u64 = 1_000_000;
    const MAX: u64 = 50_000_000;
    let mut delay = MAX;
    loop {
        kernel::sched::sleep_until(kernel::time::now_ns() + delay.max(MIN));
        delay = kernel::net::inet::poll_all(MAX);
    }
}

fn init_scheduler() {
    kernel::sync::set_irq_ops(kernel::sync::IrqOps {
        save: arch_aarch64::cpu::irq_save,
        restore: arch_aarch64::cpu::irq_restore,
        enabled: arch_aarch64::cpu::irqs_enabled,
    });
    kernel::sched::init(kernel::sched::Platform {
        switch: switch_context,
        new_context,
        alloc_stack: alloc_kernel_stack,
        free_stack: free_kernel_stack,
        before_switch: user::switch_address_space,
        idle_wait,
        resched_cpu,
    });
}

/// virtio-mmio の枠を調べ、デバイスの種類ごとにドライバを付ける。
/// - virtio-blk(2):`vda`、`vdb`、… としてブロック層に登録する
/// - virtio-net(1):`eth0`、`eth1`、… としてネットワークデバイスに登録する
fn probe_virtio<B: Board>() {
    use hal::mmio::Mmio;
    // virtio-mmio の枠は、デバイスツリーの `compatible = "virtio,mmio"` のノード。アドレスの順に
    // 見る(ディスクの名前 vda、vdb… が、枠の順番で決まるように)。マップした範囲の外は使わない
    let mapped = |pa: u64| B::DEVICES.iter().any(|d| d.contains(&pa));
    let mut slots: alloc::vec::Vec<(usize, Option<u32>)> = device_tree()
        .into_iter()
        .flat_map(|f| f.compatible("virtio,mmio"))
        .filter_map(|n| {
            let (pa, _) = n.reg().next()?;
            let cells: alloc::vec::Vec<u32> = n.cells("interrupts")?.collect();
            mapped(pa).then_some((pa as usize, B::irq_from_devicetree(&cells)))
        })
        .collect();
    slots.sort_by_key(|&(pa, _)| pa);
    let mut next_disk = b'a';
    for (pa, irq) in slots {
        // SAFETY: pa は virtio-mmio の枠で、デバイスの範囲としてマップ済み
        let mut regs = unsafe { hal::mmio::MmioRegion::new(device_va(pa)) };
        if regs.read(virtio_blk::MAGIC) != 0x7472_6976 {
            continue;
        }
        match regs.read(virtio_blk::DEVICE_ID) {
            2 => {
                if probe_blk(pa, next_disk) {
                    next_disk += 1;
                }
            }
            1 => probe_net::<B>(pa, irq),
            _ => {} // 空の枠(0)やまだ知らないデバイス
        }
    }
}

fn probe_blk(pa: usize, letter: u8) -> bool {
    // キューのページと、データ(最大 64KiB)の、物理的に続いたフレーム
    let frames = virtio_blk::DMA_SIZE.div_ceil(PAGE_SIZE as usize);
    let Ok(dma) = kernel::mm::alloc_frames(frames) else {
        return false;
    };
    // SAFETY: pa は virtio-mmio の枠で、デバイスの範囲としてマップ済み
    let regs = unsafe { hal::mmio::MmioRegion::new(device_va(pa)) };
    let dma_va = phys_to_virt(dma).0 as *mut u8;
    // SAFETY: dma は割り当てたばかりのフレームで、このドライバだけが使う
    let Some(dev) = (unsafe { virtio_blk::VirtioBlk::new(regs, dma_va, dma.0) }) else {
        for i in 0..frames {
            let _ = kernel::mm::release_frame(PhysAddr(dma.0 + (i as u64) * PAGE_SIZE));
        }
        return false;
    };
    let name = alloc::format!("vd{}", letter as char);
    kernel::println!("virtio-blk: /dev/{name}, {} sectors", dev.capacity());
    // 最近使った 256 セクタ(128KB)をメモリに残す。書き込みは sync するときと、
    // そのセクタを捨てるときにディスクへ(write-back)
    // キャッシュの下で、本当のデバイスの読み書きを数える(/proc/pios/counters)
    let dev = kernel::block::CountingDevice::new(
        alloc::boxed::Box::new(dev),
        &kernel::counters::COUNTERS,
    );
    let cached = kernel::block::cache::CachedDevice::write_back(alloc::boxed::Box::new(dev), 256);
    kernel::block::register(&name, kernel::block::shared(alloc::boxed::Box::new(cached)));
    true
}

/// カーネルのページテーブルの物理アドレス(ほかのコアも同じものを使う)
static KERNEL_TABLE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// コア 1〜3 を起こす。コアごとにスタックを用意してから BSP に頼み、起きたと知らせるのを待つ
fn start_secondaries<B: Board>() {
    use core::sync::atomic::Ordering;
    use kernel::percpu::{MAX_CPUS, ONLINE};
    SECONDARY_SETUP.call_once(|| secondary_setup::<B>);
    let entry = arch_aarch64::boot::secondary_entry_phys();
    for cpu in 1..MAX_CPUS {
        let Some((bottom, top)) = alloc_kernel_stack() else {
            break;
        };
        arch_aarch64::boot::SECONDARY_STACKS[cpu].store(top, Ordering::SeqCst);
        if !B::start_cpu(cpu, entry) {
            free_kernel_stack(bottom);
            continue;
        }
        // 起きるのを 100ms まで待つ(来なければ、そのコアはないものとする)
        let deadline = kernel::time::now_ns() + 100_000_000;
        while !ONLINE.is_online(cpu) && kernel::time::now_ns() < deadline {
            core::hint::spin_loop();
        }
    }
    kernel::println!("smp: {} cpus online", ONLINE.count());
}

/// コア 1〜3 の Rust の入口(`_secondary_start` から、起動用のページテーブルとスタックで来る)
#[unsafe(no_mangle)]
extern "C" fn secondary_main(cpu: usize) -> ! {
    use core::sync::atomic::Ordering;
    exception::init();
    let user_table = user::EMPTY_USER_TABLE.lock().expect("user table is made");
    // SAFETY: コア 0 が作ったカーネルのテーブルは、カーネルのイメージとこのスタックを
    // 同じ仮想アドレスでマップしている。下位アドレス(恒等マップ)はもう使わない
    unsafe {
        arch_aarch64::cpu::set_kernel_table(PhysAddr(KERNEL_TABLE.load(Ordering::SeqCst)));
        arch_aarch64::cpu::set_user_table(user_table);
    }
    kernel::percpu::ONLINE.mark(cpu);
    (SECONDARY_SETUP.get().expect("set before waking cores"))(cpu);
    // この文脈がこのコアのアイドルタスクになり、実行待ちの列からタスクを拾い始める
    kernel::sched::run_idle_on_this_cpu()
}

/// アイドルタスクが眠る:割り込み(タイマか、ほかのコアからのコア間割り込み)が来るまで。
/// 割り込みを止めたまま呼ばれる。wfi は止めてある割り込みでも目を覚ますので、列を見てから
/// 眠るまでの間に来た割り込みを取りこぼさない(wfe は QEMU では眠らず、回り続ける)
fn idle_wait() {
    // SAFETY: 眠るだけ
    unsafe { core::arch::asm!("wfi") };
}

/// 起きたコアでの、ボードに合わせた準備(`start_secondaries` が `B` に合わせて入れる)
static SECONDARY_SETUP: spin::Once<fn(usize)> = spin::Once::new();

/// コア間割り込みの送り方(`start_timer` が `B` に合わせて入れる)
static SEND_IPI: spin::Once<fn(usize)> = spin::Once::new();

/// スケジューラから:コア `cpu` に選び直してもらう
fn resched_cpu(cpu: usize) {
    if let Some(send) = SEND_IPI.get() {
        send(cpu);
    }
}

/// コア間割り込み:このコアで選び直す(割り込みの戻り道で切り替わる)
fn ipi_irq() {
    kernel::sched::request_resched();
}

/// このコアの割り込みの口を開き、このコアのタイマを始める
fn secondary_setup<B: Board>(cpu: usize) {
    {
        let mut intc = B::intc().lock_irqsave();
        intc.init_cpu(cpu);
        intc.enable_for_cpu(B::TIMER_IRQ, cpu);
        if let Some(ipi) = B::IPI_IRQ {
            intc.enable_for_cpu(ipi, cpu);
        }
    }
    kernel::time::CLOCK.start_this_cpu(&mut GenericTimer);
}

/// eth0(virtio-net)の割り込みで起こす、poll のスレッド(0 = まだいない)
static NET_POLLER: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// eth0 のレジスタ(割り込みに応えるため。仮想アドレス、0 = なし)
static NET_IRQ_REGS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// virtio-net の割り込み:フレームが届いた(か送り終わった)。応えて、poll のスレッドを起こす。
/// 処理そのもの(smoltcp の poll)は重いので、割り込みの中ではしない
fn net_irq() {
    use core::sync::atomic::Ordering;
    let va = NET_IRQ_REGS.load(Ordering::Relaxed);
    if va != 0 {
        // SAFETY: va は virtio-net の枠で、デバイスの範囲としてマップ済み
        let mut regs = unsafe { hal::mmio::MmioRegion::new(va) };
        virtio_net::ack_interrupt(&mut regs);
    }
    let tid = NET_POLLER.load(Ordering::Relaxed);
    if tid != 0 {
        kernel::sched::wake(tid);
    }
}

fn probe_net<B: Board>(pa: usize, irq: Option<u32>) {
    // リングに 1 ページ、送り受けのバッファに QUEUE_SIZE ページ
    let mut frames = alloc::vec::Vec::new();
    for _ in 0..=virtio_net::QUEUE_SIZE {
        match kernel::mm::alloc_frame() {
            Ok(f) => frames.push(f),
            Err(_) => {
                for f in frames {
                    let _ = kernel::mm::release_frame(f);
                }
                return;
            }
        }
    }
    let page = |f: hal::addr::PhysAddr| virtio_net::Page {
        va: phys_to_virt(f).0 as *mut u8,
        pa: f.0,
    };
    let ring = page(frames[0]);
    let bufs: [virtio_net::Page; virtio_net::QUEUE_SIZE] =
        core::array::from_fn(|i| page(frames[i + 1]));
    // SAFETY: pa は virtio-mmio の枠。ページは割り当てたばかりで、このドライバだけが使う
    let regs = unsafe { hal::mmio::MmioRegion::new(device_va(pa)) };
    match unsafe { virtio_net::VirtioNet::new(regs, ring, bufs) } {
        Some(dev) => {
            let m = hal::net::NetDev::mac(&dev);
            let name = kernel::net::dev::register(alloc::boxed::Box::new(dev));
            // 割り込みは最初のカード(eth0)だけ使う。ほかは poll のスレッドが定期的に見る
            if let Some(irq) = irq
                && name == "eth0"
                && kernel::irq::IRQS
                    .register(irq, "virtio-net", net_irq)
                    .is_ok()
            {
                NET_IRQ_REGS.store(device_va(pa), core::sync::atomic::Ordering::Relaxed);
                B::intc().lock().enable(irq);
            }
            kernel::println!(
                "virtio-net: {name}, MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                m[0],
                m[1],
                m[2],
                m[3],
                m[4],
                m[5]
            );
        }
        None => {
            for f in frames {
                let _ = kernel::mm::release_frame(f);
            }
        }
    }
}

/// 例外の受け口。IRQ は割り込みコントローラから番号を読み、カーネルの表で振り分ける。
struct Exceptions<B>(PhantomData<fn() -> B>);

impl<B: Board> Handler for Exceptions<B> {
    fn synchronous(&self, frame: &mut TrapFrame) {
        if exception::from_user(frame) {
            kernel::sched::account_enter_kernel();
            user::user_synchronous(frame)
        } else {
            exception::unhandled(exception::KIND_SYNC_CURRENT_EL, frame)
        }
    }

    fn before_return_to_user(&self, frame: &mut TrapFrame) {
        user::before_return_to_user(frame);
        kernel::process::before_return_to_user();
        // CPU 時間:ここから先はユーザー空間の時間(最後に数える)
        kernel::sched::account_return_to_user();
    }

    fn irq(&self, frame: &mut TrapFrame) {
        if exception::from_user(frame) {
            kernel::sched::account_enter_kernel();
        }
        kernel::irq::IRQS.dispatch(&mut *B::intc().lock());
    }

    /// カーネルのプリエンプション:カーネルのスレッドを実行中に割り込みが来て、切り替えが
    /// 要る(タイマのティック、起きる時刻になったタスクがある)なら、ここで切り替える。
    /// ロックを持っているあいだは切り替えない(`preempt_count`)。割り込みの終わり(EOI)は
    /// dispatch で済ませてあるので、切り替えた先でも次の割り込みが来る
    fn before_return_to_kernel(&self, _frame: &mut TrapFrame) {
        if kernel::sync::preempt_count() == 0 && kernel::sched::take_resched() {
            kernel::sched::yield_now();
        }
    }
}

/// UART の受信割り込み:受信割り込みを止めて(データが残っているあいだ立ち続けるので)、
/// 端末の入力を待っているタスクを起こす。UART を読むのは、起こされたタスク
fn uart_irq<B: Board>() {
    B::uart_rx_irq(false);
    kernel::fs::devfs::input_arrived();
}

/// 止めておいた受信割り込みを戻す(読む側が UART を空にしたあと)。割り込みのハンドラも同じ
/// レジスタを触るので、そのあいだは割り込みを止める
fn uart_rearm<B: Board>() {
    let flags = arch_aarch64::cpu::irq_save();
    B::uart_rx_irq(true);
    arch_aarch64::cpu::irq_restore(flags);
}

fn gpio_irq<B: Board>() {
    kernel::gpio::GPIO.record(B::gpio_take_pending());
}

fn timer_tick() {
    // ティックでも目覚ましでも、ユーザーに戻るときに選び直す
    // (ほかに動けるタスク・起きる時刻になったタスクがあれば切り替わる。プリエンプション)
    kernel::time::CLOCK.tick(&mut GenericTimer);
    kernel::sched::request_resched();
}

fn start_timer<B: Board>() {
    let handler: &'static Exceptions<B> = &Exceptions(PhantomData);
    exception::set_handler(Some(handler));
    kernel::irq::IRQS
        .register(B::TIMER_IRQ, "timer", timer_tick)
        .expect("timer irq number is valid");
    B::intc().lock().enable(B::TIMER_IRQ);
    if let Some(ipi) = B::IPI_IRQ {
        kernel::irq::IRQS
            .register(ipi, "resched", ipi_irq)
            .expect("ipi number is valid");
        B::intc().lock().enable_for_cpu(ipi, 0);
        SEND_IPI.call_once(|| B::send_ipi);
    }
    if let Some(irq) = B::UART_IRQ {
        kernel::irq::IRQS
            .register(irq, "uart", uart_irq::<B>)
            .expect("uart irq number is valid");
        B::intc().lock().enable(irq);
        kernel::fs::devfs::use_input_irq(uart_rearm::<B>);
    }
    if let Some(irq) = B::GPIO_IRQ {
        kernel::irq::IRQS
            .register(irq, "gpio", gpio_irq::<B>)
            .expect("gpio irq number is valid");
        B::intc().lock().enable(irq);
    }
    kernel::time::CLOCK.start(&mut GenericTimer, B::TIMER_HZ);
    kernel::time::set_alarm(|ns| kernel::time::CLOCK.request_wake_ns(&mut GenericTimer, ns));
    kernel::time::set_counter(arch_aarch64::cpu::counter, GenericTimer.frequency());
    arch_aarch64::cpu::enable_irq();
}

/// パニックの処理。BSP の `#[panic_handler]` から呼ぶ。
pub fn panic(info: &core::panic::PanicInfo) -> ! {
    let r = arch_aarch64::cpu::snapshot();
    let regs = kernel::panic::Registers {
        current_el: r.current_el,
        sp: r.sp,
        fp: r.fp,
        lr: r.lr,
    };
    kernel::panic::report(info, &regs, arch_aarch64::boot::stack_range());
    // QEMU なら終了コード 1 で終わる。実機ではここで止まる
    exit(1)
}

/// 終了する。
///
/// QEMU 用のビルド(`semihosting` feature)ならセミホスティングで終了コードを返す。
/// 実機にはその仕組みがないので、メッセージを出して止まる。
/// ディスクに書いていないものを書いてから、終了する(パニックではない、ふつうの終わり方)。
pub fn shutdown(code: u32) -> ! {
    if let Err(e) = user::sync_filesystems().and_then(|_| kernel::block::sync_all()) {
        kernel::println!("sync failed: {e:?}");
    }
    exit(code)
}

pub fn exit(code: u32) -> ! {
    if cfg!(feature = "semihosting") {
        arch_aarch64::semihosting::exit(code)
    }
    kernel::println!("system halted (status {code})");
    arch_aarch64::cpu::halt()
}

/// `<名前>-demo` feature 用:わざと異常を起こす。
pub fn run_demos(panic_demo: bool, fault_demo: bool) {
    if panic_demo {
        panic!("panic demo");
    }
    if fault_demo {
        // SAFETY: 未定義命令で例外を起こすだけ(未処理なのでパニックになる)
        unsafe { core::arch::asm!("udf #0") };
    }
}

/// `/etc/init.rc` に書かれたコマンドを順に実行する(フェーズ1の init)。
pub fn run_init() {
    let script = match user::read_file("/etc/init.rc") {
        Ok(bytes) => bytes,
        Err(e) => {
            kernel::println!("init: cannot read /etc/init.rc: {e:?}");
            return;
        }
    };
    let script = core::str::from_utf8(&script).unwrap_or("");
    for args in kernel::init::parse(script) {
        let argv: alloc::vec::Vec<&[u8]> = args.iter().map(|a| a.as_bytes()).collect();
        match run_program(args[0], &argv) {
            Ok(status) => kernel::println!("init: {} exited with status {status}", args[0]),
            Err(e) => kernel::println!("init: {} failed to start: {e:?}", args[0]),
        }
    }
}
