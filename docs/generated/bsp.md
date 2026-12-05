<!-- cargo xtask docs で生成。手で編集しない -->
# BSP の対応表

BSP は「どのドライバをどのアドレスで使うか」の配線だけを持つ。表の元は、各 BSP の `Cargo.toml`(使うドライバ)と `src/main.rs`(`impl boot::Board` と、アドレスなどの定数)。「(既定)」は、BSP が書かずに `boot::Board` の既定のものを使う項目。

## 使うドライバ

| ドライバ | qemu-virt | raspi3 |
| --- | --- | --- |
| `pl011` | ✓ | ✓ |
| `gicv2` | ✓ | — |
| `pl061` | ✓ | — |
| `bcm2835-pm` | — | ✓ |
| `bcm2835-rng` | — | ✓ |
| `bcm2836-local-intc` | — | ✓ |

## Board の定数と型

| 項目 | qemu-virt | raspi3 |
| --- | --- | --- |
| `NAME` | `"qemu-virt"` | `"raspi3"` |
| `RAM` | `0x4000_0000..0x4800_0000` | `0x0..0x3C00_0000` |
| `DTB_AT` | `Some(0x4000_0000)` | (既定) |
| `DEVICES` | `&[0x0800_0000..0x0a00_4000]` | `&[0x3F00_0000..0x4100_0000]` |
| `TIMER_IRQ` | `30` | `bcm2836_local_intc::CNTPNSIRQ` |
| `Console` | `Pl011<MmioRegion>` | `Pl011<MmioRegion>` |
| `Intc` | `GicV2<MmioRegion>` | `LocalIntc<MmioRegion>` |
| `IPI_IRQ` | `Some(0)` | `Some(bcm2836_local_intc::MAILBOX0_IRQ)` |
| `GPIO_IRQ` | `Some(39)` | (既定) |
| `UART_IRQ` | `Some(33)` | (既定) |

## BSP が書いた関数

| 関数 | qemu-virt | raspi3 |
| --- | --- | --- |
| `irq_from_devicetree` | ✓ | (既定) |
| `console` | ✓ | ✓ |
| `intc` | ✓ | ✓ |
| `start_cpu` | ✓ | ✓ |
| `reset` | ✓ | ✓ |
| `send_ipi` | ✓ | ✓ |
| `init_devices` | ✓ | ✓ |
| `uart_rx_irq` | ✓ | (既定) |
| `gpio_take_pending` | ✓ | (既定) |
| `gpio_set_edge` | ✓ | (既定) |

## アドレスなどの定数

### qemu-virt

| 名前 | 値 | 説明 |
| --- | --- | --- |
| `UART_PHYS` | `0x0900_0000` | PL011 UART(コンソール) |
| `UART_CLOCK_HZ` | `24_000_000` | PL011 のクロック(virt の apb-pclk) |
| `GICD_PHYS` | `0x0800_0000` | GICv2 のディストリビュータ(割り込みの振り分け) |
| `GICC_PHYS` | `0x0801_0000` | GICv2 の CPU インターフェース(コアごとの受け取り) |
| `GPIO_PHYS` | `0x0903_0000` | PL061 GPIO(電源ボタンが GPIO 3)。割り込みは SPI 7 = INTID 39 |
| `POWER_BUTTON` | `3` | 電源ボタンの GPIO の番号(QEMU モニタの system_powerdown で押される) |

### raspi3

| 名前 | 値 | 説明 |
| --- | --- | --- |
| `UART_PHYS` | `0x3F20_1000` | BCM2837 の UART0(PL011)。ペリフェラルはバスアドレス 0x7E00_0000 が物理 0x3F00_0000 に見える |
| `UART_CLOCK_HZ` | `48_000_000` | UART のクロック。ファームウェアの既定値(config.txt の init_uart_clock) |
| `RNG_PHYS` | `0x3F10_4000` | ハードウェアの乱数(RNG) |
| `PM_PHYS` | `0x3F10_0000` | 電源管理ブロック(PM)。ウォッチドッグで再起動する |
| `LOCAL_INTC_PHYS` | `0x4000_0000` | BCM2836 のローカルペリフェラル(コアごとの割り込みの振り分け) |
