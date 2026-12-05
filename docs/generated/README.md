# 自動生成ドキュメント

このディレクトリのファイルは、コードから `cargo xtask docs` で生成する。手で編集しない。`cargo xtask ci` は、コードと食い違っていれば失敗する(`cargo xtask docs --check`)。

| ファイル | 中身 | 元 |
| --- | --- | --- |
| `syscalls.md` | 実装済みのシステムコール | `kernel/src/syscall/mod.rs` の `TABLE` |
| `bsp.md` | BSP の対応表(ドライバ、`Board` の定数と型と関数、アドレス) | 各 BSP の `Cargo.toml` と `src/main.rs` |
| `tracepoints.md` | トレースポイントの一覧 | `kernel/src/trace.rs` の `TRACEPOINTS` |
