# フェーズ2-104 非ブロッキングは開いたファイルの状態、uname は Linux と名乗る

`uv python find` が、ディスクの `/usr/bin/python3` を見つけられなかった。`-vv` で追うと、2 つの別々の問題だった。

## 1. Rust の std が「Not a tty」でパニックした

```
TRACE Querying interpreter executable at `/usr/bin/python3`
thread 'main2' panicked at library/std/src/sys/process/mod.rs:71:17:
called `Result::unwrap()` on an `Err` value: Os { code: 25, message: "Not a tty" }
```

uv は Python を子として動かし、出力を `Command::output()` で受け取る。std はこのとき子の stdout と stderr の 2 本のパイプを同時に読むので、両方を非ブロッキングにする(`read2` → `set_nonblocking`)。Linux 版の std は、これを `fcntl` ではなく `ioctl(fd, FIONBIO, &1)` でやる。Pi-OS の `ioctl` は端末にしか効かず、パイプには `ENOTTY` を返していた。

調べると、Pi-OS のパイプは `O_NONBLOCK` をまったく見ていなかった(`pipe2(O_NONBLOCK)` でも待った)。`fcntl(F_SETFL)` も `O_APPEND` しか変えなかった。

### Linux の約束

- `O_NONBLOCK` は**開いたファイル**の状態(fd ではない)。`dup` や fork で共有する
- 最初は `open`・`pipe2`・`socket`・`eventfd` のフラグで決まり、あとから `fcntl(F_SETFL)` か `ioctl(FIONBIO)` で変えられる。`F_GETFL` で見える
- パイプを読む:何もなく、書く側がまだいれば `EAGAIN`(書く側が全部閉じていれば 0)
- パイプに書く:`PIPE_BUF`(4096)以下は、全部入るときだけ書く(ほかの書き込みと混ざらないように)。それより大きければ入るだけ書く。1 バイトも書けなければ `EAGAIN`

### 作り

```
OpenFile.nonblock(AtomicBool)   作るときのフラグから。F_SETFL と FIONBIO で変える。F_GETFL に出す
File::read_with(offset, buf, nonblock) / write_with(…)   既定は read / write のまま(待たないファイル)
  パイプ:nonblock なら待たずに EAGAIN(書く側は write_now:PIPE_BUF の決まり)
  eventfd:作ったときの EFD_NONBLOCK ではなく、開いたファイルの状態を見る
read / write のシステムコール:f.file.read_with(…, f.nonblocking())
ソケット:作ったときのフラグではなく f.nonblocking()
```

ついでに、std がよく使う `ioctl(FIOCLEX)` / `ioctl(FIONCLEX)`(close-on-exec を付ける・外す)も、どのファイルにも効くようにした。

## 2. 「知らない OS:pi」

パニックが消えると、uv は Python を捨てた。

```
Skipping bad interpreter at `/usr/bin/python3`: Unknown operating system: `pi`
```

Pi-OS の `uname` は sysname が `Pi-OS`、release が `0.1.0`。Python の `sysconfig.get_platform()` は知らない OS だと `pi-os-0.1.0-aarch64` を作り、uv はこれを `-` で切って OS を `pi` と読んだ。

Linux の ABI と互換にしているのだから、`uname` も Linux と名乗ることにした(ADR-0011)。gVisor や WSL1 と同じ。

| sysname | nodename | release | version | machine |
| --- | --- | --- | --- | --- |
| Linux | pi | 6.1.0-pios | #1 Pi-OS 0.1.0 | aarch64 |

Pi-OS であることは `version` と `/proc/version` に残る。

## 確かめたこと

- 互換テスト `nonblock`:`pipe2(O_NONBLOCK)`、`F_SETFL` で付けて外す、`dup` と共有、`FIONBIO` で付けて外す、空の読みは EAGAIN、いっぱいまで書くと 65536 バイトでそのあと EAGAIN、`FIOCLEX`/`FIONCLEX`、パイプへの `TIOCGWINSZ` は ENOTTY のまま、eventfd もあとから非ブロッキングに。Linux と同じ結果。直す前の Pi-OS は、最初の空の読みで待ち続けた
- ホストのテスト:パイプの非ブロッキングの読み書き、PIPE_BUF 以下は全部か無し、読む側がいなければ EPIPE。uname の各項目
- 互換テスト `busybox uname -sm`:`Linux aarch64`
- 両方の BSP の結合テスト、スナップショット

## uv で試すと

`PATH=/usr/bin uv python find` は Python に問い合わせられるようになり、次で止まる:

```
[pi-os] unimplemented syscall 434
  cause: Can't use Python at `/usr/bin/python3`
  cause: Could not detect a glibc or a musl libc (while running on Linux)
```

- 434 は `pidfd_open`
- uv は Python に `sys.executable` の ELF を読ませ、動的リンカ(PT_INTERP)から musl を見分ける。Pi-OS の `/usr/bin/python3` は静的リンクなので見分けられない
- 既定の PATH(`/sbin:/usr/sbin:/bin:/usr/bin`)では、どのディレクトリも調べずに「見つからない」になる(`PATH=/sbin:/usr/bin` などでは調べる)

## 宿題

- Pi-OS には `alarm`・`setitimer` がない(互換テストで、固まったときに止める仕掛けに使えなかった)
