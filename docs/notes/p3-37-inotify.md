# フェーズ3-37 inotify(ファイルの変化を見張る)

inotify は、ファイルやディレクトリの変化(作られた、書かれた、名前が変わった、消された、…)を、fd から読める出来事として受け取る仕組み。ファイルの変化を待つエディタやビルドの道具(`--watch`)、Node.js の `fs.watch` が使う。

```text
$ inotify
watch dir: wd 1
poll before: 0
poll after: 1, FIONREAD > 0
dir wd 1: CREATE "a"
dir wd 1: OPEN "a"
dir wd 1: MODIFY "a"
dir wd 1: CLOSE_WRITE "a"
dir wd 1: MOVED_FROM "a"
dir wd 1: MOVED_TO "b" (cookie paired)
dir wd 1: ATTRIB "b"
dir wd 1: CREATE ISDIR "d"
dir wd 1: DELETE ISDIR "d"
dir wd 1: DELETE "b"
file wd 1: OPEN
file wd 1: ACCESS
file wd 1: CLOSE_NOWRITE
file wd 1: ATTRIB
file wd 1: DELETE_SELF
file wd 1: IGNORED
...
```

(互換テストで、Linux の qemu-aarch64 と同じ出力になることを確かめている。)

## システムコール

| 番号 | 名前 | 中身 |
| --- | --- | --- |
| 26 | inotify_init1 | inotify の fd を作る(IN_NONBLOCK、IN_CLOEXEC) |
| 27 | inotify_add_watch | パスを見張る。見張りの番号(wd)を返す。同じパスなら同じ番号(IN_MASK_ADD で足す、IN_MASK_CREATE なら EEXIST)。読めるものだけ(EACCES)。IN_ONLYDIR、IN_DONT_FOLLOW、IN_ONESHOT |
| 28 | inotify_rm_watch | 見張りを外す(IN_IGNORED が読める) |

fd を read すると `struct inotify_event { wd, mask, cookie, len, name[len] }` が並んで読める。名前は NUL を含めて 16 バイトの倍数に詰める。最初の 1 つも入らない大きさなら EINVAL。poll / epoll で待て、ioctl(FIONREAD) で読めるバイト数が分かる。読まれていない最後の出来事と同じものはまとめ、16384 個を超えたら IN_Q_OVERFLOW を 1 つ置いて捨てる。

## どこで知らせるか

| 出来事 | 知らせるところ |
| --- | --- |
| CREATE(mkdir は ISDIR つき) | `Vfs` の create、mkdir、mknod、symlink、link |
| DELETE / DELETE_SELF | `Vfs::unlink`(ファイルは自身に ATTRIB も:リンク数が減る) |
| MOVED_FROM / MOVED_TO / MOVE_SELF | `Vfs::rename`(同じ cookie で組にする) |
| OPEN | open(openat、openat2) |
| ACCESS / MODIFY | read・write(読めた・書けたとき)、ftruncate、O_TRUNC |
| ATTRIB | chmod、chown、utimensat(パスでも fd でも) |
| CLOSE_WRITE / CLOSE_NOWRITE | 開いたファイル(`OpenFile`)が最後に閉じられて捨てられるとき |

出来事は、見張っているもの自身(名前なし)と、その親のディレクトリ(名前つき)の両方に届く。ただし作る・消す・移すは親だけに、DELETE_SELF・MOVE_SELF は自身だけに届く。リンク数が変わったときの ATTRIB も自身だけ(Linux と同じ)。

見張っている人がいなければ(`inotify::active()`)、出来事を作る手間を省く。

## Linux との違い:inode ではなくパスを見張る

Linux の inotify は inode に印をつけるので、ハードリンクの別の名前から書いても、見張りに届く。Pi-OS はリンクを解決した**絶対パス**で見張る:

- 開いたファイルは、開いたときのパス(リンクを解決したもの。`OpenFile::path`)で知らせる。開いたあとで名前が変わると、古いパスで知らせてしまう
- 見張っているディレクトリ(やその上)を移したときは、見張りのパスを書き換えて追いかける
- 別の名前(ハードリンク)からの変化は届かない

ファイルシステムごとに inode の番号を持たないもの(initramfs、procfs など)もあるので、どのファイルシステムでも同じように動くパスを選んだ。

## 確かめたこと

- ホスト:出来事の振り分け(自身と親)、まとめ、IN_ONESHOT、rm_watch と IN_IGNORED、名前の詰め方と小さすぎる読み出し、あふれ、rename での見張りの追いかけ。システムコール:作る・書く・閉じる・名前を変える・属性・消す、ファイル自身の見張り、引数の検査、FIONREAD
- 互換テスト `inotify`:Linux と同じ出力
- 結合テスト(両方の BSP):`/bin/inotify`
