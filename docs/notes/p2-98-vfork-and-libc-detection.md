# フェーズ2-98 本物の vfork と、uv が libc を見分けられるようにする

## 何が起きていたか

uv の `python list` と `init` が `Could not detect either glibc version nor musl libc version` で止まっていた(p2-97)。uv 0.13.10 のソース(`crates/uv-platform/src/libc.rs`)を読むと、uv はこうやって libc を見分ける:

1. `/bin/sh`、`/usr/bin/env`、`/bin/dash`、`/bin/ls` の順に ELF を読み、最初に見つかった動的リンカ(PT_INTERP)を使う。静的リンクのものは飛ばす
2. どれにもなければ、アーキテクチャごとの決まった場所を探す(aarch64 なら `/lib/ld-linux-aarch64.so.1`、`/lib/ld-musl-aarch64.so.1` など)
3. 見つけた動的リンカを**引数なしで子プロセスとして動かし**、標準エラー出力から `Version 1.2` の形を読めれば musl
4. 環境変数 `UV_LIBC` があれば、見分けを飛ばす

Pi-OS の `/bin/sh` などは静的リンクなので、2 で `/lib/ld-musl-aarch64.so.1` が見つかる。そのあとの 3 で 2 つつまずいていた。

## つまずき 1:動的リンカに実行の権限がなかった

ディスクの `/lib/ld-musl-aarch64.so.1` は 644 だった(tar を作るとき、`bin/` の下だけを 755 にしていた)。動かすと `Permission denied`。Alpine などの musl のシステムでは、動的リンカは実行できるファイルで、引数なしで動かすと:

```
musl libc (aarch64)
Version 1.2.6
Dynamic Program Loader
Usage: ...
```

を標準エラー出力に出す。`user/build.rs` で `lib/ld-musl-*` も 755 にした。Pi-OS の execve は、動的リンカ(ET_DYN、PT_INTERP なし)を直接動かしても、そのまま動いた。

## つまずき 2:vfork をメモリを写す fork として扱っていた

Pi-OS のシステムコールのトレース(`--features trace-syscalls`)で見ると、uv が子を作る `clone(0x4111)` が `ENOMEM` になっていた。

```
[trace] pipe2(0x400002456450, 0x80000) = 0
[trace] clone(0x4111, 0x4000024562f0, 0x26be0a0) = -12 (ENOMEM)
```

`0x4111` は `CLONE_VM | CLONE_VFORK | SIGCHLD`。musl の `posix_spawn`(Rust の `std::process::Command` が使う)は、この形で子を作る。

- `CLONE_VM`:子は親とメモリを共有する(写さない)
- `CLONE_VFORK`:子が execve するか終わるまで、親は止まって待つ

Pi-OS はこれを「メモリを写す fork」として扱っていた(「子は exec か _exit しかしないので、写しても結果は同じ」)。uv はコードだけで 35MB あり、ヒープも合わせて写そうとして、QEMU virt の 128MB が足りなくなった。写しても結果が同じというのも厳密には正しくない。Linux では vfork の子が書いたメモリは親にも見える。

### 本物の vfork にした

```
clone(CLONE_VM | CLONE_VFORK, newsp)
  子 = Process::vfork_child()     メモリは共有(UserMemory::share)、fd の表・ハンドラ・上限などは写す
  印 = Vfork::new()               子は VforkRelease(印)を持つ
  → Action::Fork { child, sp: newsp, vfork: Some(印) }

boot:子を動かし始めたら、印.wait()   子がメモリを返すまで親は待つ(シグナルでは中断しない。Linux と同じ)

子が execve:p.mem = 新しいメモリ; p.vfork_release = None   ← VforkRelease の Drop で親を起こす
子が終わる:Process が捨てられる                          ← 同じく Drop で親を起こす
```

- 子は親のスタックではなく、`posix_spawn` が用意した `newsp` のスタックで動く。親は待っているので、共有したメモリを親子で同時に触ることはない
- `CLONE_VM` だけ(`CLONE_VFORK` なし)なら、メモリを共有して、親は待たない
- `CLONE_VFORK` だけ(`CLONE_VM` なし)なら、メモリは写し、親は待つ

## 互換テストで比べられなかったこと

qemu-user は vfork を普通の fork としてまねるので、vfork の子の書き込みが親に見えない(本物の Linux では見える)。`madvise` のときと同じく、比べる相手が本物とちがうので、互換テスト(`vfork.c`)では `posix_spawn` で子を作れることだけを比べ、メモリの共有はカーネルのホストのテストで確かめた。

## 確かめたこと

- ホストのテスト:vfork の子は親のメモリを共有する(子の書き込みが親に見える)、fd の表は写す、子の execve と終わりで印が立つ、CLONE_VM だけなら待たない、スレッドは待たない
- QEMU の結合テスト:`/lib/ld-musl-aarch64.so.1` を直接動かすと `Version 1.2…` を出す(両方の BSP)
- 互換テスト `vfork`:48MB を使っているプロセスが `posix_spawn("/proc/self/exe", …)` で子を作り、子の出力をパイプで受け取れる。Linux と同じ結果

## uv で試すと

`uv python list` が動いて、`cpython-3.15.2-linux-aarch64-musl  <download available>` などの一覧を出した。musl だと正しく見分けている。

次の 2 つは別の問題:

- `uv python find` は、ディスクの `/usr/bin/python3`(CPython 3.15.2)を見つけない
- `uv init` は `system register access trapped`(ユーザー空間からのシステムレジスタの読み出し)で止まる
