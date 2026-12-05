# フェーズ3-25 Cargo の feature:net・fat32・trace を選ぶ

計画書の「Cargo の feature:`net`・`fat32`・`trace` などをビルド時に選ぶ」。小さいカーネルが欲しいときのためだけではない。**外せる** ことは、その機能がほかの部分とどこでつながっているかが、はっきりしている証拠になる。ポート&アダプターの境目が守られているかを、コンパイラに確かめさせる道具でもある。

## 3 つの feature

| feature | 中身 | 外すと |
| --- | --- | --- |
| `net` | TCP/IP:smoltcp、自作の TCP、ループバックと eth0、pcap、virtio-net のドライバ | `socket(AF_INET)` は EAFNOSUPPORT。`/proc/pios/net`・`tcp`・`resolv.conf`・`/proc/sys/net` がなくなる。AF_UNIX(ローカルのソケット)は残る |
| `fat32` | FAT32 のファイルシステム | ディスクの FAT32 のパーティションをマウントしない(`/boot` がない) |
| `trace` | イベントトレースのリングバッファ(112KB)と `/proc/pios/trace` | 記録の呼び出しは何もしない。`enabled()` がいつも false になるので、呼び出しごとコンパイラが消す |

既定はすべて入り(`default = ["net", "fat32", "trace"]`)、ふだんのビルドは今までと同じ。

## 受け渡し

feature は kernel にあり、boot と BSP は受け渡すだけ。

```text
bsp-qemu-virt / bsp-raspi3   default = ["full"(raspi3 は "semihosting" も)]、full = ["net", "fat32", "trace"]
  └ boot                      net = ["kernel/net", "dep:virtio-net"]、fat32、trace
      └ kernel                net = ["dep:smoltcp"]、fat32、trace
```

途中のクレートが `kernel = { path = ... }` と書くと、kernel の既定の feature が勝手に入ってしまう(Cargo は feature を足し算で合わせる)。そこで boot と BSP は `default-features = false` で依存し、上から渡されたものだけを有効にする。

実機用のイメージ(`target/hw/kernel8.img`)は `--no-default-features` でセミホスティングを外していた。そのままでは 3 つも外れるので、`--no-default-features --features full` にした。

## 切り分け方

- **モジュールごと外す**:`net` の中の `inet`・`stack`・`tcp`・`dev`・`loopback`・`capture`、`fs::fat32`。boot のネットワークの起動(カードの登録、eth0 をつなぐ、poll のスレッド、受信の割り込み)は `boot/src/net.rs` に集めて、モジュールごと外した
- **登録の表**:プロトコルファミリーの表(`BUILTIN`)に AF_INET を入れない。socket は表を引くだけなので、ほかは何も変えずに EAFNOSUPPORT になる
- **match の腕**:procfs のファイルは、`match` の腕に `#[cfg(feature = "net")]` を付けて外す。一覧(readdir)は `cfg!` で足すかを決める
- **呼び出しはそのまま**:トレースの記録は、VFS やスケジューラなどあちこちにある。そこは変えず、記録の関数の中身だけを空にした

## 確かめたこと

- ホストのテストを、feature なし(`cargo test -p kernel --lib --no-default-features`)でも流す。TCP/IP のテスト(`tests_inet`、`tests_udp`、`tests_eth`)と、procfs の net と trace のテストは外れる。socketpair(AF_INET) は、net があれば EOPNOTSUPP、なければ EAFNOSUPPORT(ファミリーそのものがない)
- スナップショット `qemu-virt-minimal`:3 つとも外したカーネル(`target/minimal` にビルドして、ふだんのキャッシュと混ぜない)が起動して JS を動かす。起動のときに virtio-net と fat32 の行が出ず、`nc` は「Address family not supported」、`/boot` と `/proc/pios/trace` はない
- `cargo xtask ci` に、上の 2 つが入った。clippy は kernel、boot、両方の BSP を feature あり・なしの両方で通した
