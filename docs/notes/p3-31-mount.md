# フェーズ3-31 mount と umount

これまでマウントは起動時にカーネルが決めるだけで、動いている間には変えられなかった。mount(2) と umount2(2) を足し、BusyBox の `mount` / `umount` を入れた。

```text
# cat /proc/filesystems
nodev	proc
	ext2
	ext3
	vfat
nodev	tmpfs
# umount /boot; ls /boot
# mount /dev/vda1 /boot; grep boot /proc/mounts
/dev/vda1 /boot vfat rw 0 0
# mount -t ext2 /dev/vda2 /tmp
mount: mounting /dev/vda2 on /tmp failed: Resource busy
```

## 1. マウントの表をロックに入れる

VFS(`Vfs`)は全プロセスで `Arc<Vfs>` として共有している。これまでの `mount(&mut self)` は、共有する前の起動時にしか呼べなかった。表を `SpinLock<Vec<Mount>>` に入れ、`&self` で足したり外したりできるようにした。

```rust
fn resolve<'a>(&self, path: &'a str) -> Result<(Arc<dyn FileSystem>, &'a str), Errno>
```

パスを引く `resolve` は、ファイルシステムを `&dyn FileSystem`(表を借りる)ではなく `Arc` の複製で返す。ロックを持つのは表を引く間だけで、ファイルシステムの操作(ディスクを読む、眠る)の間は持たない。sync や commit も、表を写してから順に呼ぶ。マウントや外したあとは、dentry キャッシュを空にする(古い名前を返さないため)。

## 2. ファイルシステムの種類の登録表

mount は種類の名前(`-t ext2`)で、ファイルシステムを開く関数を引く。Linux の `register_filesystem` と同じ形(`kernel/src/fs/types.rs`)。

| 種類 | nodev | 開き方 | 登録するところ |
| --- | --- | --- | --- |
| proc | ○ | Procfs | カーネル |
| ext2, ext3 | | `source` のブロックデバイスを Ext2 で開く(ジャーナルも扱える) | カーネル |
| vfat | | 同じく Fat32 で(`fat32` feature のときだけ) | カーネル |
| tmpfs | ○ | 中身を物理ページに置く | boot |

tmpfs は物理ページの割り当て(boot が持つ)を使うので、カーネルのコアには置けない。boot が起動時に登録する。この表から `/proc/filesystems` を作る。BusyBox の `mount` は `-t` を省くと、ここの nodev でない種類を順に試す。ext2 と ext3 はスーパーブロックの印(0xEF53)を見て、FAT32 の中身なら EINVAL で断る。そのため `mount /dev/vda1 /boot` は vfat で開ける。

ブロックデバイスを名前で引けるように、boot は MBR のパーティションを `vda1`、`vda2` として登録するようにした(`/dev/vda1` としても見える)。

## 3. システムコール

- **mount(source, target, fstype, flags, data)**:root だけ(EPERM)。マウント先はディレクトリ(ENOENT、ENOTDIR)。知らない種類は ENODEV。もうマウントしているブロックデバイスは EBUSY(同じ ext2 を 2 つ開くと、互いの書き込みを知らずに壊すため。Linux はスーパーブロックを共有して許す)。`MS_REMOUNT`(`mount -o remount`)は受け付けて何もしない。bind と move はまだない(EINVAL)。`data`(オプションの文字列)は見ない
- **umount2(target, flags)**:root だけ。マウントポイントでなければ EINVAL。ルートと、下にまだマウントがあるものは EBUSY。外す前にコミットと sync をする

Linux は、開いているファイルがあると umount を EBUSY にする。Pi-OS はまだ数えていない。開いたままのファイルは、外したあとも読み書きできる(ファイルシステムは Arc で生きている)。

## 見つかったこと

- **マウント先のディレクトリが無かった**:起動時のマウントはディレクトリが無くてもでき、`readdir` がマウントポイントを項目として見せていた。そのため `umount /boot` のあと `/boot` が消え、mount し直せなかった。ディスクのルートに `/boot`、`/dev`、`/proc`、`/tmp` の空のディレクトリを作るようにした(xtask)
- **mkdir の EEXIST**:BusyBox の `mkdir -p /tmp/m` は `/` から順に mkdir し、EEXIST なら次へ進む。読み出し専用の initramfs(raspi3 のルート)は、もうある `/` にも EROFS を返していた。Linux と同じく、もうあれば先に EEXIST を答えるようにした
- **pty のテストがときどき落ちた**:閉じた pty の番号を、同時に動くほかのテストがすぐ使うことがあった。「番号に何もない」ではなく「閉じた pty が残っていない」を確かめるようにした

## 確かめたこと

- ホストのテスト:共有した Vfs のマウントと取り外し(下のものが隠れて戻る、EBUSY、EINVAL)、mount と umount2 の権限と誤り、`/proc/filesystems`、読み出し専用での mkdir の EEXIST
- 結合テスト:tmpfs をマウントして書き、外すと消える(両方の BSP)。`/boot` を外してマウントし直す。`-t` なしで vfat が選ばれ、ルートのデバイスをもう一度マウントすると busy(qemu-virt)
- スナップショット `qemu-virt-minimal`:fat32 を外したカーネルでは、`/proc/filesystems` に vfat が無い
