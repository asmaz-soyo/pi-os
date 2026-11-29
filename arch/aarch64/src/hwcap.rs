//! CPU の機能を、Linux の arm64 と同じ HWCAP のビットにする(補助ベクタの AT_HWCAP / AT_HWCAP2)。
//!
//! プログラム(OpenSSL など)は、これを見て、使える命令(AES、SHA、LSE のアトミック命令など)を知る。
//! 中身は ID レジスタ(`ID_AA64ISAR0_EL1`、`ID_AA64PFR0_EL1`)の欄から決める(Linux の
//! arch/arm64/kernel/cpufeature.c と同じ規則)。ビットの位置は uapi の asm/hwcap.h と同じ。

pub const HWCAP_FP: u64 = 1 << 0;
pub const HWCAP_ASIMD: u64 = 1 << 1;
pub const HWCAP_AES: u64 = 1 << 3;
pub const HWCAP_PMULL: u64 = 1 << 4;
pub const HWCAP_SHA1: u64 = 1 << 5;
pub const HWCAP_SHA2: u64 = 1 << 6;
pub const HWCAP_CRC32: u64 = 1 << 7;
pub const HWCAP_ATOMICS: u64 = 1 << 8;
pub const HWCAP_FPHP: u64 = 1 << 9;
pub const HWCAP_ASIMDHP: u64 = 1 << 10;
pub const HWCAP_ASIMDRDM: u64 = 1 << 12;
pub const HWCAP_SHA3: u64 = 1 << 17;
pub const HWCAP_SM3: u64 = 1 << 18;
pub const HWCAP_SM4: u64 = 1 << 19;
pub const HWCAP_ASIMDDP: u64 = 1 << 20;
pub const HWCAP_SHA512: u64 = 1 << 21;

/// ID レジスタの 4 ビットの欄
fn field(reg: u64, shift: u32) -> u64 {
    (reg >> shift) & 0xf
}

/// ID レジスタの値から (AT_HWCAP, AT_HWCAP2) を決める
pub fn from_id_registers(isar0: u64, pfr0: u64) -> (u64, u64) {
    let mut cap = 0;
    // FP と AdvSIMD の欄:0 = ある、1 = 半精度もある、0xf = ない
    match field(pfr0, 16) {
        0 => cap |= HWCAP_FP,
        1 => cap |= HWCAP_FP | HWCAP_FPHP,
        _ => {}
    }
    match field(pfr0, 20) {
        0 => cap |= HWCAP_ASIMD,
        1 => cap |= HWCAP_ASIMD | HWCAP_ASIMDHP,
        _ => {}
    }
    let at_least = |shift: u32, v: u64| field(isar0, shift) >= v;
    let bits = [
        (4, 1, HWCAP_AES),
        (4, 2, HWCAP_PMULL),
        (8, 1, HWCAP_SHA1),
        (12, 1, HWCAP_SHA2),
        (12, 2, HWCAP_SHA512),
        (16, 1, HWCAP_CRC32),
        (20, 2, HWCAP_ATOMICS),
        (28, 1, HWCAP_ASIMDRDM),
        (32, 1, HWCAP_SHA3),
        (36, 1, HWCAP_SM3),
        (40, 1, HWCAP_SM4),
        (44, 1, HWCAP_ASIMDDP),
    ];
    for (shift, v, bit) in bits {
        if at_least(shift, v) {
            cap |= bit;
        }
    }
    (cap, 0)
}

/// 今の CPU の (AT_HWCAP, AT_HWCAP2)
#[cfg(target_os = "none")]
pub fn current() -> (u64, u64) {
    let (isar0, pfr0): (u64, u64);
    // SAFETY: ID レジスタを読むだけ(EL1 から読める)
    unsafe {
        core::arch::asm!("mrs {}, id_aa64isar0_el1", out(reg) isar0, options(nomem, nostack));
        core::arch::asm!("mrs {}, id_aa64pfr0_el1", out(reg) pfr0, options(nomem, nostack));
    }
    from_id_registers(isar0, pfr0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cortex_a53_with_the_crypto_extension() {
        // QEMU の cortex-a53:ID_AA64ISAR0_EL1 = 0x11120(AES+PMULL、SHA1、SHA2、CRC32)、FP と AdvSIMD はある
        let (cap, cap2) = from_id_registers(0x0001_1120, 0x0000_0000_0000_2222);
        assert_eq!(
            cap,
            HWCAP_FP
                | HWCAP_ASIMD
                | HWCAP_AES
                | HWCAP_PMULL
                | HWCAP_SHA1
                | HWCAP_SHA2
                | HWCAP_CRC32
        );
        assert_eq!(cap2, 0);
    }

    #[test]
    fn cortex_a53_without_the_crypto_extension_like_the_pi_3() {
        // BCM2837(Pi 3B)は暗号の拡張を持たない:CRC32 だけ
        let (cap, _) = from_id_registers(0x0001_0000, 0x2222);
        assert_eq!(cap, HWCAP_FP | HWCAP_ASIMD | HWCAP_CRC32);
        assert_eq!(cap & HWCAP_SM3, 0);
    }

    #[test]
    fn newer_cores_report_lse_sha512_and_half_precision() {
        let isar0 = (2 << 20) | (2 << 12) | (1 << 8) | (2 << 4) | (1 << 36) | (1 << 44);
        let (cap, _) = from_id_registers(isar0, (1 << 16) | (1 << 20));
        for bit in [
            HWCAP_ATOMICS,
            HWCAP_SHA512,
            HWCAP_SM3,
            HWCAP_ASIMDDP,
            HWCAP_FPHP,
            HWCAP_ASIMDHP,
        ] {
            assert_ne!(cap & bit, 0, "{bit:#x}");
        }
        // FP の欄が 0xf:浮動小数点の命令はない
        assert_eq!(from_id_registers(0, 0xf << 16).0 & HWCAP_FP, 0);
    }
}
