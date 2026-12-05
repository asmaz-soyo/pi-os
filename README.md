# Pi-OS

Raspberry Pi 3B 向けの、Rust 製の学習用カーネル。OS を作りながら OS の仕組みを学ぶためのプロジェクトで、作る過程(1ステップ = 1コミット)と中身(学習ノート)を後から追えるようにしている。

- 計画:[docs/plan.md](docs/plan.md)
- 構造:[docs/architecture.md](docs/architecture.md)
- 進み具合:[docs/milestones/](docs/milestones/README.md)
- 学習ノート:[docs/notes/](docs/notes/)
- 設計判断:[docs/adr/](docs/adr/)
- 実装済みのシステムコール:[docs/generated/syscalls.md](docs/generated/syscalls.md)

## 今できること(QEMU)

```
$ cargo xtask run
Pi-OS booting on qemu-virt
Hello from Pi-OS
timer: 10 ticks at 100 Hz
Hello from user space!
init: /bin/hello exited with status 0
Hello from musl! argc=1 argv[0]=/bin/hello_musl
Welcome to Pi-OS!
malloc ok
init: /bin/hello_musl exited with status 0
Hello from JS
init: /bin/qjs exited with status 0
pi-os:/$ hello
Hello from user space!
pi-os:/$ qjs
QuickJS - Type "\h" for help
qjs > 1+2
3
qjs > ^D
pi-os:/$ exit
init: /bin/sh exited with status 0
```

起動の最後に小さなシェル(`/bin/sh`)が動く。`/bin` のプログラムを名前で動かせる(`qjs` で JS の REPL)。組み込みコマンドは `cd`、`pwd`、`exit`。`exit` か `^D` でシェルを終えるとカーネルも終わる。QEMU 自体を止めるには `Ctrl-A` に続けて `x`。

フェーズ1のゴール(自作 OS 上で `qjs hello.js` が「Hello from JS」を出す)は、QEMU で達成した。

フェーズ2(計画の最終目標の Node.js と npm まで)で、ほかにもこんなことができるようになった(QEMU virt。くわしくは `docs/notes/p2-*.md`):

| 見られるもの | 試し方 |
| --- | --- |
| BusyBox のシェルとコマンド、MicroPython、CPython | `busybox sh`、`micropython`、`python3` |
| ネットワーク(DHCP、DNS) | `resolve example.com`、`cat /etc/resolv.conf` |
| 2 つの TCP(smoltcp と自作)を比べる | `tcpbulk 7000 262144 0` と `tcpbulk 7000 262144 253`、`cat /proc/pios/tcp` |
| 割り込みの回数 | `cat /proc/interrupts` |
| システムコールごとの回数と時間(`strace -c` のような表) | `echo > /proc/pios/syscalls` で数え直し、動かしてから `cat /proc/pios/syscalls` |
| CPU 時間(ユーザーとカーネル、子の分も) | `time python3 -c 'print(1)'` |
| ページフォールトとディスクの読み書きの回数と時間 | `echo > /proc/pios/counters` で数え直し、動かしてから `cat /proc/pios/counters` |
| イベントトレース(システムコール、切り替え、割り込み、フォールト、ディスク、VFS の名前探し、リンク層のフレーム) | `echo syscall disk > /proc/pios/trace` で始め、`echo off > /proc/pios/trace` で止めて `cat /proc/pios/trace` |
| 眠っているか(待ち行列) | `cat /proc/<番号>/status` の `State` |
| スレッド(pthread、Rust) | `threads`、`rthreads` |
| シグナル | `signals`、`sigwait`、`sleep 30 & kill $!`、`sleep 1 & wait $!` |
| uv(PyPI からのインストール、uv が配る Python) | `uv init`、`uv add`、`uv run python`(`docs/notes/p2-89` から) |
| txiki.js(QuickJS + libuv) | `tjs`(`cargo xtask` が取ってきてビルドする。`docs/notes/p2-123-txiki.md`) |
| Node.js と npm | `node`、`npm init`、`npm install`(Node.js は手でビルドして `target/node/` に置く。`user/third_party/node/README.md`、`docs/notes/p2-126-npm.md`) |

