# フェーズ2-99 ユーザー空間から仮想カウンタを読めるようにする(CNTVCT_EL0)

## 何が起きていたか

`uv init` が `[pi-os] user fault: system register access trapped at pc 0x1f50180` で止まった。uv を逆アセンブルすると、その場所は:

```
1f50180: d53be040   mrs  x0, CNTVCT_EL0
```

ユーザー空間(EL0)から、Generic Timer の仮想カウンタを直接読んでいる。時間を細かく測るライブラリは、システムコールより速いのでこれを使う。

## EL0 からカウンタを読む許可:CNTKCTL_EL1

AArch64 では、EL0 がカウンタやタイマのレジスタに触れてよいかを、EL1 が `CNTKCTL_EL1` で決める。

| ビット | 名前 | 立てると |
| --- | --- | --- |
| 0 | EL0PCTEN | 物理カウンタ(CNTPCT_EL0)を読める |
| 1 | EL0VCTEN | 仮想カウンタ(CNTVCT_EL0)を読める |
| 8 | EL0VTEN | 仮想タイマを触れる |
| 9 | EL0PTEN | 物理タイマを触れる |

`CNTFRQ_EL0`(周波数)は、0 か 1 が立っていれば読める。Linux は EL0VCTEN だけを立てる(`arch_counter_set_user_access`)。vDSO の `clock_gettime` も、これでシステムコールに入らずに時刻を出している。Pi-OS はどれも立てていなかったので、読むと例外(システムレジスタのアクセスのトラップ)になった。

`arch/aarch64/src/boot.rs` で EL1 に入ったところで、Linux と同じく `CNTKCTL_EL1 = 2`(EL0VCTEN だけ)にした。仮想カウンタは物理カウンタと同じ値(`CNTVOFF_EL2 = 0`)。タイマを触ったり、物理カウンタを読んだりはできないまま。

## 確かめたこと

- 互換テスト `cntvct`:EL0 から `CNTFRQ_EL0` と `CNTVCT_EL0` を読み、カウンタが進むこと、カウンタで測った時間が `clock_gettime` とほぼ同じ(2 割以内)であること。Linux と同じ結果。直す前は Pi-OS で例外になった
- 両方の BSP の結合テスト

## uv で試すと

`uv init` は先に進み、ネットワーク越し(HTTPS)に Python のダウンロードを始めた:

```
Downloading cpython-3.15.2-linux-aarch64-musl (download) (28.9MiB)
[pi-os] unimplemented syscall 437
[pi-os] unimplemented syscall 291
!!! KERNEL PANIC !!!
panicked at …/alloc/src/alloc.rs:699:9:
memory allocation of 2097152 bytes failed
```

次に直すこと:

- カーネルのヒープから 2MB を確保できずに、カーネルがパニックした。メモリが足りないときは、システムコールが `ENOMEM` を返すべきで、カーネルが止まってはいけない
- `openat2`(437)と `statx`(291)
- ユーザー空間の例外で 1 つのスレッドだけが終わり、ほかのスレッドが残って固まる(Linux では SIGSEGV はスレッドのグループ全体を終わらせる)。前回の `uv init` は例外のあと固まった
