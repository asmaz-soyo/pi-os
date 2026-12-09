//! QEMU `-M virt` 用のカーネルイメージ。
//!
//! BSP は「どのドライバをどのアドレスで使うか」の配線だけを持つ。
//! 初期化の順番などの共通の処理は `boot` クレートにある。
#![no_std]
#![no_main]
#![feature(custom_test_frameworks)]
#![test_runner(ktest::runner)]
#![reexport_test_harness_main = "test_main"]

use boot::device_va;
use core::ops::Range;
use gicv2::GicV2;
use hal::mmio::MmioRegion;
use kernel::sync::SpinLock;
use pl011::Pl011;
use pl061::Pl061;

// アドレスは QEMU の hw/arm/virt.c より
/// PL011 UART(コンソール)
const UART_PHYS: usize = 0x0900_0000;
/// PL011 のクロック(virt の apb-pclk)
const UART_CLOCK_HZ: u32 = 24_000_000;
/// GICv2 のディストリビュータ(割り込みの振り分け)
const GICD_PHYS: usize = 0x0800_0000;
/// GICv2 の CPU インターフェース(コアごとの受け取り)
const GICC_PHYS: usize = 0x0801_0000;
/// PL061 GPIO(電源ボタンが GPIO 3)。割り込みは SPI 7 = INTID 39
const GPIO_PHYS: usize = 0x0903_0000;
/// 電源ボタンの GPIO の番号(QEMU モニタの system_powerdown で押される)
const POWER_BUTTON: u32 = 3;

// SAFETY: 各アドレスは virt のデバイス。この static 以外から同じ領域を触らない
// (UART の IMSC と ICR だけは、下の UART_IRQ_REGS が触る)
static UART: SpinLock<Pl011<MmioRegion>> =
    SpinLock::new(Pl011::new(unsafe { MmioRegion::new(device_va(UART_PHYS)) }));
/// UART の割り込みのマスク(IMSC)とクリア(ICR)だけを触る窓口。割り込みのハンドラから使うので、
/// コンソール(`UART`)のロックとは別にする
// SAFETY: 同じ UART のレジスタだが、こちらは IMSC と ICR だけ、`UART` は送受信のレジスタだけを触る
static UART_IRQ_REGS: SpinLock<MmioRegion> =
    SpinLock::new(unsafe { MmioRegion::new(device_va(UART_PHYS)) });
static INTC: SpinLock<GicV2<MmioRegion>> = SpinLock::new(GicV2::new(
    unsafe { MmioRegion::new(device_va(GICD_PHYS)) },
    unsafe { MmioRegion::new(device_va(GICC_PHYS)) },
));
/// SGI を送る(GICD_SGIR に書く)だけの窓口。割り込みのハンドラからも使うので、`INTC` のロックとは別
// SAFETY: 同じ GICD だが、こちらは GICD_SGIR だけを触る
static SGI_REGS: SpinLock<MmioRegion> =
    SpinLock::new(unsafe { MmioRegion::new(device_va(GICD_PHYS)) });

static GPIO_CTRL: SpinLock<Pl061<MmioRegion>> =
    SpinLock::new(Pl061::new(unsafe { MmioRegion::new(device_va(GPIO_PHYS)) }));

struct Board;

impl boot::Board for Board {
    const NAME: &'static str = "qemu-virt";
    /// `-m 128M` の RAM(デバイスツリーがないときだけ使う)
    const RAM: Range<u64> = 0x4000_0000..0x4800_0000;
    /// QEMU は ELF のカーネルには x0 で DTB を渡さず、RAM の先頭に置く(カーネルの手前に収まるとき)
    const DTB_AT: Option<usize> = Some(0x4000_0000);
    /// GIC(0x0800_0000〜)、PL011(0x0900_0000)、virtio-mmio(0x0a00_0000〜)を含む範囲
    #[allow(clippy::single_range_in_vec_init)] // 範囲の一覧(たまたま1つ)
    const DEVICES: &'static [Range<u64>] = &[0x0800_0000..0x0a00_4000];
    /// virtio-mmio の枠と割り込みは、デバイスツリーから(GIC の書き方)
    fn irq_from_devicetree(cells: &[u32]) -> Option<u32> {
        gicv2::irq_from_devicetree(cells)
    }
    /// EL1 物理タイマ(PPI 14 = INTID 30)
    const TIMER_IRQ: u32 = 30;

