# フェーズ2-115 例外を、起こしたスレッドへの同期のシグナルにする

## 何が起きていたか

ext2 を 256MiB に広げると、`uv python install` は最後まで進んだ(`Installed Python 3.15.2 in 14m 58s`)。ところが、入れた Python を動かすと:

```
[pi-os] user fault: unknown reason (undefined instruction?) at pc 0x2aaa00b645c0
```

ホストで同じ Python(musl 版)を取ってきて、落ちた場所を逆アセンブルすると:

```
0000000000b645c0 <_armv8_sm3_probe>:
  b645c0: ce63c004   sm3partw1 v4.4s, v0.4s, v3.4s
```

OpenSSL が、CPU が SM3(中国の暗号のハッシュ)の命令を持っているかを、**実際に実行して**確かめている。持っていなければ SIGILL になるので、OpenSSL は SIGILL のハンドラを置き、`sigsetjmp` / `siglongjmp` で戻ってくる。QEMU の `-cpu cortex-a53`(Pi 3B と同じ ARMv8.0)は SM3 を持たない。

Pi-OS は、ユーザーの例外をいつも「グループ全体を SIGSEGV で終わらせる」にしていた(p2-101 で「残っていること」に書いた)。ハンドラを呼ばないので、OpenSSL の確かめ方が通らない。

## Linux の約束

例外は、起こしたスレッドへの同期のシグナルになる(`force_sig_fault`)。

| 例外 | シグナル | si_code | si_addr |
| --- | --- | --- | --- |
| 未定義の命令、システムレジスタのトラップ | SIGILL | ILL_ILLOPC | 命令の場所 |
| アボート(翻訳のフォールト:マップされていない) | SIGSEGV | SEGV_MAPERR | 触ろうとした場所(FAR) |
| アボート(権限、アクセスフラグ) | SIGSEGV | SEGV_ACCERR | 触ろうとした場所 |
| アラインメント(データ、PC、SP) | SIGBUS | BUS_ADRALN | 場所 |
| `brk` | SIGTRAP | TRAP_BRKPT | 命令の場所 |

- ハンドラがあれば、そのスレッドで呼ぶ。siginfo に si_code と si_addr
- ブロックされているか、無視(SIG_IGN)にされていれば、既定の動作にして終わらせる。同期の例外は、止めても無視しても、同じ命令に戻ればまた起きるだけなので
- ハンドラがなければ、既定の動作(グループ全体がそのシグナルで終わる)

ハンドラから普通に戻ると、同じ命令をもう一度実行する(また例外になる)。OpenSSL のように `siglongjmp` で別の場所に戻るか、ハンドラの中で終わるのがふつう。

## 作り

- arch:`esr::UserFault::from_esr`(ESR の例外の種類と DFSC から、未定義・マップされていない・権限・アラインメント・brk を見分ける)。`SigInfo` に `addr`(si_addr。pid と uid と同じ場所)
- boot の例外の入口:コピーオンライトの書き込みでなければ `fault_signal` で、シグナル・si_code・si_addr を決め、ハンドラがあってブロックされていなければ `deliver` で呼ぶ。そうでなければ、これまでどおり `[pi-os] user fault: …` を出して、グループ全体をそのシグナルで終わらせる

## 確かめたこと

- arch のテスト:例外の種類の見分け(未定義、sysreg、翻訳、命令アボート、権限、アクセスフラグ、アラインメント、PC のアラインメント、brk)、si_addr の場所
- 互換テスト `faultsig`:`udf #0` で SIGILL がハンドラに届き si_addr は命令の場所、NULL の近くを読むと SEGV_MAPERR で si_addr はそのアドレス、読み出し専用のページに書くと SEGV_ACCERR、`siglongjmp` で戻ったあとももう一度受け取れる、ハンドラなし・ブロック・無視のときはそのシグナル(4、4、11)で終わる。Linux と同じ結果(si_code の ILL_ILLOPC は、qemu-user が別の値を入れるので比べない)。直す前の Pi-OS は、最初の例外で 139(SIGSEGV)で終わった
- 両方の BSP の結合テスト(ハンドラのない `fault` は、これまでどおり 139)、スナップショット
