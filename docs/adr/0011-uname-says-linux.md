# ADR-0011: uname は Linux と名乗り、Pi-OS であることは version に残す

- 状態:採用
- 日付:2026-11-28

## 背景

`uv python find` が、ディスクの `/usr/bin/python3` を見つけても使わなかった。

```
Skipping bad interpreter at `/usr/bin/python3`: Unknown operating system: `pi`
```

uv は Python に小さなスクリプトを動かさせ、`sysconfig.get_platform()` などで、どの OS の Python かを調べる。Pi-OS の `uname` は sysname に `Pi-OS`、release に `0.1.0` を返していた。Python の `sysconfig.get_platform()` は、知らない OS だと `<sysname を小文字に>-<release>-<machine>`(`pi-os-0.1.0-aarch64`)を作り、uv はこれを `-` で切って OS を `pi` と読んだ。

Pi-OS は Linux の ABI(システムコールの番号、構造体、ELF、musl)と互換にしている(ADR-0001)。プログラムは Linux 用にビルドされたもの(`sys.platform` も `linux`)だが、実行中に `uname` を見て OS を確かめるものが多い:

- Python の `platform.system()`、`sysconfig`
- Node.js の `os.type()`、`os.release()`
- libuv(Node.js の中)は release を見て、io_uring などの新しい機能を使うかを決める
- `uname -s` を見るシェルスクリプト(configure など)

## 決定

`uname` は次を返す。

| 項目 | 値 |
| --- | --- |
| sysname | `Linux` |
| nodename | `pi` |
| release | `6.1.0-pios` |
| version | `#1 Pi-OS 0.1.0` |
| machine | `aarch64` |

Pi-OS であることは、`version` と `/proc/version`(`Pi-OS version 0.1.0 (aarch64)`)に残す。

## 理由

- Linux の ABI を真似る他のカーネルも同じにしている。gVisor は `Linux` と `4.4.0`、WSL1 は `Linux` と `4.4.0-…-Microsoft` を返す。sysname を見て Linux 用の動きをするプログラムを、そのまま動かすため
- sysname を `Pi-OS` のままにして、uv などに手を入れる案:ユーザー空間のプログラムを OS に合わせて直すのは、この OS の目的(既存の Linux のプログラムを動かして、カーネルの動きを学ぶ)に合わない
- release を `6.1.0` にした理由:Pi-OS が真似ているのは、だいたい今の Linux のシステムコール(statx、openat2、eventfd2、prlimit64 など)。古すぎる版(`2.6` など)だと、「古いカーネルでは動かない」と止まるプログラムがある。新しい機能を版で判断して試すプログラムも、ENOSYS が返れば古いやり方に戻る(Pi-OS は知らないシステムコールに ENOSYS を返し、`/proc/pios/unimplemented` に記録する)ので、それで何が要るかが分かる
- `-pios` を付けて、release からも Pi-OS と分かるようにする

## 影響

- uv が Pi-OS の Python を Linux の Python として使える
- release を見て機能を決めるプログラムは、Linux 6.1 にある機能を試す。Pi-OS に足りないものは ENOSYS になり、`/proc/pios/unimplemented` に出る
- 「Linux かどうか」で Pi-OS を見分けることはできなくなる。見分けたいときは version か `/proc/version` を見る
