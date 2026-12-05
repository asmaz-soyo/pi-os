//! CPU の状態を読むための小さな関数。

use core::arch::asm;

/// 現在の例外レベル(0〜3)。カーネルは 1 で動く。
pub fn current_el() -> u8 {
    let el: u64;
    // SAFETY: CurrentEL の読み出しには副作用がない
    unsafe { asm!("mrs {}, CurrentEL", out(reg) el, options(nomem, nostack)) };
    ((el >> 2) & 0b11) as u8
}

/// ある時点のレジスタ(パニックの報告用)。
#[derive(Debug, Clone, Copy)]
pub struct Snapshot {
    pub current_el: u8,
    pub sp: u64,
    pub fp: u64,
    pub lr: u64,
}

/// 呼び出した関数の中での SP・FP・LR を読む。呼び出し元に埋め込まれるよう `inline(always)`。
#[inline(always)]
pub fn snapshot() -> Snapshot {
    let (sp, fp, lr): (u64, u64, u64);
    // SAFETY: レジスタを読むだけ
    unsafe {
        asm!("mov {}, sp", "mov {}, x29", "mov {}, x30",
             out(reg) sp, out(reg) fp, out(reg) lr, options(nomem, nostack));
    }
    Snapshot {
        current_el: current_el(),
        sp,
        fp,
        lr,
    }
}

/// 何もせずに止まる(割り込みなどのイベントを待ち続ける)。
pub fn halt() -> ! {
    loop {
        // SAFETY: wfe はイベントを待つだけの命令
        unsafe { asm!("wfe", options(nomem, nostack)) };
    }
}

/// IRQ を受け付ける(PSTATE.I を 0 にする)。
pub fn enable_irq() {
    // SAFETY: 割り込みマスクの変更。ベクタとハンドラは登録済みであること
    unsafe { asm!("msr daifclr, #2", options(nomem, nostack)) };
}

/// IRQ を禁止する(PSTATE.I を 1 にする)。
pub fn disable_irq() {
    // SAFETY: 割り込みマスクの変更
    unsafe { asm!("msr daifset, #2", options(nomem, nostack)) };
}

/// MMU が有効か(SCTLR_EL1.M)。
pub fn mmu_enabled() -> bool {
    let sctlr: u64;
    // SAFETY: 読み出しだけ
    unsafe { asm!("mrs {}, sctlr_el1", out(reg) sctlr, options(nomem, nostack)) };
    sctlr & 1 != 0
}

/// 今のページテーブルで `va` を変換する(CPU の `at s1e1r` 命令を使う)。マップされていなければ `None`。
pub fn translate(va: hal::addr::VirtAddr) -> Option<hal::addr::PhysAddr> {
    let par: u64;
    // SAFETY: アドレス変換の問い合わせだけで、メモリには触らない
    unsafe {
        asm!("at s1e1r, {}", "isb", "mrs {}, par_el1",
             in(reg) va.0, out(reg) par, options(nostack));
    }
    if par & 1 != 0 {
        None
    } else {
        Some(hal::addr::PhysAddr(
            (par & 0x0000_ffff_ffff_f000) | (va.0 & 0xfff),
        ))
    }
}

/// カーネル(上位アドレス)のページテーブルを切り替える。
///
/// # Safety
/// `root` は今実行中のコードとスタックを同じ仮想アドレスでマップしていること。
pub unsafe fn set_kernel_table(root: hal::addr::PhysAddr) {
    // SAFETY: 呼び出し元が保証する
    unsafe {
        asm!("dsb ishst", "msr ttbr1_el1, {}", "isb", "tlbi vmalle1", "dsb ish", "isb",
             in(reg) root.0, options(nostack));
    }
}

/// ユーザー(下位アドレス)のページテーブルを切り替える。
///
/// # Safety
/// 下位アドレスを使っているコードやデータがないこと。
pub unsafe fn set_user_table(root: hal::addr::PhysAddr) {
    // SAFETY: 呼び出し元が保証する
    unsafe {
        asm!("dsb ishst", "msr ttbr0_el1, {}", "isb", "tlbi vmalle1", "dsb ish", "isb",
             in(reg) root.0, options(nostack));
    }
}

