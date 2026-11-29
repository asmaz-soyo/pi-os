# フェーズ2-117 memfd_create と、uv が配る Python

## uv が配る Python が動いた

ext2 を 256MiB に広げ(uv (24))、例外を同期のシグナルにし(p2-115)、AT_HWCAP を渡す(p2-116)と、uv が配る Python が Pi-OS の上で動いた:

```
$ uv python install 3.15
Downloaded cpython-3.15.2-linux-aarch64-musl (download)
Installed Python 3.15.2 in 15m 08s
$ uv python find --managed-python
/home/u/.local/share/uv/python/cpython-3.15-linux-aarch64-musl/bin/python3.15
$ … -c 'import sys, ssl, hashlib; …'
PY 3.15.2 OpenSSL 3.5.9 29 Sep 2026 85b42e17
$ uv init m --managed-python; cd m; uv run python -c 'import sys; print(sys.executable)'
Creating virtual environment at: .venv
/home/u/m/.venv/bin/python
```

OpenSSL は AT_HWCAP で CPU の機能を知るので、SM3 の命令を試して落ちることはなくなった。インストールの 15 分は、ほとんどが QEMU の上での展開(28.9MB の gzip を解いて、約 90MB を ext2 に書く)。

## memfd_create

最後に残った未実装は 279(`memfd_create`)だった。

`memfd_create(name, flags)` は、どのディレクトリにも名前のない、メモリの上のファイルを作り、読み書きで開いた fd を返す。

- 普通のファイルと同じく、read・write・pread・ftruncate・mmap・fstat ができる
- 最後の fd を閉じると消える(名前がないので、ほかの誰も開けない。fd を子に渡したり、/proc/self/fd から開き直したりはできる)
- 共有メモリや、JIT のコードを置く場所、ファイルを作らずにプログラムを動かす(fexecve)のに使う
- flags は MFD_CLOEXEC、MFD_ALLOW_SEALING、MFD_NOEXEC_SEAL、MFD_EXEC。ほかは EINVAL。名前は 249 バイトまで(長すぎれば EINVAL)

中身は tmpfs のファイルと同じページの仕組み(p2-100)に置く(`tmpfs::anonymous_file`)。封印(F_ADD_SEALS)はまだない。

## 確かめたこと

- 互換テスト `memfd`:close-on-exec、読み書きで開いている、普通のファイルで空、書いて ftruncate で大きさ、mmap で中身が見える、pread、MFD_CLOEXEC なし、誤り 2 つ。Linux と同じ結果。直す前の Pi-OS は ENOSYS
- 両方の BSP の結合テスト、スナップショット
