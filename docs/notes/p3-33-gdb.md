# フェーズ3-33 GDB のスクリプト

計画書の「観察環境」の 1 つ、「起動処理を 1 命令ずつ追う GDB のスクリプト」を作った。QEMU の GDB サーバー(gdbstub)に `gdb-multiarch` をつなぎ、Python で書いたコマンドで、カーネルの動きを見る。

```bash
cargo xtask run --gdb      # QEMU が 1234 番で GDB を待ち、最初の命令の前で止まる(-s -S)
cargo xtask gdb boot       # 別の端末で。boot.gdb を流したあと、GDB のプロンプトが出る
cargo xtask gdb syscall    # システムコールを見張る
cargo xtask gdb            # 共通の設定だけ読んで、あとは手で
```

## boot.gdb:起動を 1 命令ずつ

```text
EL1  pc 0x40200000 <_start>:	mrs	x1, mpidr_el1
     SCTLR_EL1 0xc50838 (MMU off)
--- EL1 ---
0x40200000 <_start>:	mrs	x1, mpidr_el1
0x40200004 <_start+4>:	and	x1, x1, #0xff
0x40200008 <_start+8>:	cbnz	x1, 0x40200184 <_start+388>
...
0x402000a4 <_start+164>:	str	xzr, [x1], #8
0x402000a8 <_start+168>:	b	0x4020009c <_start+156>
    (ループ:0x402000ac まで一気に進める)
...
0x40200130 <_start+304>:	msr	tcr_el1, x5
0x40200134 <_start+308>:	msr	ttbr0_el1, x2
0x40200138 <_start+312>:	msr	ttbr1_el1, x2
...
0x40200168 <_start+360>:	msr	sctlr_el1, x5
0x4020016c <_start+364>:	isb
0x40200170 <_start+368>:	ldr	x5, 0x402002c8 <_secondary_start+300>
0x40200174 <_start+372>:	br	x5
--- higher half:0xffff000040200178 に跳んだ(ここからは仮想アドレス) ---
EL1  pc 0xffff000040200178 <_start+376>:	ldr	x1, 0xffff0000402002d0 <_secondary_start+308>
     SCTLR_EL1 0x4c5d83d (MMU on)
     TTBR1_EL1 0x000000004095d000
Thread 1 hit Breakpoint 1.2, kernel_main () at bsp/qemu-virt/src/main.rs:132
```

(QEMU virt で実際に出たもの。途中を略した)

読みどころは、BSS を 0 で埋める、ページテーブルを作る、MAIR・TCR・TTBR を設定する、SCTLR の M ビットで MMU を入れる、`br x5` で higher half に跳ぶ、の流れ。

### 物理アドレスにも名前を付ける

カーネルは仮想アドレス `0xffff_0000_0000_0000 + 物理アドレス` にリンクしている(higher half)。ELF のシンボルは仮想アドレスなので、MMU を入れる前(物理アドレス `0x40200000` で動いている間)は、GDB が `?? ()` としか出せない。

そこで、同じ ELF をずらしてもう一度読む。

```text
add-symbol-file <ELF> -o -0xffff000000000000
```

こうすると物理アドレスにも `<_start+4>` のように名前が付く。`break kernel_main` は物理と仮想の 2 か所に置かれる(`2 locations`)。

### ループを飛ばす

BSS を埋めるループは約 4000 回まわる。1 命令ずつ全部出すと読めないし、遅い。一度見た命令に戻ってきたらループとみなし、それまでに見た一番後ろの命令の次にブレークポイントを置いて一気に進める。ループの出口がそこでなかったときのため、`kernel_main` にも止まる場所を置く。

## syscall.gdb:システムコールを見張る

```text
syscall  64 write            (0x1, 0x1010140, 0x17)
syscall  94 exit_group       (0x0, 0x1010140, 0x17)
syscall  96 set_tid_address  (0x1038c08, 0x10189ac, 0x0)
syscall  29 ioctl            (0x1, 0x5413, 0x7ffffffedba8)
syscall  66 writev           (0x1, 0x7ffffffedb30, 0x2)
syscall  56 openat           (0xffffffffffffff9c, 0x1000281, 0x20000)
```

`kernel::syscall::dispatch(p, nr, a)` の **1 命令目** にブレークポイントを置き、x1(番号)と x2 が指す配列(引数)を読む。関数名にブレークポイントを置くと、GDB は前置き(prologue)のあとで止まり、x1 はもう別の値になっている。名前は自動生成の `docs/generated/syscalls.md` の表から引く(手で二重に持たない)。

最初のプログラム `/bin/hello`(アセンブリ)の write(1, buf, 23) と exit_group(0) のあと、次のプログラム(musl の hello)の set_tid_address が続く。`cargo xtask run --trace syscall`(カーネルが自分で出すトレース)と比べると、GDB はカーネルを作り直さずに、外から同じものが見える。

### 見つかったこと:同じものが 2 回出た

最初は exit_group がいつも 2 回出た。カーネルのトレースでは 1 回で、GDB に一から書いたスクリプトでも 1 回だった。原因はスクリプトのほうにあった。`continue` がブレークポイント以外の理由で止まったとき(4 つのコアの GDB でよくある)も、レジスタを読んで出していた。止まった pc が `dispatch` の入口かを確かめてから出すようにした。

## 中身

| ファイル | 役目 |
| --- | --- |
| `tools/gdb/pios.gdb` | 共通の設定。pios.py を読む |
| `tools/gdb/pios.py` | コマンド:`pios-regs`(例外レベル、pc、sp、SCTLR・TTBR・VBAR・ESR・FAR)、`pios-boot [N]`、`pios-syscalls [N]` |
| `tools/gdb/boot.gdb` | pios-regs → pios-boot → pios-regs → kernel_main まで |
| `tools/gdb/syscall.gdb` | pios-syscalls 20 |

例外レベルは CPSR のビット 3:2 から読む。システムレジスタは QEMU の gdbstub が見せる(見せない版では出さない)。

## テスト

`cargo xtask test --snapshot` の中で、QEMU を GDB 待ち(テスト用のポート 12340)で起動し、バッチの GDB で boot.gdb と syscall.gdb を流して、出力に印が出ることを確かめる。

- boot:`<_start>:`、`MMU off`、`--- higher half`、`MMU on`、`kernel_main ()`
- syscall:`64 write`、`94 exit_group`、`96 set_tid_address`

QEMU が待ち受けを始める前につなぐと断られるので、`Connection refused` のときは少し待ってつなぎ直す。
