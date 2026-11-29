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
            --without-intl --without-node-snapshot --without-node-code-cache --without-inspector
```

- `--without-node-snapshot` / `--without-node-code-cache`:起動のスナップショットは、できた node を動かして作る。
  クロスビルドではホストで動かせないので、作らない(起動が少し遅くなるだけ)
- `--without-intl`:ICU(国際化)を外して、ビルドの時間と大きさを減らす(最初の版)
- `--without-inspector`:デバッガのつなぎ口を外す
