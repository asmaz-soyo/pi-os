# フェーズ3-32 reboot(再起動と電源断)

これまで Pi-OS を終わらせるには、最後のシェルを exit するしかなかった。reboot(2) を足し、BusyBox の `reboot` / `poweroff` / `halt` を入れた。

```text
pi-os:/$ busybox reboot -f
reboot: Restart
devicetree: 62 nodes, RAM 0x40000000..0x48000000 (128 MiB)
...
Pi-OS booting on qemu-virt
...
pi-os:/$ busybox poweroff -f
reboot: PowerOff
```

(スナップショット `qemu-virt-reboot`。QEMU は 1 回目の `reboot -f` で起動し直し、2 回目の起動の `poweroff -f` で終了コード 0 で終わる)

## reboot(2) の引数

```c
reboot(0xfee1dead, 672274793, LINUX_REBOOT_CMD_RESTART, NULL);
```

1 つ目と 2 つ目は **マジックナンバー**。間違って呼んで機械が止まるのを防ぐための合言葉で、2 つ目は Linus Torvalds と娘たちの誕生日(0x28121969 など)の 4 つのどれか。違えば EINVAL。

| コマンド | 値 | Pi-OS |
| --- | --- | --- |
| HALT | 0xcdef0123 | 止まる |
| POWER_OFF | 0x4321fedc | 電源を切る |
| RESTART / RESTART2 | 0x01234567 / 0xa1b2c3d4 | 再起動 |
| CAD_ON / CAD_OFF | 0x89abcdef / 0 | Ctrl-Alt-Del の扱いを決めるだけ。何もしない |

root だけ(Linux の CAP_SYS_BOOT)。マジックを見る前に EPERM を返す。

## 止め方はボードが決める

```text
reboot(2) ── power::decode ── sync ── power::perform ── boot の power::<B>
                                                         ├ Halt / PowerOff → exit(0)
                                                         └ Restart → Board::reset
```

- **コア**(`kernel/src/power.rs`):引数を読み解き、ファイルシステムの変更をディスクに書いてから(下を見る)、boot が登録した関数に渡す
- **停止と電源断**:QEMU 用のビルドはセミホスティングで終わる(終了コード 0)。実機は止まる(Pi 3B はソフトで電源を切れない)
- **再起動**:
  - qemu-virt:PSCI の SYSTEM_RESET(CPU_ON と同じく hvc で呼ぶ)。QEMU はカーネルを読み直して起動し直す。ディスクはそのまま
  - raspi3:電源管理ブロック(PM)の **ウォッチドッグ**。決めた時間のうちに書き直さないとチップをリセットする仕掛けなので、短い時間(10 tick、約 160µs)を書いて放っておく(Linux の bcm2835_wdt と同じ)。小さなドライバ `drivers/bcm2835-pm` にした。QEMU の raspi3b でも起動し直すことを確かめた

## Linux と違うところ

- **sync する**:Linux の reboot(2) はディスクに書かない(`reboot -f` の前に sync するのは、使う人か init の仕事)。Pi-OS は init がカーネルの中にあって後片付けをする人がいないので、システムコールの中で書く
- **`-f` が要る**:BusyBox の `reboot` は、`-f` が無いと PID 1(init)にシグナルを送って任せる(SIGTERM で再起動、SIGUSR2 で電源断)。Pi-OS の init は `/etc/init.rc` を順に動かすカーネルの中のループで、ずっといる PID 1 はいないので、`-f` で reboot(2) を直接呼ぶ

## 確かめたこと

- ホストのテスト:マジックとコマンドの読み解き(4 つの 2 つ目のマジック、CAD は何もしない、知らないコマンドは EINVAL)、root でなければ EPERM、ウォッチドッグのレジスタへの書き方(合言葉 0x5a、ほかのビットを残す)
- スナップショット `qemu-virt-reboot`:再起動して起動し直し、電源断で終わる
- 手で:QEMU の raspi3b で `busybox reboot -f` のあと起動し直す
