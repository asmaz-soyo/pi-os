# フェーズ3-30 GPIO のエッジを選ぶ(svcman の `edge = "falling"`)

計画書の「割り込み駆動」のアプリの例は `trigger = { gpio = 17, edge = "falling" }` だった。これまでは立ち上がりのエッジしか選べなかった。rising / falling / both を選べるようにした。

```toml
[service.button]
exec = "/bin/hello"
trigger = { gpio = 3, edge = "falling" }
max_runs = 1
```

## エッジとは

ボタンを押すと、線の電圧が変わる。

```text
        押す          離す
          ┌────────────┐
High      │            │
Low  ─────┘            └─────
        立ち上がり    立ち下がり
        (rising)      (falling)
```

プルアップ(ふだんは High)のボタンなら、押した瞬間は **立ち下がり**。どちらで割り込むかは回路で決まるので、ソフトから選べる必要がある。

QEMU virt の電源ボタン(PL061 の線 3)は、押すと High になり、100ms 後に Low に戻る。立ち下がりにすると、押してから 100ms 後に動く。

## 道すじ

```text
svcman ── open("/dev/gpio/3") ── write("falling") ──▶ GpioFile::write
                                                      │ Edge::parse
                                                      ▼
                                       GPIO.edge_setter(3, Falling)   ← boot が登録
                                                      │
                                       Board::gpio_set_edge            ← BSP(qemu-virt)
                                                      │
                                       Pl061::set_edge(3, Falling)     ← ドライバ
```

- **書き込みで選ぶ**:Linux の `/sys/class/gpio/gpioN/edge` と同じく、名前を書く。ioctl を作るより、シェルから `echo falling > /dev/gpio/3` で試せる
- **コアはハードウェアを知らない**:カーネルのコア(`kernel/src/gpio.rs`)は名前を `hal::gpio::Edge` にして、登録された関数に渡すだけ。どのコントローラのどのレジスタかは BSP とドライバが持つ(ポート&アダプター)。決められないボード(raspi3 は GPIO の割り込みをまだ配線していない)や線は EIO、知らない名前は EINVAL
- **PL061 のレジスタ**:`GPIOIBE`(1 = 両方のエッジ)と `GPIOIEV`(1 = 立ち上がり。IBE の線では見ない)。どちらもすべての線をまとめたレジスタなので、ドライバが線ごとの設定(`both`、`rising`)を覚えておき、毎回まとめて書く。設定を変えたときに要因が立つことがあるので、`GPIOIC` で消してから割り込みを通す

## svcman

`edge` は書かなければ rising(これまでと同じ)。エッジを決められなかったサービスは、設定どおりに動かせないので見張らない(「watching」に数えない)。

## 確かめたこと

- ホストのテスト:エッジの名前(hal)、PL061 が線ごとの設定を保ってレジスタに書く、`/dev/gpio/N` への書き込み(登録した関数に渡る、知らない名前は EINVAL、決められなければ EIO)、svcman の設定の読み取り
- スナップショット `qemu-virt-gpio`:設定を `edge = "falling"` にして、QEMU のモニタで電源ボタンを押すと hello が動く
- 手で:`echo sideways > /dev/gpio/3` は Invalid argument、`echo both > /dev/gpio/9` は I/O error
