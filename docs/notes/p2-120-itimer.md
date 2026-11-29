# フェーズ2-120 alarm と setitimer(ITIMER_REAL)

## なぜ必要か

Pi-OS には `alarm` も `setitimer` もなかった(p2-104 の宿題)。シェルのスクリプトやテストの道具は、固まったときに止める仕掛けに `alarm` を使う(p2-104 の互換テストでも、使えなかった)。musl の `alarm` は `setitimer(ITIMER_REAL)` を呼ぶ。

## 約束(Linux と同じ)

- `setitimer(ITIMER_REAL, new, old)`:`new.it_value` 後に SIGALRM。`it_interval` が 0 でなければ、その間隔で繰り返す。値が 0 なら止める。`old` に前の (間隔, 残り)
- `getitimer`:今の (間隔, 残り)。止まっていれば 0
- タイマはプロセス(スレッドのグループ)に 1 つ。fork した子は受け継がない
- `tv_usec` が 0〜999999 でなければ EINVAL。ITIMER_VIRTUAL・ITIMER_PROF(CPU の時間で数える)は、まだない(EINVAL)

## 作り

```
kernel::itimer::Timers   プロセス → (期限, 間隔)。時刻は引数でもらう(ホストでテストできる)
  set / get / take_due(now) / next_deadline
kernel::itimer::run      カーネルのスレッド:期限の来たプロセスに SIGALRM を送り、次の期限まで眠る
setitimer で期限が変わったら、そのスレッドを起こす(もっと早い期限が入ったかもしれないので)
```

割り込みの中でシグナルを送ると、割り込みの中でプロセスの表のロックを取ることになる(ADR-0010 の検査で止まる)。ネットワークの poll と同じく、カーネルのスレッドに任せた。遅れて見たときは、取りこぼした分をまとめて 1 回送る(シグナルは数えないので、Linux でも何回分かはまとまる)。プロセスが終わるとタイマも捨てる。

## 確かめたこと

- ホストのテスト:1 回だけ、繰り返しと遅れたときの追いつき、前の値と止める、プロセスごとに別
- 互換テスト `alarm`:`alarm(1)` で約 1 秒後に SIGALRM で `pause` から起きる、50ms の繰り返し、getitimer の残り、止めると前の間隔が返る、`alarm(0)` は前の残り、誤り 2 つ、ハンドラなしなら SIGALRM(14)で終わる。Linux と同じ結果。直す前の Pi-OS は、`pause` から起きなかった
- 両方の BSP の結合テスト、スナップショット
