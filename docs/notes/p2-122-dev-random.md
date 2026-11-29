# フェーズ2-122 /dev/urandom、/dev/random、/dev/zero

## 何が起きていたか

デマンドページング(p2-121)で txiki.js は起動したが、`fetch` が NULL に近い場所(`0x6c0`)を読んで落ちた。デバッグ情報の付いた `tjs` を gdb で見ると、落ちた場所は libwebsockets の `lws_create_vhost`。その直前に:

```
openat(…, "/dev/urandom", …) = -2 (ENOENT)
openat(…, "/dev/random", …) = -2 (ENOENT)
```

libwebsockets は、準備のときに乱数を `/dev/urandom` から読む。開けないと準備に失敗して NULL を返し、txiki.js はそれを確かめずに使っていた。Pi-OS には `getrandom` のシステムコールはあったが、`/dev/urandom` はなかった。

## 足したもの

`/dev` に、読むといくらでも出る文字デバイスを 3 つ:

| ファイル | 読むと | 書くと |
| --- | --- | --- |
| `/dev/urandom`、`/dev/random` | 乱数(`getrandom` と同じ) | 捨てる(Linux も、乱数の種に混ぜるだけ) |
| `/dev/zero` | 0 | 捨てる |

乱数は、カーネルの xorshift(時刻で種を決める)。暗号には弱い。TLS の鍵にも使われるので、本物の乱数源(Pi 3B の hwrng、QEMU の virtio-rng)を、あとで足す必要がある。

## 確かめたこと

- 互換テスト `devrandom`:3 つとも文字デバイス、64 バイトずつ読める、乱数は 0 だけでなく 2 回の読み出しが違う、`/dev/zero` は 0、`/dev/urandom` に書ける。Linux と同じ結果
- 両方の BSP の結合テスト
- Pi-OS の上の txiki.js:`fetch("http://example.com")` と `fetch("https://example.com")` が 200
