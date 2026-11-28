# フェーズ2-102 statx

## なぜ必要か

uv が Python を展開するとき、`[pi-os] unimplemented syscall 291` が出ていた。291 は `statx`(Linux 4.11 で入った、`stat` の新しい版)。ホストで `qemu-aarch64 -strace` を使って uv を動かすと、展開の途中で何千回も呼んでいた。

```
statx(-100, NULL, AT_STATX_SYNC_AS_STAT, 0, NULL) = -1 EFAULT     ← あるかどうかの確かめ
statx(14, "python3", AT_SYMLINK_NOFOLLOW|AT_STATX_SYNC_AS_STAT, STATX_ALL, buf) = -1 ENOENT
```

Rust の std(`std::fs::metadata` など)は statx を先に使う。最初に NULL を渡して、`EFAULT` が返れば「statx がある」、`ENOSYS` なら以後は `fstatat` を使う。Pi-OS ではいつも `fstatat` に戻っていた。動きはするが、余分なシステムコールが 1 回ずつ増える。

## statx の形

```
statx(dirfd, path, flags, mask, struct statx *buf)
```

- `mask`:欲しい項目(`STATX_TYPE`、`STATX_SIZE`… 基本の 11 個をまとめて `STATX_BASIC_STATS` = 0x7ff)
- 返ってきた `stx_mask`:実際に埋めた項目。ファイルシステムが持っていない項目(作った時刻 `STATX_BTIME` など)は立たない。頼まれていない項目を埋めてもよい
- `struct statx` は 256 バイト。時刻は(秒 8 + ナノ秒 4 + 空き 4)バイト。デバイスは `st_dev` の 1 つの数ではなく、major と minor に分かれる

| 場所 | 項目 |
| --- | --- |
| 0 | stx_mask |
| 4 | stx_blksize |
| 16 / 20 / 24 | stx_nlink / stx_uid / stx_gid |
| 28 | stx_mode(16 ビット) |
| 32 / 40 / 48 | stx_ino / stx_size / stx_blocks |
| 64 / 80 / 96 / 112 | atime / btime / ctime / mtime |
| 136 / 140 | stx_dev_major / stx_dev_minor |

Pi-OS は、いつも基本の 11 個を埋めて `stx_mask = 0x7ff` を返す。中身は `stat` と同じ `Stat` から作る。

## 引数の確かめ(Linux と同じ)

- 知らないフラグ、`AT_STATX_FORCE_SYNC` と `AT_STATX_DONT_SYNC` の両方、予約の mask のビット(`STATX__RESERVED`)は `EINVAL`
- `AT_EMPTY_PATH` で空のパスなら `dirfd` そのもの、`AT_SYMLINK_NOFOLLOW` なら最後のリンクを追わない(`newfstatat` と同じ。パスから `Stat` と dev を引くところは `stat_at` にまとめた)
- `AT_NO_AUTOMOUNT` は受け取るだけ(Pi-OS に自動マウントはない)

## ついでに見つけた不具合:空のパス

互換テストで、`AT_EMPTY_PATH` なしの空のパス `""` が成功した。Pi-OS はパスを今のディレクトリからの相対パスとして扱い、`""` を今のディレクトリにしていた。Linux では、空のパスはどのシステムコールでも `ENOENT`。fd そのものを指したいときに `AT_EMPTY_PATH` を使う。パスを読む共通の関数(`path_arg`)で `ENOENT` にしたので、`openat`、`newfstatat` なども Linux と同じになった。

## 確かめたこと

- ホストのテスト:基本の項目と `stx_mask`、`fstat` と同じ inode と mtime、`AT_EMPTY_PATH`、NULL で EFAULT、EINVAL になる 3 つ、空のパスで ENOENT
- 互換テスト `statx`:ファイル・リンク(追う/追わない)・ディレクトリ・fd、`stat` と同じ値(inode、持ち主、ブロック、デバイスの major/minor、時刻)、誤りの 6 つ。Linux と同じ結果
- 両方の BSP の結合テスト、スナップショット

## uv で試すと

未実装は `openat2`(437)だけになった。uv は ENOSYS のあと `openat(…, O_PATH)` に戻って先へ進む(qemu-user 8.2 も openat2 を持たず、同じように戻る)。展開は、これまでどおり `/tmp` の大きさ(64MB)が足りずに `ENOSPC` で止まる。
