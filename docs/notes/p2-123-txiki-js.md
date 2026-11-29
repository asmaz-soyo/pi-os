# フェーズ2-123 txiki.js(QuickJS + libuv)を Pi-OS で動かす

計画書の項目8の残り。txiki.js は、QuickJS(フェーズ1で動かした JavaScript のエンジン、の後継の quickjs-ng)に、libuv(Node.js と同じイベントループ)、libwebsockets と mbedtls(HTTP、WebSocket、TLS)、mimalloc(メモリの割り当て器)を組み合わせた、小さな JavaScript の実行環境。

## ビルド

- 取ってくるもの:タグ `v26.11.0` と、そのサブモジュール(`user/third_party/txiki/pins`)。依存物まで含めると約 318MB あるので、リポジトリには入れない。xtask が `target/txiki/src` に `git clone --recurse-submodules` で取ってきて、txiki.js とサブモジュールのコミットが pins と同じかを確かめる
- cmake と zig で、aarch64-linux-musl 向けに静的リンクでビルドする(`target/txiki/build/tjs`、5.5MB)。一度ビルドしたものは使い回す。ディスクを作るときに `/usr/bin/tjs` に入れる
- cmake のための設定:
  - zig をコンパイラとして呼ぶ小さなスクリプト(`zig cc -target aarch64-linux-musl`)と、ツールチェーンのファイル
  - `BUILD_WITH_FFI=OFF`(ホストの libffi はクロスビルドに使えない)、`BUILD_WITH_WASM=OFF`
  - `MI_NO_OPT_ARCH=ON`:mimalloc は aarch64 で `-march=armv8.1-a`(LSE のアトミック命令)を付けようとする。Pi 3B の cortex-a53 は ARMv8.0 なので、付けない
  - `-Wno-error=date-time`:zig は `__DATE__` を誤りにする(CPython のときと同じ)

## Pi-OS で動かすまでに直したこと

| つまずき | 直したこと |
| --- | --- |
| 起動してすぐ `assert(tjs__argv != NULL)` | mimalloc が 1GiB を `mmap` で取ろうとして ENOMEM。デマンドページング(p2-121) |
| `fetch` が NULL を読んで落ちる | libwebsockets が `/dev/urandom` を開けなかった(p2-122) |
| `[pi-os] unimplemented syscall 114` | `clock_getres` |

残る未実装は `io_uring_setup`(425)だけ。libuv は ENOSYS なら、epoll とスレッドのプールの古いやり方に戻る(Linux でも io_uring を止めているとこうなる)。

## 確かめたこと

- ホストの qemu-user で、`fetch("https://example.com")` まで動く(ビルドそのものの確かめ)
- Pi-OS の上で、`fetch("http://…")` と `fetch("https://…")` が 200
- QEMU の結合テスト(qemu-virt、ネットワークなし):`tjs run` で、ファイルの読み込み(libuv のスレッドのプール)、`crypto.getRandomValues`、`setTimeout`
- `target/txiki` を消した状態から、xtask が取ってきて、確かめて、ビルドして、ディスクに入れる(約 8 分)
