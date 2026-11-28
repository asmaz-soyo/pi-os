# フェーズ2-106 CPython を musl の動的リンク(PIE)に、musl の libc.so を正しくリンクする

## 何が起きていたか

uname を直すと(p2-104)、`uv python find` は次で止まった:

```
Can't use Python at `/usr/bin/python3`
  cause: Could not detect a glibc or a musl libc (while running on Linux)
```

uv は Python に小さなスクリプトを動かさせ、`sys.executable` の ELF を読んで動的リンカ(PT_INTERP)を探し、それを動かして musl の版を知る(p2-98 で uv 自身がやっていたのと同じ)。Pi-OS の `/usr/bin/python3` は静的リンクだったので、動的リンカがなく、「libc が分からない」になった。uv が配る Python(python-build-standalone の musl 版)も動的リンク。そこで、ディスクの CPython も musl の動的リンクにした。

ここから 3 つの問題が順に出た。

## 1. libc.so に memcpy や cos がない

動的リンクの Python を動かすと:

```
Error relocating python3: strlen: symbol not found
Error relocating python3: memcpy: symbol not found
Error relocating python3: cos: symbol not found
```

musl の `.lo` には `memcpy` も `cos` もある(`T memcpy`)のに、`libc.so` の外に見せる表(`.dynsym`)にない。原因はリンクに使った zig cc:

- zig cc は、リンクのときにいつも zig の **compiler-rt** を足す
- compiler-rt は、`memcpy`・`strlen`・`cos` なども「弱い(weak)・隠れた(hidden)」シンボルとして持っている
- ELF では、同じシンボルの定義や参照が 1 つでも hidden なら、シンボル全体が hidden になる。強い musl の定義が選ばれても、外には見えない

今までの動的リンクのプログラム(`dynhello`)は、こういう関数を自分の中に(compiler-rt から)持っていたので気づかなかった。zig cc には compiler-rt を外すオプションがない。

### 直し方:リンクだけ自分でやる

`user/build.rs` の `relink_without_hidden_builtins`:

1. いつもどおり make で musl を作る(`.lo` は zig cc でコンパイルしたもので正しい)
2. `make -n lib/libc.so` で、リンクに使う `.lo` の一覧を得る
3. compiler-rt を `zig build-obj …/compiler_rt.zig` で 1 つのオブジェクトにする(musl が libgcc から要る関数:aarch64 の 128 ビットの long double の計算 `__addtf3` などのため)
4. musl が自分で定義するシンボルを、compiler-rt の中ではローカルにする(`llvm-nm` で一覧を取り、`llvm-objcopy --localize-symbols`。どちらも rustup の llvm-tools)
5. compiler-rt を足さない素のリンカ(`zig ld.lld`)で、musl の Makefile と同じ指定でリンクする

## 2. 動的リンカの約束:dynamic.list

musl の configure は、`-Wl,--dynamic-list=dynamic.list` を試し、zig cc では失敗したので黙って外していた。このリストは:

- 外から差し替えられる(interpose できる)のは、`environ`・`stdin`・`malloc` など、リストの名前だけ
- ほかは libc の中で結びつける(PLT を通らない)。動的リンカ(libc.so 自身)が、自分の準備が終わる前に PLT を通って呼ばないように

自分でリンクするときに、これも付けた。

## 3. copy relocation で environ が壊れる

libc.so を直すと、Python は起動してすぐに NULL を読んで落ちた。qemu-user と gdb で見ると、`=` と比べながら `environ` の項目を読むところで、`environ` の指す先がでたらめだった。

PIE でない実行ファイルが libc の変数(`environ`)を使うと、リンカは実行ファイルの中に写しを作り、動的リンカに「libc の値をここに写して、以後はこちらを使う」と頼む(**copy relocation**)。libc の中では同じ変数を別名 `__environ` で書くので、実行ファイルの側に両方の名前がそろっている必要がある。リンカは、リンクした libc.so で同じ場所にある別名を見て、それを足す。ところが zig cc は、本物の libc.so ではなく自前の「名前だけの libc.so」とリンクするので、別名がそろわない。libc が `__environ` に書いた値が、Python の写しに届かなかった。

直し方:Python を **PIE**(`-fPIE -pie`)でビルドする。PIE は位置に依らないコードなので、libc の変数も GOT を通して読む。copy relocation は作られない(`readelf -r` で R_AARCH64_COPY が 0 になった)。Pi-OS の execve は、PIE(ET_DYN で PT_INTERP あり)をそのまま読み込めた。

## 確かめたこと

- `libc.so` の `.dynsym` に `memcpy`・`strlen`・`cos`・`exp` がある
- ホストの qemu-user で、同じ Python と libc.so が動く(Pi-OS の問題とビルドの問題を分けるため)
- QEMU の結合テスト(両方の BSP):CPython、動的リンクのプログラム、動的リンカ単体
- QEMU の結合テスト(qemu-virt):`uv python find` が `/usr/bin/python3` と答える(新しいテスト)

## 残っていること

- `uv python find` は `pidfd_open`(434)を呼ぶ(ENOSYS なら古いやり方に戻る)
