# フェーズ3-36 POSIX タイマ(timer_create)と rt_sigtimedwait

これまでのタイマは、区間タイマ(setitimer / alarm。プロセスに 1 つ、期限に SIGALRM)と timerfd だけだった。POSIX タイマは、プロセスがいくつでも作れ、期限に送るシグナルと相手を選べる。

```text
$ posixtimer
signal: 3 ticks, code SI_TIMER, value 42
sigwaitinfo: SIGUSR2, code SI_TIMER, value 5, overrun yes, getoverrun same, after settime 0
thread: called at least twice, value 7
none: armed yes, expired quietly
abstime: SIGUSR2, not early yes
deleted: EINVAL
```

(互換テストで、Linux の qemu-aarch64 と同じ出力になることを確かめている。)

## システムコール

| 番号 | 名前 | 中身 |
| --- | --- | --- |
| 107 | timer_create | 時計(REALTIME、MONOTONIC、BOOTTIME)と sigevent。止まった状態で作り、番号(0 から)を返す |
| 110 | timer_settime | 最初の期限と間隔。TIMER_ABSTIME なら時計の時刻(REALTIME は起動からの時刻に直す)。値 0 で止める |
| 108 | timer_gettime | (間隔, 残り) |
| 109 | timer_getoverrun | 最後に受け取ったシグナルのときの、取りこぼしの回数 |
| 111 | timer_delete | 消す |
| 137 | rt_sigtimedwait | 指定したシグナルが来るまで待ち、siginfo と一緒に取り出す(sigwaitinfo、sigtimedwait) |

sigevent の知らせ方:

- `SIGEV_SIGNAL`:プロセスにシグナル(受け取るスレッドは kill と同じ選び方)
- `SIGEV_THREAD_ID`:自分のプロセスの、決めたスレッドにシグナル
- `SIGEV_NONE`:知らせない(timer_gettime で見るだけ)
- `SIGEV_THREAD` はカーネルには来ない。musl が通知用のスレッドを立て、そのスレッドに `SIGEV_THREAD_ID` でシグナル 32 を送らせ、そのスレッドが sigwaitinfo で受けて関数を呼ぶ。だから SIGEV_THREAD を使うには、rt_sigtimedwait と si_code = SI_TIMER が要る

## タイマの表

`kernel::itimer` の表を、区間タイマと POSIX タイマの共用にした。鍵は (プロセス, `Id::Real` か `Id::Posix(n)`)。期限を見るのは今までどおり 1 つのカーネルスレッド(`run`)で、いちばん早い期限まで眠る。

- 1 回だけのタイマは、期限のあと止まった状態で残る(区間タイマは外す)
- 遅れて見たら、取りこぼした分はまとめて 1 回にし、その数を `missed` として送る
- execve で POSIX タイマは捨てる(区間タイマは残る)。プロセスが終わればどちらも捨てる

## シグナルに情報を添える

今までのシグナルは「何番が保留か」のビットだけだった。タイマのシグナルは siginfo に si_code = SI_TIMER、タイマの番号、取りこぼしの回数、sigev_value を載せたい。

- プロセスの表に `details`:(スレッド, 番号) → `SigDetail { code, pid, uid, value }`(siginfo の 8、16、20、24 バイト目)
- `send_timer`:同じタイマのシグナルがまだ保留中なら、新しく送らずに、その取りこぼしの数を増やす(Linux と同じ:保留は 1 つだけ)
- `take_signal_detail`:シグナルと一緒に情報を取り出す。ハンドラの siginfo(boot の `deliver`)と rt_sigtimedwait が使う。タイマのシグナルなら、このとき取りこぼしの数をタイマに残す(timer_getoverrun が返すもの)
- timer_settime と timer_delete は、そのタイマのまだ受け取られていないシグナルを捨て、取りこぼしの数を 0 に戻す(古い設定のシグナルが後から届かないように。新しい Linux と同じ)

## 確かめたこと

- ホスト:タイマの表(番号、止まった状態、繰り返しと取りこぼし、execve)、システムコールの引数の検査、期限 → シグナル → rt_sigtimedwait の siginfo、取りこぼし、settime / delete で保留が消えること
- 互換テスト `posixtimer`:Linux と同じ出力
- 結合テスト(両方の BSP):`/bin/posixtimer`(SIGEV_THREAD を含む)
