# フェーズ2-110 copy_file_range と sendfile

## なぜ必要か

uv がパッケージを入れるとき、`[pi-os] unimplemented syscall 285` と `71` が出ていた。285 は `copy_file_range`、71 は `sendfile`。Rust の `std::fs::copy` は、速いものから順に試す:

```
copy_file_range(カーネルの中で、ファイルからファイルへ)
  ENOSYS など → sendfile(カーネルの中で、ファイルから何にでも)
    ENOSYS など → read と write(ユーザー空間のバッファを通す)
```

Pi-OS では最後の read と write で動いていたが、システムコールが 2 回ずつ増えていた。

## 2 つの違い

| | 読む側 | 書く側 | 位置 |
| --- | --- | --- | --- |
| `copy_file_range(in, &off_in, out, &off_out, len, flags)` | 普通のファイル | 普通のファイル | 両方とも、ポインタか、ファイルの位置 |
| `sendfile(out, in, &offset, count)` | 普通のファイル | 何でも(パイプ、ソケット) | 読む側だけ、ポインタか、ファイルの位置。書く側は今の位置 |

- 位置のポインタを渡すと、その位置から読み書きし、ポインタを進める。ファイルの位置は変えない。NULL なら、ファイルの位置から読み書きして進める
- 終わりの先からは 0
- 1 回に写すのは `MAX_RW_COUNT`(0x7ffff000)まで

Linux と同じ誤り:

- `copy_file_range`:flags が 0 でない、どちらかが普通のファイルでない(パイプなど)、同じファイルの重なる範囲は EINVAL。読めない・書けない fd と、O_APPEND の書く側は EBADF
- `sendfile`:読む側がパイプなど(位置を指して読めないもの)は EINVAL

## 作り

- `copy_out_of(src, from, count, put)`:読む側の `from` から 64KiB ずつ読み、`put` に渡す。途中で誤りになったら、それまでの数を返す
- `copy_file_range` の `put` は、書く側の位置を指して書く。`sendfile` の `put` は、書く側の今の位置に書く。これは `write` のシステムコールと同じ(追記なら終わりから、非ブロッキングなら EAGAIN)なので、`write_from` から `write_at_position` を切り出して、両方で使う

## 確かめたこと

- 互換テスト `copyrange`:ファイルの位置からとポインタから(進むのはどちらか)、穴、終わりの先、誤りの 4 つ、パイプへの sendfile(ポインタとファイルの位置)、終わり、パイプからの sendfile。Linux と同じ結果。直す前の Pi-OS は ENOSYS
- 両方の BSP の結合テスト、スナップショット
