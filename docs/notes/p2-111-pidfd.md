# フェーズ2-111 pidfd_open:プロセスを指す fd

## なぜ必要か

`uv run` や `uv pip install` で、最後まで `[pi-os] unimplemented syscall 434` が残っていた。434 は `pidfd_open`。tokio(uv の非同期の土台)は、子のプロセスが終わるのを待つのに、まず pidfd を試す。ENOSYS なら、SIGCHLD のシグナルで待つ古いやり方に戻る(p2-109 で直したのは、こちらの道)。

## pidfd

`pidfd_open(pid, flags)` は、プロセスを指す fd を返す。

- プロセスが終わると「読める」(POLLIN)になる。poll や epoll で、ほかの fd と一緒に待てる(シグナルのハンドラが要らない)
- 番号ではなく fd でプロセスを指すので、終わった番号が別のプロセスに使い回されても、取り違えない
- 中身は読めない(read は EINVAL)。いつも close-on-exec
- flags は 0 か `PIDFD_NONBLOCK`(= O_NONBLOCK)。ほかは EINVAL。pid が 0 以下は EINVAL、いなければ ESRCH、スレッドの番号(最初のスレッドでない)は EINVAL

Linux では、pidfd で `waitid(P_PIDFD, …)` したり、`pidfd_send_signal` でシグナルを送ったりもできる。今回は fd を作って待つところだけ。

## 作り

- `fs::pidfd::PidFd { pid }`:そのプロセスのスレッドが 1 つも残っていなければ読める
- プロセスのスレッドが終わるたびに、poll / epoll で待っている人を起こす(`POLL_WQ`)。起きた人は、もう一度 `poll_readable` を見る

## 確かめたこと

- 互換テスト `pidfd`:子を指す pidfd は、動いている間は読めず、終わると POLLIN、read は EINVAL、waitpid はそのまま使える、自分を指す pidfd は読めない、誤り 3 つ。Linux と同じ結果。直す前の Pi-OS は ENOSYS
- 両方の BSP の結合テスト、スナップショット
