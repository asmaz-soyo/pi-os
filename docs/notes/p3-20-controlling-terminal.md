# フェーズ3-20 制御端末と前面のジョブ(Ctrl-C、Ctrl-Z)

p3-19 でプロセスを止めて続けられるようになった。このステップでは、端末からそれを使う:**Ctrl-C で前面のジョブを止め(終わらせ)、Ctrl-Z で一時停止する**。

## 登場人物

```text
セッション(ログイン 1 回分。長はシェル)
├── プロセスグループ 10(シェル)        ← 端末の「前面」はどれか 1 つ
├── プロセスグループ 11(sleep 30)
└── プロセスグループ 12(make | grep)   ← パイプの 2 つは同じグループ
```

- **制御端末**:セッションに 1 つ。セッションの長が `ioctl(TIOCSCTTY)` で決める
- **前面のプロセスグループ**:端末から読めるのも、Ctrl-C などのシグナルを受けるのも、このグループだけ。シェルはコマンドを動かすたびに `tcsetpgrp`(`ioctl(TIOCSPGRP)`)で切り替え、終わったら(止まったら)自分に戻す
- **背面のジョブ** が端末を読もうとすると SIGTTIN が来て止まる(`&` で動かしたジョブが、キーボードの入力を横取りしないように)

## 端末(`tty::JobControl`)

端末は「どのセッションの制御端末か」と「前面のグループ」を持つ。規則は純粋なコードでホストのテストで確かめる。

| ioctl | すること |
| --- | --- |
| `TIOCSCTTY` | セッションの長が、端末を制御端末にする(ほかのセッションが使っていれば EPERM) |
| `TIOCNOTTY` | 手放す |
| `TIOCGPGRP` / `TIOCSPGRP` | 前面のグループを読む・変える(同じセッションのグループだけ)。`tcgetpgrp` / `tcsetpgrp` |
| `TIOCGSID` | 端末のセッション |

自分の制御端末でなければ ENOTTY。

## 割り込みの文字(ISIG)

行規律(`Tty::input`)は、ISIG が立っていれば ^C を SIGINT、^\ を SIGQUIT、^Z を SIGTSTP にして返す(読まれていない入力は捨て、`^C` とエコーする)。端末はそのシグナルを、前面のグループのすべてのプロセスに送る。raw モード(ICANON なし)でも ISIG があれば効く。

## 入力を処理するスレッド

これまで端末は、**誰かが読んでいるときだけ** UART の入力を処理していた。`sleep 30` の間は、シェルも sleep も端末を読まないので、^C が UART に溜まったままになる。

そこで、入力を処理するカーネルのスレッド(`devfs::input_thread`)を足した。受信割り込みで起こされ(割り込みのない raspi3 は 10ms ごと)、UART を空にして行規律に入れ、読み手を起こし、割り込みの文字ならシグナルを送る。読み手も今までどおり自分で UART を見るので、スレッドがなくても(ホストのテスト)読める。

## 背面からの読み込み

`read` / `readv` は、制御端末を読むのが背面のグループなら、そのグループに SIGTTIN を送って EINTR を返す。ユーザー空間に戻るときに止まり、`fg` で前面に戻されて続いたら、システムコールをやり直して読む。SIGTTIN を無視かブロックしていれば EIO(Linux と同じ)。

## 誰が制御端末を持つか

カーネルの init が動かすプログラム(`/etc/init.rc` の各行)は、それぞれ新しいセッションの長になる。そこで、動かすときに端末をそのセッションの制御端末にする(getty や login が `setsid` と `TIOCSCTTY` でするのと同じ)。

## 動いたもの

BusyBox の ash(`busybox sh`)を対話で動かすと、ジョブ制御がそのまま動いた:

```text
jobs>sh -c 'echo ready; sleep 1; echo resumed'
ready
^Z
[1]+  Stopped                    sh -c "echo ready; sleep 1; echo resumed"
jobs>fg
sh -c "echo ready; sleep 1; echo resumed"
resumed
jobs>sh -c 'echo ready2; exec sleep 30'
ready2
^C
jobs>echo status $?
status 130
```

ash は起動するとき `tcgetpgrp` で前面のグループを聞き、自分のグループでなければ自分に SIGTTIN を送って待つ。前面ならジョブ制御を有効にし、コマンドごとにグループを作って `tcsetpgrp` で前面にする。

## まだないこと

- 自作のシェル(`/bin/sh`)はジョブ制御をしない(子が同じグループなので、^C でシェルも止まる):次のステップ
- 背面のジョブが書いたときの SIGTTOU(`TOSTOP`)、セッションの長が終わったときの SIGHUP
- `/dev/tty` は、いつもシリアルの端末(制御端末を引くのは pty ができてから)

## 確かめたこと

- ホストのテスト:割り込みの文字とシグナル、制御端末の取り方と前面の変え方、背面からの読み込みの判定、ioctl(TIOCSCTTY / TIOCGPGRP / TIOCSPGRP / TIOCGSID / TIOCNOTTY)と背面の read の SIGTTIN
- QEMU で ash を手で動かし、上の通りに Ctrl-Z / `jobs` / `fg` / Ctrl-C が動いた(スナップショットは次のステップで足す)
