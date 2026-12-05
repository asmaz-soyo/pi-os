<!-- cargo xtask docs で生成。手で編集しない -->
# トレースポイント

`echo <種類> > /proc/pios/trace` で選んで記録し、`cat /proc/pios/trace` で読む(`all` で全部、`off` で止める)。表の元は `kernel/src/trace.rs` の `TRACEPOINTS`。`trace` feature を外すと、どれも記録しない。

| 種類 | 出来事 | 行に出るもの | 置いた場所 |
| --- | --- | --- | --- |
| `syscall` | `syscall` | 名前(第 1 引数) = 戻り値、かかった時間 | `syscall::dispatch`(システムコールの入口) |
| `sched` | `switch` | 次のタスク | `sched::schedule` |
| `irq` | `irq` | 割り込みの番号 | `IrqTable::dispatch` |
| `fault` | `page_fault` | アドレス、時間 | `UserMemory::page_fault`(触ったら用意するページ) |
| `fault` | `cow_fault` | アドレス、時間 | `UserMemory::write_fault`(コピーオンライト) |
| `disk` | `disk_read` | セクタ、数、時間 | `CountingDevice`(ブロックキャッシュの下) |
| `disk` | `disk_write` | セクタ、数、時間 | `CountingDevice`(ブロックキャッシュの下) |
| `vfs` | `lookup` | パスの末尾 16 バイト、hit / miss / miss ENOENT、時間 | `Vfs::child`(名前を 1 つ探す) |
| `net` | `net_rx` | インターフェース、長さ、ARP / IPv4 / IPv6 と ICMP / TCP / UDP | `DevAdapter::receive`(smoltcp とデバイスの間) |
| `net` | `net_tx` | インターフェース、長さ、ARP / IPv4 / IPv6 と ICMP / TCP / UDP | `TxToken::consume`(smoltcp とデバイスの間) |
