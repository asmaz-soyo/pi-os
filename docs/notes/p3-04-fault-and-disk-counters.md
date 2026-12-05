# フェーズ3-04 ページフォールトとディスクの回数と時間

p3-03 で `time python3 -c 'print(1)'` のカーネル時間(sys)が大きいと分かった。その中身を分けるため、カーネルの中の出来事を数える表 `/proc/pios/counters` を作った。

## 数えるもの

| 出来事 | どこで | 量(amount) |
| --- | --- | --- |
| `page_fault` | 触ったら用意するページを用意した(`UserMemory::page_fault`) | ページ数 |
| `cow_fault` | コピーオンライトのページを写した(`UserMemory::write_fault`) | ページ数 |
| `disk_read` | ディスクから読んだ | セクタ数(512 バイト) |
| `disk_write` | ディスクに書いた | セクタ数 |

ディスクは、ドライバとキャッシュの **間** に `CountingDevice`(`kernel/src/block/mod.rs`)をはさんで数える。キャッシュに当たった読み込みは数えず、本当にデバイスまで行った分だけが出る。

```
 ファイルシステム → CachedDevice(256 セクタ) → CountingDevice → virtio-blk ドライバ
                                                  ↑ ここで回数・セクタ・時間
```

`CountingDevice` は `BlockDevice` のトレイトを持つものなら何でも包めるので、ホストのテストでは RAM ディスクを包んで確かめる(ポート&アダプター)。数はシステムコールの表と同じく、ロックのないアトミックな数で、どのコアからでも足せる。

## 見えたこと

```
$ echo 0 > /proc/pios/counters; time python3 -c 'print(1)'; cat /proc/pios/counters
real	0m 1.05s
user	0m 0.41s
sys	0m 0.63s
# event count amount total_us avg_us
page_fault 711 711 10860 15
cow_fault 0 0 0 0
disk_read 709 22688 208465 294
disk_write 0 0 0 0
```

- 2 回目の起動でも、ディスクから **約 11MB**(22688 セクタ)を読んでいる。キャッシュは 128KB しかなく、Linux のようなページキャッシュ(ファイルの中身をメモリに残す)がないので、毎回ディスクまで行く
- ディスクの時間は 0.21 秒、ページフォールトは 0.01 秒。sys 0.63 秒の残り(約 0.4 秒)は、読んだものを写す処理など、ほかの場所にある
- 1 回目は 1.23 秒と、さらに多い(Python のモジュールを初めて読む)

次のステップのイベントトレースで、残りの 0.4 秒がどこにあるかを時間の並びで見る。

## 確かめたこと

- ホストのテスト:表の回数・量・時間・数え直し、`CountingDevice` が読み込みの回数とセクタを数える、ページフォールトが数えられる、/proc/pios/counters がある
- QEMU の結合テスト(両方の BSP):数え直してから `ls` を動かすと、ページフォールトが増える。ディスクがあれば(qemu-virt)、ディスクの読み込みも増える
- スナップショット
