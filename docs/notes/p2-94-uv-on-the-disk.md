# フェーズ2-94 uv をディスクに入れる(uv --version が動く)

## したこと

- `cargo xtask` がディスクを作るとき(`make_disk`)、`user/third_party/uv/` の公式のリリースの tar.gz を `.sha256` で確かめてから、`uv` を ext2 の `/usr/bin/uv` に展開する。展開したもの(36MB)はリポジトリに置かない
- ext2 の領域を 64MiB から 128MiB にした(ユーザーランドと CPython で約 32MB を使っていて、uv が入らなかった)。ディスク全体は 333824 セクタになり、スナップショットの `virtio-blk: /dev/vda, … sectors` の行を直した
- QEMU の結合テスト `uv_runs_from_the_disk`:`uv --version` が `uv 0.13.10 …` を出す

uv の ELF は、読み込む部分が約 35MB(コードが 34.6MB、データが 1.5MB)。Pi-OS は execve で全部をすぐにメモリへ読み込む(触ったときに読む仕組みはまだない)が、QEMU virt の 128MB で足りた。

## Pi-OS の上で試したこと

シェルで打ってみた結果:

| コマンド | 結果 |
| --- | --- |
| `uv --version` | 動く |
| `uv pip --help` | 動く |
| `uv cache dir`、`uv python list`、`uv init` | 止まる:`Failed building the Runtime: Os { code: 38, … "Function not implemented" }` |

`/proc/pios/unimplemented` には `19 3`(システムコール 19 番が 3 回)。19 番は `eventfd2`。uv は非同期の実行環境 tokio を使い、tokio は epoll で待っているスレッドを起こすのに eventfd を使う。`--version` や `--help` は tokio を作る前に答えるので動いた。

## 次にすること

ホストの `qemu-aarch64 -strace` で `uv cache dir`、`uv python list`、`uv init` などを動かし、Pi-OS の対応表にないシステムコールを探すと 3 つあった。

| システムコール | uv が使うところ |
| --- | --- |
| `eventfd2`(19) | tokio が epoll で待っているスレッドを起こす |
| `prlimit64`(261) | 開けるファイルの数の上限(`RLIMIT_NOFILE`)を調べて、上げる |
| `flock`(32) | キャッシュのロック(`LOCK_SH`・`LOCK_EX`・`LOCK_UN`、`LOCK_NB`) |

`eventfd2` から順に足す。