/// `va` を含むページの TLB を、このコアだけで無効にする(ほかのコアがこの表を使っていないとき)。
pub fn flush_tlb_page_local(va: hal::addr::VirtAddr) {
    // SAFETY: TLB の無効化は副作用としてメモリを壊さない
    unsafe {
        asm!("dsb ishst", "tlbi vaae1, {}", "dsb nsh", "isb",
             in(reg) va.0 >> 12, options(nostack));
    }
}

/// `va` を含むページの TLB を(全コアで)無効にする。
pub fn flush_tlb_page(va: hal::addr::VirtAddr) {
    // SAFETY: TLB の無効化は副作用としてメモリを壊さない
    unsafe {
        asm!("dsb ishst", "tlbi vaae1is, {}", "dsb ish", "isb",
             in(reg) va.0 >> 12, options(nostack));
    }
}

/// カウンタの値(乱数の種などに使う)。
pub fn counter() -> u64 {
    let t: u64;
    // SAFETY: 読み出しだけ
    unsafe { asm!("isb", "mrs {}, cntpct_el0", out(reg) t, options(nomem, nostack)) };
    t
}

/// IRQ を禁止し、禁止する前に許可されていたかを返す。
pub fn irq_save() -> bool {
    let daif: u64;
    // SAFETY: DAIF を読んで、IRQ を禁止するだけ
    unsafe { asm!("mrs {}, daif", "msr daifset, #2", out(reg) daif, options(nomem, nostack)) };
    daif & (1 << 7) == 0
}

/// 今、IRQ が許可されているか(PSTATE.I が 0 か)。
pub fn irqs_enabled() -> bool {
    let daif: u64;
    // SAFETY: DAIF を読むだけ
    unsafe { asm!("mrs {}, daif", out(reg) daif, options(nomem, nostack)) };
    daif & (1 << 7) == 0
}

/// `irq_save` の前の状態に戻す。
pub fn irq_restore(enabled: bool) {
    if enabled {
        enable_irq();
    }
}

/// 今のコアの番号(MPIDR_EL1 の Aff0。Cortex-A53 の 4 コアなら 0〜3)
pub fn id() -> usize {
    let mpidr: u64;
    // SAFETY: MPIDR_EL1 を読むだけ
    unsafe { asm!("mrs {}, mpidr_el1", out(reg) mpidr, options(nomem, nostack, preserves_flags)) };
    (mpidr & 0xff) as usize
}

/// PSCI の SYSTEM_RESET:機械全体を再起動する(QEMU の virt は、カーネルを読み直して起動し直す)。
/// 戻らない(呼び出しが失敗したら止まる)
pub fn psci_system_reset() -> ! {
    const SYSTEM_RESET: u64 = 0x8400_0009;
    // SAFETY: SMCCC の呼び出し。成功すれば戻ってこない
    unsafe {
        asm!("hvc #0",
            inout("x0") SYSTEM_RESET => _,
            out("x1") _, out("x2") _, out("x3") _,
            options(nostack));
    }
    halt()
}

/// PSCI の CPU_ON:コア `target`(MPIDR の値)を、物理アドレス `entry` から始めさせる。
/// QEMU の virt は EL1 で始まり、PSCI をハイパーバイザ呼び出し(hvc)で受ける。0 なら成功
pub fn psci_cpu_on(target: u64, entry: u64, context: u64) -> i64 {
    const CPU_ON_64: u64 = 0xC400_0003;
    let ret: i64;
    // SAFETY: SMCCC の呼び出し。x0〜x17 は壊れうる
    unsafe {
        asm!("hvc #0",
            inout("x0") CPU_ON_64 => ret,
            inout("x1") target => _, inout("x2") entry => _, inout("x3") context => _,
            out("x4") _, out("x5") _, out("x6") _, out("x7") _, out("x8") _, out("x9") _,
            out("x10") _, out("x11") _, out("x12") _, out("x13") _, out("x14") _, out("x15") _,
            out("x16") _, out("x17") _,
            options(nostack));
    }
    ret
}
