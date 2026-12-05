//! 電源投入(または QEMU の `-kernel`)後に最初に実行されるコード。
//!
//! 1. コア 0 以外を眠らせ(あとでコア 0 が `_secondary_start` から起こす)、EL1 まで降りる
//! 2. `.bss` を 0 にし、FP/SIMD を使えるようにする
//! 3. 起動用のページテーブルを作って MMU を有効にし、上位アドレス(higher half)へ飛ぶ
//! 4. スタックを用意して BSP の `kernel_main` を呼ぶ
//!
//! MMU を有効にするまでは物理アドレスで動いているのに、リンクされているのは上位の仮想アドレス。
//! そのため 3 までは、番地を必ず PC 相対(`adr` / `adrp`)で求める(`ldr x, =シンボル` は上位の
//! アドレスになってしまうので使えない)。
//!
//! 起動用のページテーブルは、カーネルのある 1GiB を 2MiB ブロックで覆うだけの大まかなもの。
//! 同じ表を TTBR0(恒等マップ:仮想 = 物理)と TTBR1(上位:仮想 = KERNEL_VBASE + 物理)の
//! 両方に入れる。L0 と L1 の添字は、上位アドレスでも物理アドレスと同じになるため。
//! Rust に入ったら、きちんとしたテーブルを作り直す(`boot` クレートの `init_memory`)。