    type Console = Pl011<MmioRegion>;
    type Intc = GicV2<MmioRegion>;

    fn console() -> &'static SpinLock<Self::Console> {
        &UART
    }

    fn intc() -> &'static SpinLock<Self::Intc> {
        &INTC
    }

    /// PSCI の CPU_ON(MPIDR の Aff0 がコアの番号)
    fn start_cpu(cpu: usize, entry: hal::addr::PhysAddr) -> bool {
        arch_aarch64::cpu::psci_cpu_on(cpu as u64, entry.0, cpu as u64) == 0
    }

    /// SGI 0(番号もそのまま 0)
    const IPI_IRQ: Option<u32> = Some(0);

    /// PSCI の SYSTEM_RESET(QEMU はカーネルを読み直して起動し直す。ディスクはそのまま)
    fn reset() -> ! {
        arch_aarch64::cpu::psci_system_reset()
    }

    fn send_ipi(cpu: usize) {
        gicv2::send_sgi(&mut *SGI_REGS.lock_irqsave(), 0, cpu);
    }

    fn init_devices() {
        UART.lock().init(UART_CLOCK_HZ, 115_200);
        INTC.lock().init();
        GPIO_CTRL.lock().enable_rising_edge(POWER_BUTTON);
    }

    const GPIO_IRQ: Option<u32> = Some(39);

    /// PL011 は SPI 1(GIC の番号で 33)
    const UART_IRQ: Option<u32> = Some(33);

    fn uart_rx_irq(on: bool) {
        pl011::set_rx_interrupt(&mut *UART_IRQ_REGS.lock(), on);
    }

    fn gpio_take_pending() -> u32 {
        GPIO_CTRL.lock().take_pending()
    }

    /// PL061 の線は 8 本
    fn gpio_set_edge(line: usize, edge: hal::gpio::Edge) -> bool {
        if line >= 8 {
            return false;
        }
        GPIO_CTRL.lock_irqsave().set_edge(line as u32, edge);
        true
    }
}

/// `arch_aarch64::boot` の `_start` から呼ばれる。`dtb` はデバイスツリーの物理アドレス。
#[unsafe(no_mangle)]
extern "C" fn kernel_main(dtb: usize) -> ! {
    boot::init::<Board>(dtb);

    #[cfg(test)]
    test_main();

    kernel::kmain(<Board as boot::Board>::NAME);
    boot::run_init();
    boot::run_demos(cfg!(feature = "panic-demo"), cfg!(feature = "fault-demo"));
    boot::shutdown(0)
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    boot::panic(info)
}

#[cfg(test)]
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    ktest::panic(info)
}

#[cfg(test)]
mod tests {
    ktest::common_tests!();

    #[test_case]
    fn df_reports_the_disk() {
        // statfs:ルート(ext3)と /boot(FAT32)の大きさ
        assert_eq!(
            boot::run_program("/bin/df", &[b"df", b"/", b"/boot"]),
            Ok(0)
        );
    }

    #[test_case]
    fn cpython_runs_from_the_disk() {
        let argv: [&[u8]; 2] = [b"python3", b"/usr/share/pi-os/hello_cpython.py"];
        assert_eq!(boot::run_program("/usr/bin/python3", &argv), Ok(7));
    }

    #[test_case]
    fn uv_runs_from_the_disk() {
        // uv(user/third_party/uv)は大きい(36MB)ので、ディスクにだけ入れる
        let script = b"/usr/bin/uv --version | grep -q '^uv 0.13.10 '";
        let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
        assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
    }

