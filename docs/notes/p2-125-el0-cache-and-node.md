# フェーズ2-125 EL0 からのキャッシュの操作と、Node.js

## Node.js をビルドする

計画書の項目9。Node.js v26.13.1(LTS)のソース(`user/third_party/node/README.md` に版と sha256)を、aarch64-linux-musl 向けにクロスビルドした。

- ターゲット向けは zig(`cc` / `c++` -target aarch64-linux-musl)、ビルドの途中でホストで動かす道具(V8 の torque、mksnapshot など)はホストの gcc / g++
- `--fully-static --without-intl --without-node-snapshot --without-node-code-cache --without-inspector`(起動のスナップショットは、できた node を動かして作るので、クロスビルドでは作らない)
- つまずき:configure は、OpenSSL のヘッダを標準入力(`-`)で前処理して版を調べる。zig は言語の指定(`-x c`)のない標準入力を、ターゲットの musl ではなくホストの `/usr/include` で前処理するので失敗し、OpenSSL の版が 0 になって ENGINE の条件がずれた。zig の包みのスクリプトで、`-` のときに `-x c` を付けた
- 8 コアで約 4 時間(メモリ 7GB なので 4 並列)。ストリップして 60MB。ホストの qemu-user で `node -e` と crypto が動く

xtask は、`target/node/node` があればディスクの `/usr/bin/node` に入れる(毎回のビルドはしない)。

## EL0 からのキャッシュの操作(SCTLR_EL1)

`mremap`(p2-124)を直すと、Node.js は次で落ちた:

```
[pi-os] user fault: system register access trapped at pc 0x490d1ac
  490d1ac: mrs x8, CTR_EL0
```

V8 は JIT で作った機械語を動かす前に、データのキャッシュを書き戻し(`DC CVAU`)、命令のキャッシュを捨てる(`IC IVAU`)。その単位を知るのに `CTR_EL0` を読む。AArch64 では、EL0 がこれらに触れてよいかを EL1 が `SCTLR_EL1` で決める。Linux は次を立てる:

| ビット | 名前 | EL0 に許すこと |
| --- | --- | --- |
| 14 | DZE | `DC ZVA`(キャッシュの行を 0 で埋める。musl の `memset` も使う) |
| 15 | UCT | `CTR_EL0` を読む |
| 26 | UCI | `DC CVAU`、`DC CIVAC`、`IC IVAU` |

Pi-OS はどれも立てていなかった(CNTVCT のとき:p2-99 と同じ形)。MMU を有効にする所で立てた。

## 確かめたこと

- 互換テスト `jitcache`:`CTR_EL0` を読める、`DC ZVA` が許されている、メモリに `mov w0, #42; ret` を書いて `__builtin___clear_cache` して実行すると 42、書き換えて 103、`DC ZVA` で 1 ブロックが 0。Linux と同じ結果。直す前の Pi-OS は、最初の `mrs CTR_EL0` で SIGILL
- 両方の BSP の結合テスト、スナップショット
- Pi-OS の上の Node.js:

```
$ node -e 'console.log("Hello from Node.js", process.version, process.arch)'
Hello from Node.js v26.13.1 arm64
```

## 残っていること

- 未実装:`capget`(90)、`sched_getparam`(121。abseil の mutex が警告を出す)、`io_uring_setup`(425)
- npm
