# フェーズ3-29 時計を合わせる(clock_settime / settimeofday)

Pi-OS には電池で動く時計(RTC)がないので、起動したときの実時間はビルドした時刻にしている。これまでは合わせる手段がなかった。clock_settime と settimeofday を足し、`date -s` で合わせられるようにした。

```text
# date -s @1000000000
Sun Sep  9 01:46:40 UTC 2001
# date +%s
1000000001
```

## 2 つの時計

| 時計 | 中身 | 合わせられるか |
| --- | --- | --- |
| CLOCK_MONOTONIC | 起動からの時間(カウンタ) | いいえ。止まらず、戻らない |
| CLOCK_REALTIME | ずれ + 起動からの時間 | はい(root だけ) |

合わせるとき、変えるのは **ずれ** だけ。起動からの時間はそのまま進むので、sleep やタイマー(MONOTONIC で測る)は時計を合わせても乱れない。ずれは符号付き(`AtomicI64`)にしたので、起動したときより前の時刻(極端には 1970 年のすぐあと)にも合わせられる。

```rust
pub struct RealtimeClock { offset: AtomicI64 }
// 実時間 = offset + 起動からの時間
// set(real, boot):offset = real - boot
```

## 実時間を使っていたところ

ビルド時刻の定数(`BOOT_EPOCH`)を直接足していたところを、すべてこの時計に通した。

- clock_gettime(CLOCK_REALTIME)
- ファイルの時刻(`Timespec::now`、ext2 の削除時刻)
- 実時間の期限の待ち(clock_nanosleep の TIMER_ABSTIME、futex の FUTEX_CLOCK_REALTIME)。期限を起動からの時間に直して待つ

最後の 1 つに気をつけたい。Linux では、実時間の期限で眠っている間に時計を合わせると、新しい時計で期限を見直す。Pi-OS は眠りに入るときに一度だけ直すので、眠っている間に合わせても期限は変わらない(今のところ、困るプログラムはない)。

## 権限

合わせられるのは実効 uid が 0 のときだけ(Linux の CAP_SYS_TIME)。ほかは EPERM。止まらない時計(MONOTONIC など)を指すと EINVAL、ナノ秒が 10 億以上(settimeofday はマイクロ秒が 100 万以上)も EINVAL。settimeofday のタイムゾーンの引数は、Linux でもほぼ使われないので読み捨てる。

## 確かめたこと

- ホストのテスト:ずれの計算(合わせたあとも進む、期限を起動からの時間に直す、起動より前の時刻)、root だけが合わせられる、MONOTONIC と範囲外のナノ秒は EINVAL
- 結合テスト:`date -s @1000000000` のあと `date +%s` が 1000000000 から進み、そのとき作ったファイルの時刻も 2001 年になる(最後に元の時刻へ戻す)