    #[test_case]
    fn uv_finds_the_python_on_the_disk() {
        // uv は PATH の python3 を子として動かして問い合わせ、OS(uname)と libc(動的リンカ)を確かめる。
        // ディスクの CPython は musl の動的リンク(uv が配る Python と同じ形)
        let script = b"export HOME=/tmp/uv-find; mkdir -p $HOME
            test \"$(/usr/bin/uv python find)\" = /usr/bin/python3";
        let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
        assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
    }

    #[test_case]
    fn uv_makes_a_venv_and_runs_python_in_a_project() {
        // ネットワークを使わない通し:仮想環境を作り、プロジェクトを作って uv run する。
        // uv run は子の PATH を変えるので fork + exec(コピーオンライト)、子を待つのは pidfd と
        // epoll、exec の失敗の知らせは SEQPACKET、プロセスグループも使う
        let script = b"export HOME=/tmp/uv-run; mkdir -p $HOME; cd $HOME
            uv venv --python /usr/bin/python3 v >/dev/null 2>&1 || exit 3
            test \"$(v/bin/python -c 'import sys; print(sys.prefix)')\" = $HOME/v || exit 4
            uv init demo --no-package --no-workspace --vcs none --python /usr/bin/python3 >/dev/null 2>&1 || exit 5
            cd demo
            test \"$(uv run --offline python -c 'print(6 * 7)' 2>/dev/null)\" = 42 || exit 6
            uv run --offline nonexistent-command 2>&1 | grep -q 'No such file or directory' || exit 7";
        let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
        assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
    }

    #[test_case]
    fn txiki_js_runs_from_the_disk() {
        // txiki.js(QuickJS + libuv):libuv のイベントループのタイマ、スレッドのプールでのファイルの
        // 読み込み、/dev/urandom の乱数。mimalloc は大きく mmap するので、デマンドページングが要る
        let script = b"cat > /tmp/t.js <<'JS'
const f = await tjs.open('/etc/motd', 'r');
const n = await f.read(new Uint8Array(64));
await f.close();
const r = crypto.getRandomValues(new Uint8Array(8));
await new Promise((ok) => setTimeout(ok, 50));
console.log('tjs', n > 0, r.some((b) => b != 0));
JS
            test \"$(/usr/bin/tjs run /tmp/t.js)\" = 'tjs true true'";
        let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
        assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
    }

    #[test_case]
    fn node_js_and_npm_run_from_the_disk() {
        // Node.js はビルドに数時間かかるので、置いてあるとき(target/node/node)だけディスクに入る。
        // なければ何もしない(CI)。npm は TMPDIR にコンパイルのキャッシュを置くので、HOME と同じ所にして、
        // 終わったらまとめて消す(/tmp はメモリの上)
        // ICU(Intl):数の区切り、日付の書き方、並べる順がその言語の決まりになる(exit 7〜9)
        let script = b"test -x /usr/bin/node || exit 0
            test \"$(node -e 'console.log(require(\"crypto\").createHash(\"sha256\").update(\"pi\").digest(\"hex\").slice(0, 8))')\" = 85b42e17 || exit 3
            test \"$(node -p 'new Intl.NumberFormat(\"de-DE\").format(1234567.891)')\" = 1.234.567,891 || exit 7
            test \"$(node -p 'new Date(0).toLocaleDateString(\"ja-JP\", {timeZone: \"UTC\"})')\" = 1970/1/1 || exit 8
            test \"$(node -p 'new Intl.Collator(\"de\").compare(\"\\u00e4\", \"z\")')\" = -1 || exit 9
            export HOME=/tmp/npm-home TMPDIR=/tmp/npm-home; mkdir -p $HOME/app; cd $HOME/app
            npm --version | grep -q '^11\\.' || exit 4
            npm init -y > /dev/null || exit 5
            grep -q '\"name\": \"app\"' package.json || exit 6
            cd /; rm -rf $HOME";
        let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
        assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
    }

