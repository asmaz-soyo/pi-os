# フェーズ2-95 eventfd:数え 1 つだけのファイル

## なぜ必要か

uv は非同期の実行環境 tokio の上で動く。tokio(の下の mio)は、epoll で待っているスレッドを別のスレッドから起こすのに eventfd を使う。Pi-OS には `eventfd2` がなかったので、uv は tokio を作るところで `ENOSYS` になって止まっていた(p2-94)。

## eventfd の約束(Linux と同じ)

```
eventfd2(initval, flags) → fd      数え = initval
write(fd, &n, 8)                    数え += n(足すと u64::MAX - 1 を超えるなら待つ)
read(fd, &v, 8)                     v = 数え、数え = 0(数えが 0 なら待つ)
                                    EFD_SEMAPHORE なら v = 1、数え -= 1
poll / epoll                        数え > 0 なら読める
```

- `EFD_NONBLOCK`:待つ代わりに `EAGAIN`
- `EFD_CLOEXEC`:execve で閉じる
- 8 バイトより短いバッファは `EINVAL`。`u64::MAX` は書けない(`EINVAL`)
- ほかのフラグは `EINVAL`

## 作り

`fs::eventfd::EventFd` は、数え(`SpinLock<u64>`)と、待ち行列 1 つを持つ。

- 読む側は「数えが 0 でなくなる」のを、書く側は「足せるだけの空きができる」のを、同じ待ち行列で待つ(`wait_event_intr`。シグナルで EINTR になる)
- 書いたら(読む側のため)、読んだら(あふれて待つ書く側のため)待ち行列を起こす。どの待ち行列を起こしても poll / epoll の待ち(`POLL_WQ`)も起きるので、epoll で待つスレッドも目を覚まして `poll_readable` を見直す
- 非ブロッキングかどうかは、作るときのフラグを eventfd が自分で持つ。`fcntl(F_SETFL, O_NONBLOCK)` は、Pi-OS ではまだどのファイルにも効かない(受け付けるだけ)。tokio はパイプなどをこれで非ブロッキングにするので、あとで扱う

## 確かめたこと

- ホストのテスト:足して全部を読む、セマフォ、非ブロッキングの EAGAIN(読む・あふれる書き込み)、短いバッファ・`u64::MAX`・知らないフラグ、poll で読めるか、CLOEXEC
- 互換テスト `eventfd`:上に加えて、別のスレッドが 50ms 後に書くまで read が待つこと、epoll で待って EPOLLIN が届くこと。Linux と同じ結果

## uv で試すと

`uv cache dir` が動くようになった(`/tmp/home/.cache/uv`)。`/proc/pios/unimplemented` に出た、次に足りないもの:

| 番号 | システムコール | 使うところ |
| --- | --- | --- |
| 261 | `prlimit64` | 開けるファイルの数の上限(`RLIMIT_NOFILE`)を調べて上げる |
| 163 | `getrlimit` | 同じく上限を調べる |
| 32 | `flock` | キャッシュのロック |

`uv python list` と `uv init` は、別の理由で止まる:`Could not detect either glibc version nor musl libc version`。uv は、ふつうのプログラム(`/bin/sh` など)の ELF に書かれた動的リンカ(PT_INTERP)から libc を見分けるらしい。Pi-OS の `/bin/sh` は静的リンクなので、見つからないのかもしれない。あとで調べる。