## 必要なもの

- Ubuntu、`qemu-system-arm`(`qemu-system-aarch64`)、`qemu-user`(互換テストの `qemu-aarch64`)、`gdb-multiarch`、`dosfstools`(FAT32 のイメージを作る `mkfs.fat`)、`cmake`(txiki.js のビルド)
- rustup(`rust-toolchain.toml` の nightly とターゲットが自動で入る)
- zig 0.17(ユーザープログラムと QuickJS を aarch64-linux-musl の静的リンクでビルドする)

```bash
sudo apt-get install -y qemu-system-arm qemu-user gdb-multiarch dosfstools cmake
```

QuickJS のソースは `user/third_party/quickjs/`(MIT ライセンス)にある。

## 使い方

```bash
cargo xtask run                    # QEMU virt で起動
cargo xtask run --bsp raspi3       # QEMU raspi3b で起動
cargo xtask run --trace syscall    # システムコールを表示しながら起動
cargo xtask run --gdb              # GDB を待って起動(最初の命令の前で止まる)
cargo xtask gdb boot               # 別の端末で:起動を 1 命令ずつ追う(syscall:システムコールを見張る)
cargo xtask test                   # ホストの単体テスト
cargo xtask test --bsp qemu-virt   # QEMU の中で動くカーネル内テスト
cargo xtask test --snapshot        # UART 出力のスナップショット
cargo xtask docs                   # 自動生成のドキュメントを更新
cargo xtask ci                     # 上のすべて(push の前に必ず通す)
cargo xtask disk-get /a target/a   # QEMU virt のディスクのルートからファイルを取り出す
```

乱数はハードウェア(virtio-rng、BCM2835 の RNG)を種にした ChaCha20(`/dev/hwrng` で生のバイトも読める。`docs/notes/p3-34-hwrng.md`)。`busybox reboot -f` / `poweroff -f` で再起動・電源断できる(`docs/notes/p3-32-reboot.md`)。動いている間に mount / umount できる(tmpfs、ext2/ext3、vfat。`docs/notes/p3-31-mount.md`)。svcman の GPIO のトリガーはエッジを選べる(`edge = "falling"`、`docs/notes/p3-30-gpio-edge.md`)。時計は `date -s` で合わせられる(clock_settime / settimeofday、`docs/notes/p3-29-settime.md`)。IPv6 も使える(AF_INET6、`::1`、eth0 は SLAAC で `fec0::` のアドレスをもらう。AF_INET6 のソケットは IPv4 も扱えるデュアルスタック。`docs/notes/p3-28-ipv6.md`)。TCP は smoltcp と自作(`kernel/src/net/tcp/`)の 2 つがあり、Pi-OS の中で `echo own > /proc/sys/net/pios/tcp` とすると、そのあとに作る TCP のソケットが自作の TCP を使う(`echo smoltcp > ...` で戻す。ADR-0008)。自作の TCP の接続の一覧は `cat /proc/pios/tcp`、速さは `tcpbulk 7000 262144 253`(253 = 自作、0 = 既定)で見られる。

パケットを見るには、Pi-OS の中で `cp /proc/pios/net/eth0.pcap /eth0.pcap` としてから終わり、`cargo xtask disk-get /eth0.pcap target/eth0.pcap` で取り出して Wireshark か `tcpdump -nr` で開く(`docs/notes/p2-68-pcap.md`)。

ビルドするときに機能を選べる(Cargo の feature。既定ではすべて入る):`net`(TCP/IP。smoltcp、自作の TCP、virtio-net。AF_UNIX はいつも入る)、`fat32`(`/boot`)、`trace`(`/proc/pios/trace`)。`cargo build -p bsp-qemu-virt --target aarch64-unknown-none --no-default-features --features net` のように選ぶ。全部外したカーネルが起動して JS を動かせることは、スナップショット `qemu-virt-minimal` で確かめている(`docs/notes/p3-25-cargo-features.md`)。

実機用のイメージは `cargo xtask build` で `target/hw/kernel8.img` にできる(セミホスティングを外したビルド。終わると「system halted」と出して止まる)。