    #[test_case]
    fn the_fat32_partition_of_the_disk_is_mounted_on_boot() {
        assert_eq!(boot::run_program("/bin/bootread", &[b"bootread"]), Ok(0));
    }

    #[test_case]
    fn the_ext2_partition_of_the_disk_is_the_root() {
        assert_eq!(boot::run_program("/bin/ext2read", &[b"ext2read"]), Ok(0));
    }

    #[test_case]
    fn the_uart_receive_interrupt_is_registered() {
        // PL011 は SPI 1(GIC の番号で 33)。端末の入力は、この割り込みで待っているタスクを起こす
        let counts = kernel::irq::IRQS.counts();
        assert!(
            counts
                .iter()
                .any(|&(irq, name, _)| irq == 33 && name == "uart"),
            "{counts:?}"
        );
    }

    #[test_case]
    fn the_device_tree_from_qemu_gives_the_ram_and_the_virtio_slots() {
        // QEMU が RAM の先頭に置いた DTB を読む。RAM は -m 128M、virtio-mmio の枠は 32 個
        let fdt = boot::device_tree().expect("QEMU virt puts a DTB at the start of RAM");
        assert_eq!(boot::ram(), 0x4000_0000..0x4800_0000);
        assert_eq!(fdt.compatible("virtio,mmio").count(), 32);
        assert_eq!(
            fdt.find_path("/chosen")
                .and_then(|c| c.property_str("stdout-path")),
            Some("/pl011@9000000")
        );
    }

    #[test_case]
    fn the_virtio_network_card_is_found_as_eth0() {
        // QEMU の既定の MAC アドレスは 52:54:00:12:34:56
        assert_eq!(
            kernel::net::dev::mac_of("eth0"),
            Some([0x52, 0x54, 0x00, 0x12, 0x34, 0x56])
        );
    }

    /// eth0(インターフェース 1)が DHCP でアドレスをもらうまで待つ(3 秒まで)
    fn wait_for_dhcp() -> Option<kernel::net::inet::Ipv4Address> {
        for _ in 0..300 {
            if let Some(a) = kernel::net::inet::ipv4_of(1) {
                return Some(a);
            }
            kernel::sched::sleep_until(kernel::time::now_ns() + 10_000_000);
        }
        None
    }

    #[test_case]
    fn eth0_gets_its_address_gateway_and_dns_by_dhcp() {
        use kernel::net::inet::Ipv4Address;
        // QEMU のユーザーモードのネットワークが配る値
        assert_eq!(wait_for_dhcp(), Some(Ipv4Address::new(10, 0, 2, 15)));
        assert_eq!(
            kernel::net::inet::dns_of(1),
            [Ipv4Address::new(10, 0, 2, 3)]
        );
    }

    #[test_case]
    fn the_boot_partition_can_be_unmounted_and_mounted_again() {
        // /dev/vda1 は FAT32(/boot)、/dev/vda2 は ext2(ルート)。-t を省くと、BusyBox は
        // /proc/filesystems の種類を順に試す(ext2 と ext3 は中身を見て断り、vfat で開ける)
        let script = b"test -e /boot/config.txt || exit 3
            umount /boot && test ! -e /boot/config.txt || exit 4
            mount /dev/vda1 /boot && test -e /boot/config.txt || exit 5
            grep -q '^/dev/vda1 /boot vfat ' /proc/mounts || exit 6
            mkdir -p /tmp/again; mount /dev/vda2 /tmp/again 2>/dev/null && exit 7
            mount -t ext2 /dev/vda2 /tmp/again 2>&1 | grep -q busy";
        let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
        assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
    }

