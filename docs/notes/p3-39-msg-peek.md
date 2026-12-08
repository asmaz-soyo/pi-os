# フェーズ3-39 MSG_PEEK(読んでも消さない)

3-6(npm install の分解)で残した宿題。`recv(fd, buf, n, MSG_PEEK)` は、受け取ったデータを写すが、ソケットから消さない。次の `recv` で同じデータがもう一度読める。プロトコルの最初の数バイトを見て処理を振り分けるサーバー(TLS か平文か、など)や、届いたデータグラムの大きさを先に知りたいときに使う。

```text
$ peek
tcp: peek 3 -> 3 "hel", peek all -> 5, read -> 5 "hello", then peek -> -1 EAGAIN
udp: peek -> 8 from the sender yes
udp: peek 3 -> 3 "dat", peek all -> 8, read -> 8 "datagram", then peek -> -1 EAGAIN
unix stream: peek 3 -> 3 "str", peek all -> 6, read -> 6 "stream", then peek -> -1 EAGAIN
seqpacket: peek 3 -> 3 "fir", peek all -> 5, read -> 5 "first", then peek -> 6 ?
seqpacket: peek 3 -> 3 "sec", peek all -> 6, read -> 6 "second", then peek -> -1 EAGAIN
```

(互換テストで Linux と同じ出力。4 行目の `?` は、2 つ目のメッセージが残っているので覗けたということ。Linux も同じ。)

## 作り

ソケットのトレイトに `peek_from` を足し(既定は EOPNOTSUPP)、recvfrom と recvmsg は MSG_PEEK のときにそれを呼ぶ。中身は、どのソケットも「受け取る処理に、消すかどうかの印を足す」だけ。

| ソケット | 受け取りのバッファ | 覗き方 |
| --- | --- | --- |
| TCP(smoltcp) | smoltcp のリングバッファ | `peek_slice`(`recv_slice` の消さない版) |
| TCP(自作) | `Conn::recv_buf`(VecDeque) | `Conn::peek`:写すだけ。ウィンドウも開けない |
| UDP | smoltcp のデータグラムの列 | `peek`(送り元のアドレスも返る) |
| AF_UNIX ストリーム | パイプ(`ReadEnd`) | `ReadEnd::receive(.., peek)`:`drain` しない |
| AF_UNIX SEQPACKET | メッセージの列 | 先頭を写して、列から外さない |

データがなければ、ふつうの受け取りと同じく待つ(MSG_DONTWAIT かノンブロッキングなら EAGAIN)。

## 確かめたこと

- ホスト:AF_UNIX のストリームと SEQPACKET で、覗いたあとも同じものが読める
- 互換テスト `peek`:Linux と同じ出力
- 結合テスト(両方の BSP):`/bin/peek` を smoltcp の TCP と自作の TCP(`/proc/sys/net/pios/tcp` を切り替えて)で
