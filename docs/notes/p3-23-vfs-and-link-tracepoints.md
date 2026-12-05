# フェーズ3-23 VFS とリンク層のトレースポイント

計画書のトレースポイントは「システムコールの出入り、コンテキストスイッチ、割り込み、VFS、リンク層」。p3-05 で前の 3 つ(とフォールト、ディスク)を `/proc/pios/trace` に入れた。残りの 2 つを足した。

```text
$ echo vfs net > /proc/pios/trace
$ cat /etc/nope-pios; cat /etc/nope-pios; echo x | busybox nc 127.0.0.1 1
$ echo off > /proc/pios/trace; grep "nope\|net_" /proc/pios/trace
3.493593 10 lookup /etc/nope-pios miss ENOENT (1492us)   ← 1 度目はディスクの ext2 に聞く
3.524528 11 lookup /etc/nope-pios hit                    ← 2 度目は dentry キャッシュ(「無い」も覚える)
3.576081 13 net_tx if0 52 bytes ipv4/tcp                  ← SYN
3.576760 13 net_rx if0 52 bytes ipv4/tcp                  ← 同じ SYN が届く(ループバックなので自分に戻る)
3.582396 13 net_tx if0 40 bytes ipv4/tcp                  ← RST(だれも待っていないポート)
3.582548 13 net_rx if0 40 bytes ipv4/tcp
```

## vfs:名前を 1 つ探すたび

置いたのは `Vfs::child`(パスを `/` で区切ったうちの 1 つの名前を探す関数)。open も stat も exec も、みなここを通る。

- **hit**:dentry キャッシュにあった。ファイルシステムに聞かない
- **miss (時間)**:ファイルシステムに聞いた。ext2 ならディレクトリのブロックを読む。かかった時間も残す
- **miss ENOENT**:聞いたが無かった。「無い」こともキャッシュに覚えるので、次は hit になる(シェルが PATH を順に探すときに効く)

1 つの記録は数 3 つ(a, b, c)の決まった大きさなので、パスは **末尾の 16 バイト** を b と c に詰める(リングバッファの大きさは変えない)。長いパスは先頭を `…` にする。末尾を残すのは、ファイルの名前のほうが知りたいことだから。

## net:リンク層のフレーム

置いたのは `DevAdapter`(smoltcp とデバイスの間。pcap の記録と同じ所)。インターフェースの番号(0 がループバック、1 から eth0 など)、長さ、中身の種類を残す。種類はフレームの頭を少しだけ読んで決める:Ethernet なら EtherType(ARP / IPv4 / IPv6)、IP なら次のプロトコル(ICMP / TCP / UDP)。中身まで見たいときは、同じフレームが pcap(`/proc/pios/net/<if>.pcap`)にある。

## 確かめたこと

- ホストのテスト:パスの詰め方と `…`(文字の途中で切れても壊れない)、hit / miss / miss ENOENT の行、フレームの種類(Ethernet の TCP、ARP、IP のリンクの ICMP)、`vfs net` の単語
- 結合テスト(両方の BSP):同じ無いファイルを 2 度開くと miss ENOENT のあとに hit、ループバックで閉じたポートにつなぐと TCP のフレームが行き来し、選んでいない syscall は出ない
