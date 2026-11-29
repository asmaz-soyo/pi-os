# フェーズ2-118 CLONE_FS:スレッドどうしで、今のディレクトリと umask を共有する

## なぜ必要か

Linux では、今のディレクトリ(cwd)と umask はプロセスのもの(`fs_struct`)。musl の `pthread_create` は `CLONE_FS` を付けるので、あるスレッドが `chdir` や `umask` をすると、ほかのスレッドにも見える。Pi-OS は `CLONE_FS` を受け付けるだけで、スレッドを作るたびに cwd と umask を写していた(ADR-0009 で後回しにしたこと)。

libuv(txiki.js と Node.js が使う)は、ファイルの操作をスレッドのプールで行う。メインのスレッドが `process.chdir()` したあと、プールのスレッドが相対パスで開くと、Pi-OS では古いディレクトリから探してしまう。

## 作り

```
Process.fs: Arc<SpinLock<FsInfo { cwd, umask }>>
  スレッド(CLONE_THREAD)+ CLONE_FS → 同じ FsInfo を共有
  スレッドで CLONE_FS なし、fork、vfork → 写し
```

`p.cwd` と `p.umask` を直接触っていた 20 か所あまりを、`p.cwd()`、`p.set_cwd()`、`p.umask()`、`p.set_umask()` を通すようにした。

## ついでに:epoll のテストが、ときどき落ちた

p2-112 のエッジトリガのテストは「何も起きていなければ、2 回目は 0」を確かめていた。エッジトリガは全体の出来事の回数(`POLL_WQ` が起こされた回数)を見るので、並べて走るほかのテストが `POLL_WQ` を起こすと、余分に知らせる(設計どおり。害はない)。テストは「何も起きていなければ、いずれ 0 になる」を見るようにした。

## 確かめたこと

- ホストのテスト:CLONE_FS のスレッドの chdir と umask がもう一方に見える、CLONE_FS なしのスレッドと fork は別
- 互換テスト `clonefs`:スレッドの chdir と umask が main に見える、fork した子の chdir は子だけ。Linux と同じ結果。直す前の Pi-OS は、main の cwd が `/` のままだった
- 両方の BSP の結合テスト
