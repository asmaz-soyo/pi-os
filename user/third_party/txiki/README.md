# txiki.js

計画書の項目8の残り:txiki.js(QuickJS + libuv の JavaScript の実行環境)を Pi-OS で動かす。

- 取ってくるもの:https://github.com/saghul/txiki.js のタグ `v26.11.0`(2026-11-01)と、そのサブモジュール
- 依存物まで含めると約 318MB(libwebsockets だけで 199MB)あるので、リポジトリには入れない。
  ビルドのときに `target/` の下へ取ってきて、次のコミットのハッシュと同じかを確かめてから使う
  (uv の sha256 と同じ考え方)

| 場所 | コミット |
| --- | --- |
| txiki.js(`v26.11.0`) | `5133e8a48d57d0634705915537247c8abcc4d6de` |
| deps/libuv | `dd9f081cc55a4d83e2a976848d074f28ee5f34eb` |
| deps/quickjs(quickjs-ng) | `7b5f588e0f9b643e2996f291bfc861abeaceddc2` |
| deps/mimalloc | `a5969c54000f44cd45968e830f6482592373cb0e` |
| deps/mbedtls | `068ff080b369adfac81509f9b57b2afabaf82dc5` |
| deps/libwebsockets | `ac23cae706b99bcc7ffff343cfac58efcdc6dbc1` |
| deps/wamr | `8c18e3f68b16c4bcaf05996b2636f6ed2b4cf629` |

ビルドには cmake が要る(`sudo apt install cmake`)。最初の版では、ホストの libffi を使えない FFI モジュール
(`BUILD_WITH_FFI=OFF`)と、WebAssembly(`BUILD_WITH_WASM=OFF`)を外す。
