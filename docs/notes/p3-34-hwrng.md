# フェーズ3-34 ハードウェアの乱数

これまでの乱数(getrandom、/dev/urandom、AT_RANDOM)は xorshift64* で、種は起動からの時間だけだった。毎回ほぼ同じ値から始まり、出した値から次の値も割り出せる。暗号には使えなかった。

ハードウェアの乱数源から種をもらい、ChaCha20 で乱数を作るようにした(Linux の crng と同じ考え方)。

```text
random: seeded from virtio-rng
...
# hexdump -n 16 -C /dev/hwrng
00000000  67 35 b9 f9 59 5b e6 b9  66 61 ab 8c c8 2e f6 22  |g5..Y[..fa....."|
```

## 乱数源とドライバ

| ボード | 乱数源 | ドライバ |
| --- | --- | --- |
| qemu-virt | virtio-rng(QEMU に `-device virtio-rng-device`。中身はホストの /dev/urandom) | `drivers/virtio-rng` |
| raspi3 | BCM2835 の RNG(熱雑音。BCM2837 にもあり、QEMU の raspi3b も持つ) | `drivers/bcm2835-rng` |

- **virtio-rng** は virtio のなかでいちばん簡単。デバイスが書く記述子を 1 つ渡すと、乱数で埋めて used リングに返してくる。boot が virtio の種類 4 を見つけたら乱数源にする
- **BCM2835 の RNG** は 32 ビットずつ FIFO にためる。STATUS の上位 8 ビットが、たまっている数。動かし始めに 0x40000 個を捨てる(作り始めの乱数は質が悪い。Linux と同じ値)

カーネルのコアは乱数源を「読む関数」として受け取るだけ(`kernel::random::register_source`)。どのデバイスかはボードと boot が決める。

## ChaCha20 で作る

```text
ハードウェア ──(種:起動時と、1 分ごと)──▶ mix ──▶ 鍵(32 バイト)
                                                    │ ChaCha20
                                   ┌────────────────┴──────────────┐
                        ブロック 0:次の鍵            ブロック 1〜:出す乱数
```

- **ChaCha20** は、鍵とカウンタから 64 バイトずつ乱数のようなバイト列を作る(暗号の一種)。足し算・XOR・回転だけなので、表もハードウェアの支援も要らない。RFC 8439 の値と比べるテストを置いた
- **種を混ぜる**(mix):鍵に XOR で重ね、ChaCha20 を通して新しい鍵にする。種はハードウェアの 32 バイトと時刻。1 分たつと、次に乱数を出すときに足し直す
- **fast key erasure**:乱数を出すたびに、最初のブロックで鍵を作り直す。あとで今の鍵が漏れても、前に出した乱数は割り出せない

ハードウェアを読むのは遅いので、getrandom のたびには読まない。読むのは種のときだけで、そのあいだは CRNG のロックを持たない。

## 変えたところ

- getrandom:256 バイトで打ち切っていたのを、Linux と同じく 32MiB - 1 バイトまで一度に返す(4KiB ずつ写す)。flags は見ない(種は起動時にあるので待たない)
- `/dev/urandom`、`/dev/random`、AT_RANDOM:同じ乱数
- `/dev/hwrng`:ハードウェアの生のバイト(Linux と同じ名前。乱数源が無いボードには無い)
- 起動の表示:「random: seeded from virtio-rng」。BSP の `init_devices` で登録したもの(raspi3)はコンソールより前なので、boot がデバイスを見つけ終わってから出す

## 確かめたこと

- ホストのテスト:ChaCha20 が RFC 8439 の値と一致、同じ種なら同じ乱数、出すたびに鍵が変わる、種を足すと変わる、乱数源の登録と生の読み出し、getrandom の大きな要求、/dev/hwrng
- ドライバのテスト:virtio-rng の記述子(デバイスが書く 1 つ)と、書かれた長さだけ写すこと。BCM2835 の RNG の初期化と、FIFO を待って読むこと
- 結合テスト(両方の BSP):/dev/hwrng と /dev/urandom から 16 バイトずつ 2 回読み、違うこと
- スナップショット:起動の表示に乱数源が出る
