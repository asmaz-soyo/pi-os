# フェーズ3-46 Node.js に ICU を入れる(Intl)

フェーズ2の宿題の最後。Node.js は最初 `--without-intl`(ICU なし)で作ったので、`Intl` も
`toLocaleString` の言語ごとの書き方も使えなかった。ICU(International Components for Unicode)は、
数や日付の書き方、文字列の並べ方、大文字・小文字の決まりを言語ごとに持つライブラリで、Node.js は
そのデータ(約 30MB)をバイナリに埋め込める(`--with-intl=full-icu`)。

カーネルは何も変えていない。ICU が使うのは普通のメモリとファイルだけで、データはバイナリの中に
あるので、ELF のデマンドページング(p3-43)で触ったページだけが読まれる。

## 確かめ方

node の結合テスト(`node_js_and_npm_run_from_the_disk`)に 3 つ足した。ICU なしの node では
`ReferenceError: Intl is not defined` で落ちる(Red)ことを確かめてから作り直した。

```
new Intl.NumberFormat("de-DE").format(1234567.891)            → 1.234.567,891
new Date(0).toLocaleDateString("ja-JP", {timeZone: "UTC"})     → 1970/1/1
new Intl.Collator("de").compare("ä", "z")                      → -1(ドイツ語では ä は a の仲間)
```

Pi-OS の上で `process.versions.icu` は 78.3、日付を `dateStyle: "full"` で書くと「1970年1月1日木曜日」。

## ビルドでつまずいたこと

手順は `user/third_party/node/build.sh` にまとめた。

1. **cargo がワークスペースを間違える**:ビルドの場所(`target/node-build`)が Pi-OS のリポジトリの中
   なので、Node の中の Rust のクレート(`deps/crates`)を cargo が Pi-OS のワークスペースの一部だと
   思って止まる。クレートの `Cargo.toml` に空の `[workspace]` を足して独立させた
2. **メモリが足りない**:6 並列だと V8 のコンパイラ部分で 1 ファイル 1GB を超え、8GB を使い切った。
   2 並列にした(8 コアで 8 時間ほど)
3. **Rust のクレートがホスト向けにできる**:ICU つきでは、V8 の Temporal(日付と時刻の新しい API)の
   ために `libnode_crates.a` をリンクする。Node の gyp は、クロスビルドでも cargo をホスト向け
   (x86_64)にしか動かさない(ターゲットを指定するのは Windows と macOS だけ)ので、aarch64 の node に
   x86_64 のライブラリをつなごうとして `incompatible with aarch64linux` で止まった。
   `patch-crates.py` で `crates.gyp` を直し、ターゲット側(`_toolset=="target"`)だけ
   `cargo rustc --target aarch64-unknown-linux-musl` で作ったライブラリをリンクする。ホストで動かす
   mksnapshot は今までどおりホスト向けのライブラリを使う。
   - gyp のファイルは Python の辞書として読まれるので、同じキー(`conditions`)を 2 つ書くと後のもので
     上書きされる。足すときは、もとのリストの中に入れる
   - `target_conditions`(遅く評価される条件)には `link_settings` を書けない
4. **大きさ**:デバッグ情報つきで 1.2GB。ホストの `strip` は aarch64 の ELF を読めないので、Rust の
   ツールチェーンにある `llvm-strip` で落として 99.7MB(ICU なしは 60MB)。ext2 の空きは 102MB から
   64MB になった

## 起動の速さ

`node -e 0` を 3 回続けて(QEMU virt、128MB):

| 回 | 時間 | sys | ディスクから読んだセクタ |
| --- | --- | --- | --- |
| 1 | 3.45 秒 | 3.88 秒 | 76338 |
| 2 | 5.88 秒 | 5.08 秒 | 179806 |
| 3 | 1.37 秒 | 0.61 秒 | 0 |

3 回目はディスクを読まず、ICU なし(2 回目で 1.76 秒)より速い。2 回目が 1 回目より遅いのは、
ページキャッシュの上限(RAM の 4 分の 1 = 32MB)の中で、先読み(16 ページ)したページが追い出されて
読み直されたから。100MB のバイナリと 128MB の RAM では、キャッシュの上限と先読みの幅の決め方が効く
(空きメモリがあるときは上限を超えてよい、などはまだしていない)。
