# フェーズ2-96 資源の上限(getrlimit / setrlimit / prlimit64)

## なぜ必要か

uv は起動すると、開けるファイルの数の上限(`RLIMIT_NOFILE`)を `prlimit64` で調べ、soft を hard まで上げる(たくさんのファイルを同時に開くため)。Pi-OS にはなかったので、`/proc/pios/unimplemented` に 261(`prlimit64`)と 163(`getrlimit`)が出ていた(p2-95)。

## 上限の約束(Linux と同じ)

資源ごとに 2 つの値がある。

- soft(`rlim_cur`):今、効いている上限
- hard(`rlim_max`):soft を上げられる限界

だれでも soft を hard までのあいだで変えられ、hard を下げられる。hard を上げられるのは root だけ(`EPERM`)。soft が hard を超える値は `EINVAL`、知らない資源も `EINVAL`。`RLIMIT_NOFILE` は、システムの限界(Linux の `nr_open`、Pi-OS では fd の表の大きさ 256)を超えられない(`EPERM`)。

上限はプロセスごとに持つ。スレッドは共有し、fork した子は写しを持つ(子が変えても親は変わらない)。

## 作り

- `kernel::rlimit::Limits`:16 種類の `(soft, hard)`。既定は Linux に近い値:`RLIMIT_NOFILE` = (256, 256)、`RLIMIT_STACK` = (8MiB, 無限)、`RLIMIT_CORE` = (0, 無限)、ほかは無限
- `Process::rlimits`:`Arc<SpinLock<Limits>>`。`thread()` は同じ `Arc` を持ち、`fork()` は中身を写した新しい `Arc` を作る
- システムコールは 3 つとも `misc::prlimit64` で済ませる。`getrlimit(r, old)` = `prlimit64(0, r, NULL, old)`、`setrlimit(r, new)` = `prlimit64(0, r, new, NULL)`。古い値を書いてから新しい値にする。対象は自分のプロセスだけ(pid が 0 か自分。ほかのプロセスは `ESRCH`。あとで扱う)

本当に効かせているのは `RLIMIT_NOFILE` だけ。fd の表(`FdTable`)が使ってよい番号の上限を持ち、soft を変えると表の上限も変わる:

| 操作 | 上限から先の番号では |
| --- | --- |
| `open`、`dup` など(空いている一番小さい番号) | `EMFILE` |
| `dup2`、`dup3`(番号を指定) | `EBADF` |
| `fcntl(F_DUPFD, min)` で `min` が上限以上 | `EINVAL` |

上限を下げても、もう開いているファイルは閉じない(Linux と同じ)。ほかの資源(スタック、コアファイルなど)は、覚えて答えるだけ。プログラムは上限を調べて、それに合わせて動くことが多いので、答えられることが大事。

## 互換テストで見つかったこと

`fcntl(F_DUPFD, 64)`(64 番から先で空いている番号)を、上限を 64 にしてから呼ぶと、Linux は `EINVAL` を返した。Pi-OS は探す範囲が空になって `EMFILE` を返していた。ホストのテストに足して Red にしてから直した。

上限の値そのもの(qemu-user ではホストの値が見える)は比べず、自分で設定した値と、そこでちょうど fd が作れなくなることを比べる。

## 確かめたこと

- ホストのテスト:既定の値、soft を下げると open が EMFILE・dup3 が EBADF・F_DUPFD が EINVAL、上げ直すと開ける、soft > hard・知らない資源・NOFILE の限界・root でない hard の引き上げ、prlimit64 の古い値と新しい値と pid、fork は写しスレッドは共有
- 互換テスト `rlimit`:Linux と同じ結果

## uv で試すと

`/proc/pios/unimplemented` に残るのは `flock`(32)だけになった。
