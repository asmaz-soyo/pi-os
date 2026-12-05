//! ネットワーク(`net` feature のときだけ):virtio-net のカードを見つけて登録し、eth0 を
//! ネットワークスタックにつなぎ、後ろで poll するスレッドを動かす。

use crate::{Board, device_va};
use arch_aarch64::mmu::phys_to_virt;
use hal::irq::IrqController;

/// 見つけたカードをスタックにつなぎ、poll のスレッドを動かす(カードがなければ何もしない)
pub(crate) fn start() {
    if bring_up() {
        let tid = kernel::sched::spawn(net_poller, 0).expect("start the network poller");
        NET_POLLER.store(tid, core::sync::atomic::Ordering::Relaxed);
    }
}

/// eth0 をネットワークスタックにつなぐ。つないだら true。
/// アドレス、ゲートウェイ、DNS は DHCP でもらう(後ろの poll のスレッドが進める)
fn bring_up() -> bool {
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

pub(crate) fn probe<B: Board>(pa: usize, irq: Option<u32>) {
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
