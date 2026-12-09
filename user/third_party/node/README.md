# Node.js

計画書の項目9(最終目標):Node.js と、OS の上の npm。

- 取ってくるもの:https://nodejs.org/dist/v26.13.1/node-v26.13.1.tar.xz(LTS "Lithium"、2026-11-10)
- sha256:`a7f6204ff63b6a2cd274d48903285abb86ed53a99070e532d4c2fd787457d9e6`(同じ場所の SHASUMS256.txt と一致すること)
- 63MB(展開すると 762MB)あるので、リポジトリには入れない。ビルドのときに取ってきて、sha256 を確かめてから使う

## クロスビルド(aarch64-linux-musl)

```
CC / CXX / AR           = zig cc / zig c++ / zig ar(-target aarch64-linux-musl)
CC_host / CXX_host      = gcc / g++(V8 の mksnapshot や torque など、ビルドの途中でホストで動かす道具)
./configure --dest-cpu=arm64 --dest-os=linux --cross-compiling --fully-static \
            --with-intl=full-icu --without-node-snapshot --without-node-code-cache --without-inspector
```

- `--without-node-snapshot` / `--without-node-code-cache`:起動のスナップショットは、できた node を動かして作る。
  クロスビルドではホストで動かせないので、作らない(起動が少し遅くなるだけ)
- `--with-intl=full-icu`:ICU(国際化。`Intl`、`toLocaleString`)を全部の言語のデータつきで入れる(p3-46)。
  最初の版は `--without-intl` だった(`INTL=none` で作れる)
- 手順は `user/third_party/node/build.sh` にまとめた(取ってくる、sha256、zig の包み、crates.gyp の直し、
  configure、make、strip)。8 コアの PC で 2 並列だと 8 時間ほど。6 並列はメモリ 8GB では足りない
- `--without-inspector`:デバッガのつなぎ口を外す
