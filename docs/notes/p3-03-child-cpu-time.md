# フェーズ3-03 子プロセスの CPU 時間と time コマンド

p3-02 で、プロセスが自分で使った CPU 時間を数えた。`npm install` のようなコマンドは子のプロセス(node、sh、git …)をいくつも起動するので、「コマンド全体でどれだけ使ったか」を見るには、子や孫の分も集める必要がある。

## Linux の集め方

- 子が終わって、親が `wait4` で回収したときに、子の時間(子自身+子が回収した孫の分)を親の「子の合計」に足す
- `wait4` の 4 つ目の引数(`struct rusage *`)には、回収したその子の時間を書く。`time` コマンドはこれを読む
- `getrusage(RUSAGE_CHILDREN)` は「子の合計」

回収されるまで子の時間は親に入らない。回収されなかった子(親が wait しない)の時間は、どこにも足されない。

```
 孫 ─ exit ─▶ 子が wait4 で回収 ─▶ 子の「子の合計」に足す
 子 ─ exit ─▶ 親が wait4 で回収 ─▶ 親の「子の合計」に 子自身+子の「子の合計」 を足す
```

## Pi-OS では

プロセスの表(`kernel/src/process.rs`)に、プロセス(tgid)ごとの `Usage` を足した。

- `exited`:終わったスレッドの時間。スレッドが `exit` するとき、スケジューラの `CpuClock` から読んで足す(p3-02 の宿題「終わったスレッドの時間が抜ける」も、これで直った)
- `children`:回収した子の合計

`wait_child`(wait4 の中身)が子を回収するとき、子の `Usage` を取り除き、`exited + children`(+ `exit_group` のあとまだ終わっていないスレッドの分)を親の `children` に移して、その値を wait4 に返す。

## time コマンド

BusyBox の設定で `time` アプレットが切ってあったので、有効にした(`user/third_party/busybox/pios.config` の `CONFIG_TIME=y`)。

```
$ time python3 -c 'print(sum(range(3*10**6)))'
4499998500000
real	0m 1.81s
user	0m 1.11s
sys	0m 0.68s
```

Python の起動だけで、カーネルの中に 0.68 秒いる。p3-01 の表と合わせると、`execve`(ELF の読み込み)とページフォールトが疑わしい。次のステップ(ページフォールトとディスク待ち)で分ける。

## 確かめたこと

- ホストのテスト:孫 → 子 → 親と回収すると、wait4 の rusage と `RUSAGE_CHILDREN` に子と孫の和が入る
- 互換テスト `childtime`:0.3 秒回った子を回収すると wait4 の rusage と `RUSAGE_CHILDREN` に出て、親自身の時間には入らない。Linux と同じ。直す前の Pi-OS は 2 行が違った
- QEMU の結合テスト(両方の BSP):`time -p sh -c '…'` のユーザー時間が 0 でない
- スナップショット
