# フェーズ3-01 システムコールごとの回数と時間

フェーズ3の最初の柱「観察と計測」の1つ目。`npm install` に 14 分かかる(p2-126)理由を分解するための道具を作る。

## 何を作ったか

`/proc/pios/syscalls` を読むと、Linux の `strace -c` と同じような表が出る。

```
$ echo > /proc/pios/syscalls          # 0 から数え直す
$ python3 -c 'print(sum(range(10**5)))'
$ head -n 8 /proc/pios/syscalls
# name calls total_us avg_us
execve 2 1326785 663392
wait4 2 1128868 564434
newfstatat 52 59369 1141
getdents64 15 46458 3097
munmap 160 16951 105
openat 16 10263 641
mmap 165 10146 61
```

列は、名前、呼ばれた回数、合計時間と 1 回の平均(マイクロ秒)。合計時間の長い順に並ぶ。

## どこで数えるか

すべてのシステムコールは `kernel::syscall::dispatch` を通る(第 4 章の「システムコール表」)。ここで、ハンドラを呼ぶ前と後に `time::now_ns()`(ARM の汎用タイマのカウンタ)を読み、差を番号ごとに足す。

```rust
let start = crate::time::now_ns();
let action = (syscall.handler)(p, a);
stats::STATS.record(nr, crate::time::now_ns().saturating_sub(start));
```

数は番号ごとの `AtomicU64`(512 個 × 2)。ロックを取らないので、マルチコアになっても、どのコアからでも同時に足せる。UART にトレースを流すのと違って、数えることで遅くなることはほとんどない。

## 読み方の注意

- 時間は「入口から出口まで」の経過時間。眠って待つシステムコールは、待った時間も入る。上の `wait4` は、シェルが Python の終わりを待っていた時間。カーネルの中で働いた時間と待った時間を分けるのは、次のステップ(CPU 時間の内訳)
- `execve` の時間には、新しいプログラムの読み込み(ELF をディスクから読む)が入る。CPython は 1 回 0.66 秒
- 最初の発見:`newfstatat` が 1 回 1.1 ミリ秒、`getdents64` が 3 ミリ秒。ファイルの情報を見るだけにしては遅い。npm はこれを何万回も呼ぶので、後で調べる

## 確かめたこと

- ホストのテスト:番号ごとに回数と時間が足される、長い順に並ぶ、数え直せる、表の形(表にない番号は番号で出す)、`dispatch` を通るたびに数える、`/proc/pios/syscalls` が読めて書くと数え直す
- 両方の BSP の結合テスト