    #[test_case]
    fn eth0_gets_an_ipv6_address_by_slaac() {
        // QEMU のユーザーモードのネットワークは、ルーター要請に広告(プレフィックス fec0::/64)で答える。
        // アドレスはプレフィックスと、MAC 52:54:00:12:34:56 から作る EUI-64
        let want =
            kernel::net::inet::Ipv6Address::new(0xfec0, 0, 0, 0, 0x5054, 0x00ff, 0xfe12, 0x3456);
        let mut got = None;
        for _ in 0..500 {
            got = kernel::net::inet::ipv6_of(1);
            if got.is_some() {
                break;
            }
            kernel::sched::sleep_until(kernel::time::now_ns() + 10_000_000);
        }
        assert_eq!(got, Some(want));
    }

    #[test_case]
    fn tcp_reaches_the_outside_through_virtio_net() {
        assert!(wait_for_dhcp().is_some());
        // QEMU の guestfwd で、10.0.2.100:7 への接続はホストの `cat` につながる(エコーサーバー)
        let script = b"test \"$(echo hello through virtio-net | nc 10.0.2.100 7)\" = \"hello through virtio-net\"";
        let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
        assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
    }

    #[test_case]
    fn own_tcp_talks_to_the_host_through_virtio_net() {
        assert!(wait_for_dhcp().is_some());
        // 相手は QEMU の slirp(ホストの cat につながる)。smoltcp とも自作とも違う、3 つ目の TCP の実装
        let script = b"echo own > /proc/sys/net/pios/tcp && test \"$(echo hello own tcp through virtio-net | nc 10.0.2.100 7)\" = \"hello own tcp through virtio-net\"";
        let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
        let r = boot::run_program("/bin/busybox", &argv);
        kernel::net::inet::set_default_tcp(b"smoltcp").unwrap();
        assert_eq!(r, Ok(0));
    }

    #[test_case]
    fn musl_resolves_names_with_the_dns_server_from_dhcp() {
        assert!(wait_for_dhcp().is_some());
        // /etc/resolv.conf は /proc/pios/resolv.conf へのリンク(DHCP でもらった DNS サーバー)
        let script = b"test \"$(cat /etc/resolv.conf)\" = \"nameserver 10.0.2.3\" && resolve localhost | grep -qx 127.0.0.1";
        let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
        assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
    }

    #[test_case]
    fn eth0_frames_are_recorded_as_pcap_starting_with_dhcp_discover() {
        assert!(wait_for_dhcp().is_some());
        // ファイルを 16 進の文字列にして、`at 位置 長さ` でバイトを取り出す(1 バイト = 2 文字)。
        // 頭の 24 バイトのあとが最初のフレーム(16 バイトの記録の頭 + Ethernet のフレーム)。
        // 最初の poll で、smoltcp はまず IPv6 のルーター要請(SLAAC。宛先 33:33:00:00:00:02、種類 IPv6、
        // 70 バイト)を出し、次に DHCP の DISCOVER(宛先はブロードキャスト、種類は IPv4、UDP の 68 番から
        // 67 番)を出す。2 つ目のフレームは 24 + 16 + 70 + 16 = 126 バイト目から
        let script = b"h=$(hexdump -v -e '1/1 \"%02x\"' /proc/pios/net/eth0.pcap); at() { echo ${h:$(($1 * 2)):$(($2 * 2))}; }; \
            test $(at 0 4) = d4c3b2a1 && test $(at 20 1) = 01 && \
            test $(at 40 6) = 333300000002 && test $(at 52 2) = 86dd && \
            test $(at 126 6) = ffffffffffff && test $(at 138 2) = 0800 && test $(at 160 4) = 00440043";
        let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
        assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
    }

    #[test_case]
    fn received_frames_raise_the_virtio_net_interrupt() {
        // DHCP の答え(OFFER、ACK)を受け取ったときに割り込みが来て、/proc/interrupts で数えられている
        assert!(wait_for_dhcp().is_some());
        let script = b"set -- $(grep virtio-net /proc/interrupts) && test $2 -gt 0";
        let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
        assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
    }

    #[test_case]
    fn virtio_disk_is_readable_and_writable_through_dev_vda() {
        assert_eq!(boot::run_program("/bin/diskread", &[b"diskread"]), Ok(0));
    }
}
