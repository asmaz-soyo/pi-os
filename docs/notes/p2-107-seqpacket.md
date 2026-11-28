# フェーズ2-107 AF_UNIX の SOCK_SEQPACKET(socketpair)と、ストリームの非ブロッキング

## 何が起きていたか

`uv run <コマンド>` で、ないコマンドを動かすと、Linux なら「No such file or directory」のところが:

```
error: Failed to spawn: nonexist
  cause: Socket type not supported (os error 94)
```

システムコールのトレースで見ると:

```
socketpair(0x1, 0x80005, 0x0) = -94 (ESOCKTNOSUPPORT)
```

`AF_UNIX`、`SOCK_SEQPACKET | SOCK_CLOEXEC`。Rust の std(`library/std/src/sys/process/unix/unix.rs` の `spawn`)は、posix_spawn を使えないとき fork + exec で子を作り、exec に失敗した errno を親に返す道として、この socketpair を使う:

```
子:exec に失敗 → [errno(4 バイト、ビッグエンディアン)] + "NOEX" の 8 バイトを書いて _exit
親:読んで 0 なら成功(exec で CLOEXEC の端が閉じた)、8 バイトなら失敗の errno
```

パイプでも同じことができるが、Linux 版の std は SEQPACKET を使う(pidfd を受け取るときに、fd を渡せるソケットが要るため)。

## SOCK_SEQPACKET

| | STREAM | SEQPACKET | DGRAM |
| --- | --- | --- | --- |
| つながり | ある | ある | ない |
| 区切り | ない(バイトの流れ) | 保つ | 保つ |
| 相手が閉じたら | 読むと 0 | 読むと 0 | — |

- 1 回の send が 1 つのメッセージ。recv は 1 つだけ読み、バッファに入りきらない分は捨てる
- 空のメッセージも 1 つ(読むと 0。終わりと同じに見える)

### 作り

向きごとにメッセージの列(`Packets`:`VecDeque<Vec<u8>>`、溜められるのは 64KiB まで)を持ち、socketpair の両端が互い違いに持つ。

```
端 A  tx ──(Packets 1)──> rx  端 B
      rx <──(Packets 2)── tx
```

- 端が捨てられる:自分の tx の書く側を閉じる(相手は読むと 0)、自分の rx の読む側を閉じる(相手は書くと EPIPE、SIGPIPE も)
- 非ブロッキング(O_NONBLOCK、MSG_DONTWAIT):空なら EAGAIN、いっぱいなら EAGAIN
- 64KiB より大きなメッセージは EMSGSIZE
- bind・listen・accept・connect はしない(socketpair でつながった 1 組なので)。名前でつなぐ SEQPACKET(`socket(AF_UNIX, SOCK_SEQPACKET)`)は、まだ ESOCKTNOSUPPORT

## ついでに:AF_UNIX のストリームも非ブロッキングに

調べると、AF_UNIX のストリームは `SOCK_NONBLOCK` でも待っていた(中のパイプの `read` をそのまま呼んでいた)。p2-104 で作った `read_with` / `write_with` に、開いたファイルの非ブロッキングの印を渡すようにした。`send`・`recv` の `MSG_DONTWAIT` も効く。

## 確かめたこと

- 互換テスト `seqpacket`:区切り、入りきらない分を捨てる、空のメッセージ、MSG_DONTWAIT と O_NONBLOCK の EAGAIN、Rust の std と同じ「子が exec に失敗したら 8 バイト」、閉じたあとの 0 と EPIPE、ストリームの SOCK_NONBLOCK。Linux と同じ結果。直す前は socketpair が ESOCKTNOSUPPORT だった
- 両方の BSP の結合テスト

## uv で試すと

errno 94 は消え、次は fork の `ENOMEM` になった:

```
error: Failed to spawn: nonexist
  cause: Out of memory (os error 12)
```

`uv run` は子の環境の PATH を変える(`.venv/bin` を前に足す)。そのとき Rust の std は posix_spawn(中は vfork)を使えず、fork + exec に戻る。Pi-OS の fork は親のメモリを全部写すので、uv(数十 MB)を写すと 128MB では足りない。Linux はコピーオンライト(書かれたページだけ、あとで写す)。
