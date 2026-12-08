# フェーズ3-40 ノンブロッキングの connect

3-6(npm install の分解)で残した宿題。ノンブロッキングの TCP ソケットの `connect` が、つながるまで眠ってから 0 を返していた。Node.js のようなイベントループは、その間ほかのことができない(npm のトレースでは `connect` 1 回で 1.06 秒)。

Linux では次のように動く。

1. `connect` は、SYN を送ってすぐ `EINPROGRESS` を返す
2. つながると(か、断られると)ソケットが **書ける** ようになる。poll / epoll の POLLOUT で待つ
3. 結果は `getsockopt(SO_ERROR)` で分かる(0 ならつながった、ECONNREFUSED なら断られた。読むと消える)

```text
$ nbconnect
connect: EINPROGRESS
poll: 1, POLLOUT yes, SO_ERROR 0
connect again: 0
and again: EISCONN
data: ok
closed port: refused yes, SO_ERROR afterwards 0
```

(互換テストで Linux と同じ出力。)

## 作り

TCP のソケットの状態(`inet::State`)に `Connecting` を足した。

```text
Idle ──connect(ノンブロッキング)──▶ Connecting ──つながった──▶ Connected
  ▲                                     │
  └─────────断られた(理由を error に)───┘
```

- `connect`:SYN を送って `Connecting` にする。ノンブロッキングなら `EINPROGRESS`、ブロッキングなら今までどおり終わるまで眠る(`wait_connected`)
- `settle`:`Connecting` なら、ハンドシェイクが終わったかを見て状態を進める(待たない)。poll_readable / poll_writable / SO_ERROR / read / write / connect の入口で呼ぶ。ハンドシェイクを進めるのはネットワークの poll(割り込みとタイマーで動く)なので、ソケットの側は見に行くだけでよい
- 失敗したら後始末をして `Idle` に戻し、理由を `error` にためる。`take_error`(Socket トレイトに足した)が SO_ERROR に返す
- 書けるか:`Connecting` の間は書けない。つながったか、失敗した(エラーがたまっている)なら書ける(Linux の POLLERR は、読める・書けるの両方として見せる)
- もう一度 `connect`:まだなら EALREADY(ブロッキングなら終わるまで待つ)。つながったあと最初の 1 回は 0、その次から EISCONN。失敗していたら、その理由(Linux と同じ)

smoltcp の TCP も自作の TCP も、ハンドシェイクの状態を `Net::connected` で同じように答えるので、どちらでも同じ作りで動く。

## ついでに直したテスト

結合テスト `a_paused_task_starts_only_when_woken` は「タスクの数が元に戻るまで待つ」作りだった。直前のテストのプロセスがちょうど終わって数が減ると、起こしたタスクが動く前に抜けてしまう。「動いた印が立つまで(1 秒まで)待つ」にした。

## 確かめたこと

- ホスト(smoltcp と自作の TCP の両方):EINPROGRESS → ppoll で書けるまで待つ → SO_ERROR 0 → connect が 0、次は EISCONN → データが届く → getpeername。閉じたポートは EINPROGRESS → 書ける → SO_ERROR が ECONNREFUSED を 1 回だけ → 書くと EPIPE
- 互換テスト `nbconnect`:Linux と同じ出力
- 結合テスト(両方の BSP):`/bin/nbconnect` を両方の TCP で
