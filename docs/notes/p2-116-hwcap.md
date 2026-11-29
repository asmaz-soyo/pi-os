# フェーズ2-116 AT_HWCAP:CPU の機能をプログラムに知らせる

## なぜ必要か

p2-115 で、uv が入れた Python が、OpenSSL の `_armv8_sm3_probe`(SM3 の命令を実際に試す)で落ちていた。OpenSSL が命令を試すのは、カーネルが CPU の機能を知らせてくれないときだけ。Linux は ELF の補助ベクタ(auxv)の `AT_HWCAP` / `AT_HWCAP2` で、CPU が持っている機能をビットで知らせる。プログラムは `getauxval(AT_HWCAP)` で読む。Pi-OS の補助ベクタには、これがなかった。

## 決め方

Linux の arm64 と同じく、CPU の ID レジスタの欄から決める(`arch/arm64/kernel/cpufeature.c`)。

| レジスタの欄 | 値 | HWCAP |
| --- | --- | --- |
| ID_AA64PFR0_EL1.FP [19:16] | 0 / 1 / 0xf | FP / FP + FPHP / なし |
| ID_AA64PFR0_EL1.AdvSIMD [23:20] | 0 / 1 / 0xf | ASIMD / ASIMD + ASIMDHP / なし |
| ID_AA64ISAR0_EL1.AES [7:4] | 1 / 2 | AES / + PMULL |
| .SHA1 [11:8]、.SHA2 [15:12] | 1、1 / 2 | SHA1、SHA2 / + SHA512 |
| .CRC32 [19:16] | 1 | CRC32 |
| .Atomic [23:20] | 2 | ATOMICS(LSE) |
| .RDM、.SHA3、.SM3、.SM4、.DP | 1 | ASIMDRDM、SHA3、SM3、SM4、ASIMDDP |

- `arch::hwcap::from_id_registers`:値から決める(ホストでテストできる)。`current()` は CPU のレジスタを読む
- コアのカーネルは CPU のレジスタを読まない(ポート&アダプター)。boot が起動のときに `kernel::exec::set_hwcaps(arch::hwcap::current())` で登録し、exec が補助ベクタに入れる
- Linux が立てる `EVTSTRM`(タイマのイベントの流れ)と `CPUID`(ID レジスタを EL0 から読むのをカーネルがまねる)は、Pi-OS はしていないので立てない

QEMU の cortex-a53 は暗号の拡張を持つ(`0xfb`:FP、ASIMD、AES、PMULL、SHA1、SHA2、CRC32)。Pi 3B の BCM2837 は暗号の拡張を持たない(CRC32 だけ)。どちらも本物の値が渡る。

## 確かめたこと

- arch のテスト:暗号の拡張のある cortex-a53、ない cortex-a53(Pi 3B)、新しいコア(LSE、SHA512、SM3、半精度)、FP のないとき
- カーネルのテスト:補助ベクタに AT_HWCAP と AT_HWCAP2
- QEMU の結合テスト(両方の BSP):`getauxval(AT_HWCAP)` に FP と ASIMD が立っている(`0xfb`)
