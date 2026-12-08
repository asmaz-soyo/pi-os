# フェーズ3-45 ptrace(ほかのプロセスを止めて覗く)

strace や gdb は、`ptrace` というシステムコールで動いている。見張る側(tracer)が、見張られる側(tracee)を
止め、止まっている間にレジスタとメモリを読む。今回は「小さな strace」が書ける分だけを作った。

## 流れ

```
親(tracer)                         子(tracee)
fork ─────────────────────────────▶ ptrace(PTRACE_TRACEME)   … 親に見張ってもらう
                                    execve(...)
waitpid → 止まった(SIGTRAP) ◀────── 新しいプログラムの最初の命令の前で止まる
ptrace(PTRACE_SETOPTIONS, TRACESYSGOOD)
ptrace(PTRACE_SYSCALL) ───────────▶ 続ける
waitpid → 止まった(SIGTRAP|0x80) ◀─ 次のシステムコールの入口で止まる
ptrace(PTRACE_GETREGSET) … x8 が番号、x0〜x5 が引数
ptrace(PTRACE_PEEKDATA)  … 引数の指すメモリを 8 バイトずつ
ptrace(PTRACE_SYSCALL) ───────────▶ 続ける
waitpid → 止まった(SIGTRAP|0x80) ◀─ 同じシステムコールの出口で止まる(x0 が戻り値)
…
waitpid → 終わった
```

- 止まると、親の `wait4` が「止まった」(WIFSTOPPED)を返す。ジョブ制御の止まり方と違い、`WUNTRACED` が
  なくても返す
- `TRACESYSGOOD` を付けると、システムコールで止まったときのシグナルが `SIGTRAP | 0x80` になり、
  ほんとうの SIGTRAP と区別できる
- exec のあとは SIGTRAP で 1 回止まるだけで、execve の出口では止まらない(Linux と同じ)。だから
  `PTRACE_SYSCALL` で続けたあとは「入口・出口・入口・出口…」と交互になる

## カーネルの中

- `kernel::ptrace`:誰が誰を見張っているか、止まっているか、止まったときのレジスタの表。ハードウェアを
  知らないので、ホストでテストする(報告は 1 回だけ、ほかのプロセスからは ESRCH、TRACESYSGOOD、
  止まっている子のメモリを読む、見張る側が終わったら子を離す)
- 止まる場所は `boot/src/user.rs` のシステムコールの入口と出口、execve のあと。止まるときに、
  トラップフレームのレジスタ(x0〜x30、sp、pc、pstate。Linux の `user_pt_regs` と同じ並び)と、
  アドレス空間を指すもう 1 つの口(`UserMemory::share`)を表に置き、`PTRACE_WQ` で眠る
- 親はそれを読むだけで、子のアドレス空間に切り替えなくてよい(`copy_from_user` は渡された
  `UserMemory` のページ表をたどる)
- システムコールのたびに「止まるか」を調べるので、見張られているプロセスの数をアトミックで持ち、
  0 なら表のロックを取らない(ptrace を使わないときに、コアどうしでロックを取り合わない)
- 見張る側が先に終わったら見張りを外し、止まっている子を続けさせる(外さないと永久に眠る)

## 確かめ方

`user/programs/ptrace.c` が小さな strace。子は自分を `child` で exec し直して `write` と `_exit(7)` を
する。親は write の引数の文字列をメモリから読み、出口で戻り値 19 を、最後に exit(7) を確かめる。

```
ptrace: write(1, "hi from the trac...", 19)
ptrace: write returned 19
ptrace: exit(7)
ptrace: child exited 7 after 3 syscalls
```

qemu-aarch64(ユーザーモードの QEMU)は ptrace を持たないので、互換テストではなく QEMU の結合テスト
(両方の BSP)で確かめる。

## まだないもの

- シグナルを配るたびに止まる(signal-delivery-stop)、`PTRACE_ATTACH` / `SEIZE`、`PTRACE_POKEDATA`、
  `SETREGSET`、ブレークポイント(`brk` 命令の SIGTRAP)、1 命令ずつの実行(`PTRACE_SINGLESTEP`)
- スレッド:見張るのはスレッドの番号ごとだが、clone した子を自動で見張る(`PTRACE_O_TRACECLONE`)はない
- だから、strace そのものや gdb はまだ動かない。カーネルを命令単位で追うのは、QEMU の gdb スタブ
  (`cargo xtask gdb`、p3-33)で
