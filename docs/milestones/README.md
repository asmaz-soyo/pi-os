# マイルストーン

| マイルストーン | 状態 | タグ |
| --- | --- | --- |
| [M0 開発基盤](m0-foundation.md) | 完了 | `m0-foundation` |
| [M1 起動とUART](m1-uart.md) | 完了(実機確認は未) | `m1-uart` |
| [M2 例外と割り込み](m2-irq.md) | 完了(ブートローダは後回し) | `m2-irq` |
| [M3 メモリ管理](m3-mm.md) | 完了 | `m3-mm` |
| [M4 ユーザープロセス](m4-user.md) | 完了 | `m4-user` |
| [M5 最小のLinux互換+initramfs](m5-linux.md) | 完了(互換テストは未) | `m5-linux` |
| [M6 QuickJS](m6-qjs.md) | 完了(実機確認は未) | `m6-qjs` |

## フェーズ2

| 項目 | 状態 | タグ |
| --- | --- | --- |
| 権限の入れ物(ADR-0005) | 完了 | — |
| 実機用イメージの終わり方 | 完了 | — |
| UART 入力、TTY、JS の REPL | 完了 | `p2-repl` |
| スケジューラ、fork、シェル、シバン | 完了 | `p2-shell` |
| BusyBox(ash とコマンド)、パイプ | 完了 | `p2-busybox` |
| システムコールの互換テスト(qemu-aarch64 と比べる) | 完了 | `p2-compat` |
| tmpfs、timerfd、epoll、サービスマネージャ | 完了 | `p2-services` |
| サービスマネージャを Rust で(依存クレートなし) | 完了 | `p2-rust-svcman` |
| MicroPython(unix ポート) | 完了 | `p2-micropython` |
| 動的リンク(ld-musl) | 完了 | `p2-dynamic` |
| CPython 3.15(QEMU virt のディスクから) | 完了 | `p2-cpython` |
| VFS の作り込み:rename、dirfd、シンボリックリンク、chmod/chown、時刻、ハードリンク | 完了 | `p2-vfs` |
| VFS の続き:umask、スティッキー、setgid、パスのたどり方、dentry キャッシュ、ブロックキャッシュ(write-back)、sync | 完了 | `p2-vfs2` |
| ext3 のジャーナル(JBD2:リプレイ、トランザクション、電源断のテスト)、negative dentry、後ろでの書き出し | 完了 | `p2-journal` |
| GPIO 割り込みの fd、リアルタイム優先度、ジッタ計測 | 完了 | `p2-realtime` |
| ブロック層(virtio-blk、MBR)、ext2 の読み書き、procfs | 完了 | `p2-ext2` |
| FAT32 の読み込み(`/boot`) | 完了 | `p2-fat32` |
| ルート(`/`)を ext2 に(QEMU virt。ディスクのない実機は initramfs) | 完了 | `p2-rootfs` |
| ネットワーク:AF_UNIX、virtio-net と smoltcp(ADR-0006)、複数のインターフェース、DHCP、DNS(musl)、pcap、受信の割り込み | 完了 | (未) |
| カーネルのプリエンプション(ADR-0007) | 完了 | (未) |
| 自作の TCP(smoltcp の横に置き、ソケットごとに選ぶ。ADR-0008) | 完了 | (未) |
| virtio-mmio の共通化 | 完了 | (未) |
| 待ち行列(眠って待つ。パイプ、ソケット、poll / epoll、wait4、端末の受信割り込み) | 完了(raspi3 の端末は 10ms ごとの確認、virtio-blk はポーリングのまま) | (未) |
| スレッドと futex(musl の pthread、Rust の std::thread。ADR-0009) | 完了(CLONE_FS はまだ) | (未) |
| シグナル(ハンドラ、sigaltstack、EINTR、SA_RESTART、sigsuspend、SIGPIPE) | 完了 | (未) |
| OS 上の uv(venv、init、run、add、PyPI からの pip install、uv が配る Python の install と実行。そのための madvise、/proc/self/exe、eventfd、rlimit、flock、本物の vfork、statx、openat2、O_NONBLOCK、SEQPACKET、コピーオンライトの fork、プロセスグループ、copy_file_range、pidfd、memfd、epoll のエッジトリガ、例外の同期のシグナル、AT_HWCAP、複数セクタの I/O、group commit。ADR-0011、ADR-0012) | 完了 | `p2-uv` |
| txiki.js(QuickJS + libuv。そのためのデマンドページング、/dev/urandom、clock_getres、CLONE_FS、alarm、/proc/self) | 完了 | `p2-txiki` |
| Node.js と OS 上の npm(フェーズ2の最終目標。そのための mremap、EL0 のキャッシュ操作、Linux と同じ初めのスタック、/usr/bin/env、capget、sched_getparam、getgroups、getrusage、読みながら消せる getdents64) | 完了 | `p2-node` |
| 観察と計測(フェーズ3-1):システムコールの表、CPU 時間(user/sys、子の分、`time`)、ページフォールトとディスクの数(`/proc/pios/counters`)、イベントトレース(`/proc/pios/trace`)。`npm install` の14分を分解し、ノンブロッキングの TCP の読み込みを直して16秒に | 完了 | `p3-observe` |
| マルチコア(フェーズ3-2):4コアの起動、コアごとのデータ(ロックの数、割り込みの深さ、タイマ、`/proc/interrupts` の列)、共有の実行待ちの列とコアごとのアイドルタスク、コア間割り込み。4 スレッドで 4.0 コアが同時に動く。見つかった競合(フォールトのやり直し、mmap の場所)を直した | 完了 | `p3-smp` |
| QEMU でできることの残り(フェーズ3 の「並行してやること」ほか):共有のマップ、PROT_NONE、setuid とシグナルの権限、デバイスツリー、ジョブ制御と制御端末、pty、VFS とリンク層のトレースポイント、Cargo の feature、BSP とトレースポイントの表の自動生成、IPv6、clock_settime、GPIO のエッジ、mount / umount、reboot、GDB のスクリプト、ハードウェアの乱数、sched_setaffinity、POSIX タイマ、inotify、brk のロック、MSG_PEEK、ノンブロッキングの connect、ページキャッシュ、ELF のデマンドページング、mdBook(p3-11〜p3-44) | 完了(ICU は未:Node.js の作り直しが要る) | `p3-qemu` |