core::arch::global_asm!(
    r#"
    .section .bss.boot_tables, "aw", %nobits
    .balign 4096
boot_l0: .space 4096
boot_l1: .space 4096
boot_l2: .space 4096

    .macro DROP_TO_EL1
    // EL3 や EL2 で始まったら EL1 まで降りる。
    // QEMU -M raspi3b に ELF を渡すと EL3、実機のファームウェアは EL2、QEMU -M virt は EL1 で始まる。
    mrs     x1, CurrentEL
    lsr     x1, x1, #2
    cmp     x1, #3
    b.ne    .Lnot_el3_\@
    msr     cptr_el3, xzr           // FP/SIMD を EL3 でトラップしない
    mov     x1, #0x5b1              // SCR_EL3: NS | RES1(4,5) | SMD | HCE | RW(下位は AArch64)
    msr     scr_el3, x1
    mov     x1, #0x3c9              // SPSR: 戻り先は EL2h、割り込みはすべてマスク
    msr     spsr_el3, x1
    adr     x1, .Lnot_el3_\@
    msr     elr_el3, x1
    eret
.Lnot_el3_\@:
    mrs     x1, CurrentEL
    lsr     x1, x1, #2
    cmp     x1, #2
    b.ne    .Lin_el1_\@
    mov     x1, #(1 << 31)          // HCR_EL2.RW: EL1 は AArch64
    msr     hcr_el2, x1
    mov     x1, #0x33ff             // CPTR_EL2: RES1 ビットのみ(FP/SIMD をトラップしない)
    msr     cptr_el2, x1
    mov     x1, #3                  // CNTHCTL_EL2: EL1 から物理タイマとカウンタを使える
    msr     cnthctl_el2, x1
    msr     cntvoff_el2, xzr        // 仮想カウンタ = 物理カウンタ
    ldr     x1, =0x30d00800         // SCTLR_EL1: RES1 ビットのみ(MMU とキャッシュはオフ)
    msr     sctlr_el1, x1
    mov     x1, #0x3c5              // SPSR: 戻り先は EL1h、割り込みはすべてマスク
    msr     spsr_el2, x1
    adr     x1, .Lin_el1_\@
    msr     elr_el2, x1
    eret
.Lin_el1_\@:
    .endm

    // 起動用のページテーブル(\table)で MMU を有効にする。x5, x6 を壊す
    .macro ENABLE_MMU table
    // ---- MMU の設定と有効化 ----
    ldr     x5, =0xff04             // MAIR: Attr0 = Device-nGnRE、Attr1 = Normal Write-Back
    msr     mair_el1, x5
    // TCR: T0SZ=T1SZ=16(48 ビット)、4KiB グラニュール、Write-Back キャッシュ、内部共有
    ldr     x5, =0xB5103510
    mrs     x6, id_aa64mmfr0_el1    // 物理アドレスの幅(PARange)を IPS にコピーする
    and     x6, x6, #7
    bfi     x5, x6, #32, #3
    msr     tcr_el1, x5
    msr     ttbr0_el1, \table
    msr     ttbr1_el1, \table
    isb
    tlbi    vmalle1
    dsb     ish
    isb
    mrs     x5, sctlr_el1
    orr     x5, x5, #(1 << 0)       // M: MMU
    orr     x5, x5, #(1 << 2)       // C: データキャッシュ
    orr     x5, x5, #(1 << 12)      // I: 命令キャッシュ
    // EL0 に許すこと(Linux と同じ):JIT(V8)が作った機械語を動かす前に、キャッシュを掃除できるように
    orr     x5, x5, #(1 << 14)      // DZE: DC ZVA(0 で埋める)
    orr     x5, x5, #(1 << 15)      // UCT: CTR_EL0(キャッシュの行の大きさ)を読む
    orr     x5, x5, #(1 << 26)      // UCI: DC CVAU、DC CIVAC、IC IVAU(キャッシュの掃除)
    msr     sctlr_el1, x5
    isb
    .endm

    .section .text.boot, "ax"
    .global _start
_start:
    // x0 にはブートローダが渡した DTB のアドレスが入っている。最後まで触らない

    // コア 0 以外は、コア 0 が起こすまで眠らせる(.Lpark)
    mrs     x1, mpidr_el1
    and     x1, x1, #0xff
    cbnz    x1, .Lpark

    // EL3 や EL2 で始まったら EL1 まで降りる
    DROP_TO_EL1
    mov     x1, #2                  // CNTKCTL_EL1.EL0VCTEN:EL0 から仮想カウンタ(CNTVCT_EL0)と
    msr     cntkctl_el1, x1         // CNTFRQ_EL0 を読める(Linux と同じ。物理カウンタとタイマは触れない)

    // .bss を 0 で埋める(初期値なしの static 変数が 0 であることを保証する)
    adrp    x1, __bss_start
    add     x1, x1, :lo12:__bss_start
    adrp    x2, __bss_end
    add     x2, x2, :lo12:__bss_end
.Lzero_bss:
    cmp     x1, x2
    b.hs    .Lbss_done
    str     xzr, [x1], #8
    b       .Lzero_bss
.Lbss_done:

    // FP/SIMD 命令をトラップしないようにする(CPACR_EL1.FPEN = 0b11)。
    // aarch64-unknown-none は SIMD レジスタを使うコードを生成することがある。
    mov     x1, #(3 << 20)
    msr     cpacr_el1, x1
    isb

    // ---- 起動用ページテーブル ----
    adrp    x2, boot_l0
    adrp    x3, boot_l1
    adrp    x4, boot_l2
    orr     x5, x3, #3              // テーブル記述子
    str     x5, [x2]                // L0[0] → L1
    adrp    x6, _start              // カーネルの物理アドレス
    lsr     x7, x6, #30             // それを含む 1GiB の番号
    orr     x5, x4, #3
    str     x5, [x3, x7, lsl #3]    // L1[番号] → L2
    lsl     x8, x7, #30             // その 1GiB の先頭の物理アドレス
    ldr     x9, =BOOT_DEVICE_START
    mov     x10, #0
.Lfill_l2:
    lsl     x11, x10, #21
    add     x11, x11, x8            // この 2MiB ブロックの物理アドレス
    cmp     x11, x9
    b.hs    .Ldevice_block
    ldr     x12, =0x705             // 通常メモリ:ブロック | Attr1 | 内部共有 | AF
    b       .Lstore_block
.Ldevice_block:
    ldr     x12, =0x0060000000000401 // デバイス:ブロック | Attr0 | AF | PXN | UXN
.Lstore_block:
    orr     x12, x12, x11
    str     x12, [x4, x10, lsl #3]
    add     x10, x10, #1
    cmp     x10, #512
    b.lo    .Lfill_l2

    ENABLE_MMU x2

    // 上位アドレスへ飛ぶ(ここからはリンクされた仮想アドレスで動く)
    ldr     x5, =.Lhigh
    br      x5
.Lhigh:
    ldr     x1, =__stack_top
    mov     sp, x1
    bl      kernel_main

.Lpark:
    // コア 0 が secondary_release[自分の番号] に入口(物理アドレス)を書いて sev するまで眠る
    // (QEMU の raspi3b に ELF を渡すと、4 つのコアがみな _start から始まる)。
    // MMU もキャッシュもまだ使っていないので、コア 0 は書いたあとキャッシュを掃除してくれる
    adrp    x2, secondary_release
    add     x2, x2, :lo12:secondary_release
.Lpark_wait:
    wfe
    ldr     x3, [x2, x1, lsl #3]
    cbz     x3, .Lpark_wait
    br      x3

    // ---- コア 0 以外の入口 ----
    // PSCI の CPU_ON(virt)、スピンテーブル(実機と QEMU の raspi3b の kernel8.img)、
    // 上の .Lpark のどれかから、物理アドレスで来る。.bss はもうコア 0 が 0 にした
    .global _secondary_start
_secondary_start:
    DROP_TO_EL1
    mov     x1, #2                  // CNTKCTL_EL1.EL0VCTEN(コア 0 と同じ)
    msr     cntkctl_el1, x1
    mov     x1, #(3 << 20)          // FP/SIMD をトラップしない
    msr     cpacr_el1, x1
    isb
    adrp    x2, boot_l0             // コア 0 が作った起動用のページテーブル
    ENABLE_MMU x2
    ldr     x5, =.Lsecondary_high
    br      x5
.Lsecondary_high:
    mrs     x0, mpidr_el1
    and     x0, x0, #0xff           // コアの番号
    ldr     x1, =SECONDARY_STACKS   // コア 0 が用意したスタックの上端
    ldr     x1, [x1, x0, lsl #3]
    mov     sp, x1
    bl      secondary_main
    b       .

    // コア 0 が書く入口(.Lpark で待つコア用)。.bss より前に読まれうるので .data に置く
    .section .data.secondary_release, "aw"
    .balign 64
    .global secondary_release
secondary_release:
    .quad   0, 0, 0, 0
"#
);

unsafe extern "C" {
    static __stack_bottom: u8;
    static __stack_top: u8;
    static __kernel_start: u8;
    static __kernel_end: u8;
}

/// ブート用スタックのアドレス範囲(リンカスクリプトで確保した 64KiB)。
pub fn stack_range() -> core::ops::Range<usize> {
    // アドレスを取るだけなので unsafe は要らない(中身は読まない)
    (&raw const __stack_bottom) as usize..(&raw const __stack_top) as usize
}

/// カーネルのイメージ(コード、データ、`.bss`、起動用スタック)が置かれている物理アドレスの範囲。
pub fn kernel_image_phys() -> core::ops::Range<hal::addr::PhysAddr> {
    use crate::mmu::virt_to_phys;
    use hal::addr::VirtAddr;
    let start = VirtAddr((&raw const __kernel_start) as u64);
    let end = VirtAddr((&raw const __kernel_end) as u64);
    virt_to_phys(start)..virt_to_phys(end)
}

/// コア 0 以外の入口の物理アドレス(PSCI の CPU_ON やスピンテーブルに渡す)
pub fn secondary_entry_phys() -> hal::addr::PhysAddr {
    unsafe extern "C" {
        fn _secondary_start();
    }
    crate::mmu::virt_to_phys(hal::addr::VirtAddr(_secondary_start as *const () as u64))
}

/// コアごとのスタックの上端(`_secondary_start` が読む)。起こす前にコア 0 が書く
#[unsafe(no_mangle)]
pub static SECONDARY_STACKS: [core::sync::atomic::AtomicUsize; 4] =
    [const { core::sync::atomic::AtomicUsize::new(0) }; 4];

/// `.Lpark` で待っているコア `cpu` を、`entry`(物理アドレス)から始めさせる。
/// 待っているコアは MMU もキャッシュも使っていないので、書いたあと掃除してメモリまで届ける
pub fn release_parked(cpu: usize, entry: hal::addr::PhysAddr) {
    unsafe extern "C" {
        static secondary_release: [u64; 4];
    }
    // SAFETY: secondary_release は .data の 4 つの u64。待っているコアは読むだけ
    unsafe {
        let slot = (&raw const secondary_release)
            .cast::<u64>()
            .add(cpu)
            .cast_mut();
        write_and_clean(slot, entry.0);
    }
}

/// 物理アドレス `pa`(線形マップで見える)の u64 に書いて、キャッシュから掃き出す
/// (スピンテーブル:実機のファームウェアと QEMU の kernel8.img で、コアが待つ場所)
///
/// # Safety
/// `slot` は書いてよい u64 を指すこと
pub unsafe fn write_and_clean(slot: *mut u64, value: u64) {
    // SAFETY: 呼び出し元が保証する
    unsafe {
        core::ptr::write_volatile(slot, value);
        core::arch::asm!("dc civac, {}", "dsb sy", "sev", in(reg) slot, options(nostack));
    }
}
