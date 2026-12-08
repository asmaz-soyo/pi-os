# フェーズ3-06 npm install の 15 分を分解する(と、14 分を消す)

p3-01〜p3-05 で作った道具で、フェーズ2の宿題「`npm install is-odd` に 14 分かかる」を調べた。

## 1. 合計を見る(time、counters、syscalls)

```
$ time npm install is-odd
added 2 packages, and audited 3 packages in 15m
real	15m 4.87s
user	0m 12.05s
sys	0m 13.58s
```

**CPU を使ったのは 25 秒だけ**。残りの 14 分半は、どこかで待っている。カーネルが遅いのではない。

`/proc/pios/syscalls` の上のほう(時間は眠っている時間も入る。スレッドの和なので壁の時計より長くなる):

```
futex        3630  7174s   (スレッドプールのスレッドが仕事を待つ:ふつう)
wait4          11  1805s   (sh が子の npm を待つ:ふつう)
epoll_pwait   189   900s   (イベントループが待つ:ふつう)
recvfrom        2   878s   ← 1 回 439 秒
```

`recvfrom` が 2 回で 878 秒。ここがあやしい。

## 2. npm のログで場所を絞る

`npm install --loglevel silly` に、行ごとの時刻を付けて読む:

```
 55.72 npm http fetch GET 200 https://registry.npmjs.org/is-odd 1594ms (cache miss)
495.83 npm http fetch GET 200 https://registry.npmjs.org/is-number 439941ms (cache miss)
```

2 つ目の HTTP が **439.9 秒**。`recvfrom` の 1 回分と同じ。npm の HTTP は keep-alive(1 回目の TCP をつないだまま次も使う)なので、node だけで再現した:

```js
const agent = new https.Agent({ keepAlive: true });
await get('is-odd'); await get('is-number');   // 2 つ目が 443 秒
```

## 3. トレースで犯人を見る

`echo syscall > /proc/pios/trace` で再現を動かし、時間の長い行を拾う(システムコールの行に第 1 引数を出すようにした。多くは fd):

```
17.818948 10 syscall connect(0x12) = 0 (1060686us)
17.897594 10 syscall write(0x12) = 1595        ← TLS の始まり
18.406866 10 syscall read(0x12) = 5628         ← is-odd の応答
458.302185 10 syscall recvfrom(0x12) = 1 (439794431us)   ← 440 秒眠った
458.316338 10 syscall close(0x12) = 0
```

node のメインスレッド(tid 10)が、1 回目の接続(fd 0x12)で `recvfrom` を呼び、**440 秒眠っていた**。メインスレッドはイベントループそのものなので、node 全体が止まる。一時的に引数を表示して確かめると、この `recvfrom` は O_NONBLOCK の fd(libuv が `SOCK_NONBLOCK` で作る)に、flags が `MSG_NOSIGNAL` だけで呼ばれていた。node は「データがなければすぐ EAGAIN が返る」前提で呼んでいる。相手はつないだまま何も送らないので、相手が何か送るまで(registry がつなぎっぱなしを切るまで)起きなかった。

## 4. 原因

ソケットのトレイト(`kernel/src/net/mod.rs`)には、ストリーム(TCP、AF_UNIX)向けの既定の `recv_from` と `send_to` があり、`read` と `write` を呼ぶだけだった。このとき **ノンブロッキングの印(`nonblock`)を捨てていた**。さらに TCP のソケットには、`read_with`(印つきの read)がなかった。

```rust
// 前:nonblock を捨てて、データが来るまで眠る read を呼ぶ
fn recv_from(&self, buf: &mut [u8], _nonblock: bool) -> ... {
    Ok((self.read(0, buf)?, Vec::new()))
}
// 後:印を渡す。TCP の read_with はデータがなければ EAGAIN
fn recv_from(&self, buf: &mut [u8], nonblock: bool) -> ... {
    Ok((self.read_with(0, buf, nonblock)?, Vec::new()))
}
```

TCP(`InetSocket`)に `read_with` と `write_with` を足した。`read` と `write` は、印なし(待つ)でこれらを呼ぶ。`read(2)` も O_NONBLOCK の TCP で待たなくなった(libuv はふつう、読めるときにしか読まないので、目立たなかった)。

## 5. 結果

```
$ time npm install is-odd
added 2 packages, and audited 3 packages in 16s
user	0m 11.04s
sys	0m 13.22s
```

**15 分 → 16 秒**。npm のログに出る時間は 16 秒。シェルから測ると、終わるまで(node の終わりの処理を含めて)約 25 秒。CPU を使った時間はほぼ変わらず、待ち時間が消えた。

フェーズ2のノート(p2-126)では、遅さの理由を「opt-level が 1、CPU が 1 つ、乱数が弱い、TCP、ページフォールトの多さ」と予想していた。どれも違った。**測る前の予想は当たらない** の、よい例になった。

## 6. 残りの 25 秒(CPU の時間)の内訳

| どこ | 時間 | 中身 |
| --- | --- | --- |
| ユーザー空間 | 11.0 秒 | node の JavaScript(JIT なしの部分もある) |
| `execve` 14 回 | 4.8 秒 | 1 回 0.34 秒。node の実行ファイルを毎回まるごとディスクから読む(p3-05) |
| `statx` 4490 回 | 3.2 秒 | 1 回 0.7ms。パスをたどって ext2 を読む |
| ディスクの読み込み | 1.9 秒 | 80MB(164704 セクタ)。ページキャッシュがない |
| ページフォールト | 0.9 秒 | 16413 回 |
| `openat` 1420 回 | 1.0 秒 | |

速くする候補は、ページキャッシュ(ファイルの中身をメモリに残す)と、ELF のデマンドページング(使うページだけ読む)。どちらも計画のフェーズ3の外なので、宿題として残す。

## 確かめたこと

- ホストのテスト(smoltcp の TCP と自作の TCP の両方):つながった TCP でデータがないとき、`MSG_DONTWAIT` の `recvfrom`、O_NONBLOCK の `read` と `recvfrom` が EAGAIN を返す。直す前は眠ったまま返らなかった
- 再現用のスクリプト:2 つ目のリクエストが 443 秒 → 0.17 秒
- `npm install is-odd`:15 分 → 16 秒
- 両方の BSP の結合テスト、互換テスト、スナップショット

## 残っていること

- (p3-40 で済み)ノンブロッキングの `connect`:今は、つながるまで眠ってから 0 を返す(Linux は EINPROGRESS を返し、つながったら書けるようになる)。上のトレースの `connect` の 1.06 秒がそれ。動きはするが、その間イベントループが止まる
- `recvfrom` の `MSG_PEEK`(読んでも消さない):まだない(今回の node は使っていなかった)
- ページキャッシュ(p3-41 で済み)、ELF のデマンドページング(p3-43 で済み)
