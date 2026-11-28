# フェーズ2-100 tmpfs の中身をページに置く(メモリが足りなくてもカーネルを止めない)

## 何が起きていたか

`uv init` が Python(28.9MiB)をダウンロードしている途中で、カーネルがパニックした(p2-99)。

```
!!! KERNEL PANIC !!!
memory allocation of 2097152 bytes failed
```

gdb で `alloc::alloc::handle_alloc_error` にハードウェアのブレークポイントを置くと、確保していたのは:

```
#8  Vec<u8>::resize
#9  <kernel::fs::tmpfs::TmpFile as File>::write   (tmpfs.rs)
#10 kernel::syscall::fs::write_from
```

uv のキャッシュは `$HOME/.cache/uv` で、試しでは `HOME=/tmp/home` にしていた。`/tmp` は tmpfs で、ファイルの中身を `Vec<u8>` に入れていた。`Vec` はカーネルのヒープ(4MB)から取られ、足りなくなると 2 倍に伸ばそうとする。1MB → 2MB に伸ばすところで、ヒープが尽きた。

Rust の `alloc` は、確保に失敗すると(`try_reserve` などを使わない限り)パニックする。カーネルのヒープは「小さくて、尽きないもの」として使うのが前提で、ユーザーが大きさを決められるもの(ファイルの中身)を入れてはいけなかった。

> 余談:最初は直したあとも同じパニックが出た。手で試すときに起動していた `target/aarch64-unknown-none/debug/bsp-qemu-virt` は、`cargo xtask test` では作り直されない(テストは別のバイナリ)。`cargo build -p bsp-qemu-virt` してから試すこと。

## 直し方:中身を物理メモリのページに置く

Linux の tmpfs も、中身はページキャッシュのページ(物理メモリのフレーム)に置く。Pi-OS も同じにした。

```
fs::pages::PageStore   フレームの取り先(hal::mmu::PhysMemory)と、ファイルシステム全体で使えるページの数
fs::pages::Pages       1 つのファイル:ページの番号 → フレーム の表(BTreeMap)と、長さ
```

- 書く:書く場所のページにフレームがなければ取る。取れなければ、そこまでに書けた分を返す(1 バイトも書けなければ `ENOSPC`)。Linux と同じ
- 読む:フレームのないページ(穴)は 0 として読む。穴はフレームを使わない
- 縮める(truncate):先のページのフレームを返し、残った最後のページの切った先を 0 にする(あとで伸ばしたときに古い中身が見えないように)
- ファイルが捨てられる(名前が消え、開いている人もいない):`Drop` で全部のフレームを返す
- 上限:Linux の tmpfs の既定と同じく、物理メモリの半分(QEMU virt の 128MB なら 64MB)
- `statfs`(`df`):ブロックの大きさ 4096、全体 = 上限、空き = 上限 − 使っている数

ヒープに残るのは、ページの番号からフレームへの表だけ(1 ページあたり十数バイト)。

ホストのテストでは、カーネルのほかのテストと同じ偽の物理メモリ(`FakePhys`)を渡し、使っているフレームの数を数えて確かめる。

## 確かめたこと

- ホストのテスト:中身はフレームに入る(3 ページと少しで 4 フレーム)、ページをまたぐ読み書き、穴はフレームを使わず 0 と読める、上限に届くと書けた分を返し次は ENOSPC、`df` の数字、truncate と削除でフレームが戻る、縮めて伸ばすと 0
- QEMU の結合テスト(両方の BSP):`/tmp` のファイルを 2 倍ずつ 16MB(ヒープの 4 倍)まで育てられ、`df` の使用量が増え、消すと戻る。直す前は `memory allocation of 1048576 bytes failed` でカーネルが止まった

## uv で試すと

カーネルは止まらなくなった。uv は自分でエラーを出して終わる:

```
error: Failed to extract archive: cpython-3.15.2-...-install_only_stripped.tar.gz
  cause: failed to write file python/lib/libpython3.15.so.1.0: No space left on device (os error 28)
```

展開した Python は 64MB に入らない。キャッシュと Python は、ディスク(ext2)に置くことになる(A-5 で扱う)。

## 残っていること

カーネルのヒープを使うところは、ほかにもユーザーが大きさを決められるものがある(パイプやソケットのバッファ、`read` の一時バッファなど)。いまは大きさに上限を付けている(`read`・`write` は 1 回に 64KiB ずつ、ソケットは 1MiB まで)ので尽きないが、ヒープそのものが尽きたときにパニックではなく `ENOMEM` を返す仕組みは、まだない。
