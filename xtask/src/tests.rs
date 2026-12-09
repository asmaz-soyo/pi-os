use super::*;

fn displays(plan: &[Step]) -> Vec<String> {
    plan.iter().map(Step::to_string).collect()
}

fn build(krate: &str) -> String {
    format!("cargo build -p {krate} --target aarch64-unknown-none")
}

fn clippy(krate: &str) -> String {
    format!("cargo clippy -p {krate} --target aarch64-unknown-none -- -D warnings")
}

const ALL_TARGET: [&str; 11] = [
    "hal",
    "kernel",
    "pl011",
    "virtio-blk",
    "pl061",
    "arch-aarch64",
    "userland",
    "boot",
    "ktest",
    "bsp-qemu-virt",
    "bsp-raspi3",
];
const EXCLUDES: &str = "--exclude userland --exclude boot --exclude ktest \
                        --exclude bsp-qemu-virt --exclude bsp-raspi3";
const VIRT_ARGS: &str = "-M virt -cpu cortex-a53 -smp 4 -m 128M -nic none -nographic -semihosting \
    -global virtio-mmio.force-legacy=false -drive file=target/virt-disk.img,if=none,format=raw,id=hd0 \
    -device virtio-blk-device,drive=hd0 -netdev user,id=net0,guestfwd=tcp:10.0.2.100:7-cmd:cat -device virtio-net-device,netdev=net0 -device virtio-rng-device";
/// cargo の runner は bsp/qemu-virt から QEMU を起動するので、ディスクの場所が変わる
const VIRT_RUNNER_ARGS: &str = "-M virt -cpu cortex-a53 -smp 4 -m 128M -nic none -nographic -semihosting \
    -global virtio-mmio.force-legacy=false \
    -drive file=../../target/virt-disk.img,if=none,format=raw,id=hd0 -device virtio-blk-device,drive=hd0 \
    -netdev user,id=net0,guestfwd=tcp:10.0.2.100:7-cmd:cat -device virtio-net-device,netdev=net0 -device virtio-rng-device";
const MAKE_DISK: &str = "make disk target/virt-disk.img";
const RASPI3_ARGS: &str = "-M raspi3b -nographic -semihosting";
/// 実機用のビルド(セミホスティングなし、別の target ディレクトリ)
const HW_BUILD: &str = "cargo build -p bsp-raspi3 --target aarch64-unknown-none \
    --no-default-features --features full --target-dir target/hw";
const KERNEL8_IMG: &str = "llvm-objcopy -O binary target/hw/aarch64-unknown-none/debug/bsp-raspi3 \
    target/hw/kernel8.img";

fn host_test() -> String {
    format!("cargo test --workspace {EXCLUDES}")
}

/// 選べる機能を外したカーネルのホストのテスト
const MINIMAL_HOST_TEST: &str = "cargo test -p kernel --lib --no-default-features";

fn qemu_test(krate: &str, args: &str) -> String {
    format!(
        "CARGO_TARGET_AARCH64_UNKNOWN_NONE_RUNNER='timeout 300 qemu-system-aarch64 {args} -kernel' \
         cargo test -p {krate} --target aarch64-unknown-none"
    )
}

/// スナップショットのときに打つ入力:(この文字列が出たら, これを打つ)の並び
fn script() -> String {
    format!("{:?}", SHELL_SCRIPT)
}

fn snapshot(name: &str, exit: i32, krate: &str, args: &str) -> String {
    format!(
        "snapshot tests/snapshots/{name}.txt (exit {exit}, script {}) <= timeout 30 \
         qemu-system-aarch64 {args} -kernel target/aarch64-unknown-none/debug/{krate}",
        script()
    )
}

fn build_demo(krate: &str, demo: &str) -> String {
    format!("cargo build -p {krate} --target aarch64-unknown-none --features {demo}-demo")
}

fn all_builds() -> Vec<String> {
    let mut v: Vec<String> = ALL_TARGET.iter().map(|k| build(k)).collect();
    v.push(HW_BUILD.to_string());
    v.push(KERNEL8_IMG.to_string());
    v
}

// ---- parse ----

#[test]
fn parses_each_subcommand() {
    assert_eq!(parse(&["build"]), Ok(Task::Build));
    assert_eq!(parse(&["test"]), Ok(Task::Test(TestKind::Host)));
    assert_eq!(parse(&["ci"]), Ok(Task::Ci));
}

#[test]
fn run_defaults_to_qemu_virt() {
    assert_eq!(
        parse(&["run"]),
        Ok(Task::Run {
            bsp: Bsp::QemuVirt,
            trace: false,
            gdb: false,
        })
    );
    assert_eq!(
        parse(&["run", "--bsp", "qemu-virt"]),
        Ok(Task::Run {
            bsp: Bsp::QemuVirt,
            trace: false,
            gdb: false,
        })
    );
}

#[test]
fn parses_qemu_test_with_bsp() {
    assert_eq!(
        parse(&["test", "--bsp", "qemu-virt"]),
        Ok(Task::Test(TestKind::Qemu(Bsp::QemuVirt)))
    );
}

#[test]
fn parses_snapshot_test() {
    assert_eq!(
        parse(&["test", "--snapshot"]),
        Ok(Task::Test(TestKind::Snapshot))
    );
}

#[test]
fn parses_raspi3_bsp() {
    assert_eq!(
        parse(&["run", "--bsp", "raspi3"]),
        Ok(Task::Run {
            bsp: Bsp::Raspi3,
            trace: false,
            gdb: false,
        })
    );
    assert_eq!(
        parse(&["test", "--bsp", "raspi3"]),
        Ok(Task::Test(TestKind::Qemu(Bsp::Raspi3)))
    );
}

#[test]
fn rejects_unknown_bsp() {
    assert!(parse(&["test", "--bsp", "pc"]).is_err());
    assert!(parse(&["test", "--bsp"]).is_err());
}

#[test]
fn rejects_missing_unknown_or_extra_arguments() {
    assert!(parse(&[]).is_err());
    assert!(parse(&["deploy"]).is_err());
    assert!(parse(&["ci", "--now"]).is_err());
}

// ---- plan ----

#[test]
fn build_plan_builds_target_crates_and_raspi3_image() {
    assert_eq!(displays(&plan(Task::Build)), all_builds());
}

#[test]
fn host_test_plan_skips_target_only_crates() {
    assert_eq!(
        displays(&plan(Task::Test(TestKind::Host))),
        [host_test(), MINIMAL_HOST_TEST.to_string()]
    );
}

#[test]
fn qemu_test_plan_uses_qemu_as_cargo_runner() {
    assert_eq!(
        displays(&plan(Task::Test(TestKind::Qemu(Bsp::QemuVirt)))),
        [
            MAKE_DISK.to_string(),
            qemu_test("bsp-qemu-virt", VIRT_RUNNER_ARGS)
        ]
    );
    assert_eq!(
        displays(&plan(Task::Test(TestKind::Qemu(Bsp::Raspi3)))),
        [qemu_test("bsp-raspi3", RASPI3_ARGS)]
    );
}

#[test]
fn qemu_runner_ends_with_kernel_flag_so_cargo_appends_the_elf() {
    for bsp in Bsp::ALL {
        assert!(bsp.qemu_runner().ends_with(" -kernel"));
    }
}

#[test]
fn snapshot_plan_checks_boot_panic_and_fault_output_for_each_bsp() {
    assert_eq!(
        displays(&plan(Task::Test(TestKind::Snapshot))),
        [
            MAKE_DISK.to_string(),
            build("bsp-qemu-virt"),
            snapshot("qemu-virt", 0, "bsp-qemu-virt", VIRT_ARGS),
            build_demo("bsp-qemu-virt", "panic"),
            snapshot("qemu-virt-panic", 1, "bsp-qemu-virt", VIRT_ARGS),
            build_demo("bsp-qemu-virt", "fault"),
            snapshot("qemu-virt-fault", 1, "bsp-qemu-virt", VIRT_ARGS),
            build("bsp-qemu-virt"),
            format!(
                "snapshot tests/snapshots/qemu-virt-gpio.txt (exit 0, script {:?}) <= timeout 30 \
                 qemu-system-aarch64 {VIRT_ARGS} -kernel target/aarch64-unknown-none/debug/bsp-qemu-virt",
                GPIO_SCRIPT
            ),
            format!(
                "snapshot tests/snapshots/qemu-virt-jobs.txt (exit 0, script {:?}) <= timeout 30 \
                 qemu-system-aarch64 {VIRT_ARGS} -kernel target/aarch64-unknown-none/debug/bsp-qemu-virt",
                JOBS_SCRIPT
            ),
            format!(
                "gdb tools/gdb/boot.gdb (expect {:?}) <= timeout 60 qemu-system-aarch64 {VIRT_ARGS} \
                 -gdb tcp::12340 -S -kernel target/aarch64-unknown-none/debug/bsp-qemu-virt \
                 | timeout 60 gdb-multiarch -q -batch -ex target remote :12340 -x tools/gdb/pios.gdb \
                 -x tools/gdb/boot.gdb -ex kill target/aarch64-unknown-none/debug/bsp-qemu-virt",
                GDB_BOOT_EXPECT
            ),
            format!(
                "gdb tools/gdb/syscall.gdb (expect {:?}) <= timeout 60 qemu-system-aarch64 {VIRT_ARGS} \
                 -gdb tcp::12340 -S -kernel target/aarch64-unknown-none/debug/bsp-qemu-virt \
                 | timeout 60 gdb-multiarch -q -batch -ex target remote :12340 -x tools/gdb/pios.gdb \
                 -x tools/gdb/syscall.gdb -ex kill target/aarch64-unknown-none/debug/bsp-qemu-virt",
                GDB_SYSCALL_EXPECT
            ),
            format!(
                "snapshot tests/snapshots/qemu-virt-reboot.txt (exit 0, script {:?}) <= timeout 60 \
                 qemu-system-aarch64 {VIRT_ARGS} -kernel target/aarch64-unknown-none/debug/bsp-qemu-virt",
                REBOOT_SCRIPT
            ),
            "cargo build -p bsp-qemu-virt --target aarch64-unknown-none --no-default-features \
             --target-dir target/minimal"
                .to_string(),
            format!(
                "snapshot tests/snapshots/qemu-virt-minimal.txt (exit 0, script {:?}) <= timeout 30 \
                 qemu-system-aarch64 {VIRT_ARGS} -kernel target/minimal/aarch64-unknown-none/debug/bsp-qemu-virt",
                MINIMAL_SCRIPT
            ),
            build("bsp-raspi3"),
            snapshot("raspi3", 0, "bsp-raspi3", RASPI3_ARGS),
            build_demo("bsp-raspi3", "panic"),
            snapshot("raspi3-panic", 1, "bsp-raspi3", RASPI3_ARGS),
            build_demo("bsp-raspi3", "fault"),
            snapshot("raspi3-fault", 1, "bsp-raspi3", RASPI3_ARGS),
            HW_BUILD.to_string(),
            KERNEL8_IMG.to_string(),
            // 実機用のイメージはセミホスティングで終われないので、止まったまま timeout(124)になる
            format!(
                "snapshot tests/snapshots/raspi3-hw.txt (exit 124, script {}) <= \
                 timeout 10 qemu-system-aarch64 -M raspi3b -nographic -kernel target/hw/kernel8.img",
                script()
            ),
        ]
    );
}

#[test]
fn run_plan_builds_then_boots_interactively() {
    assert_eq!(
        displays(&plan(Task::Run {
            bsp: Bsp::Raspi3,
            trace: false,
            gdb: false,
        })),
        [
            build("bsp-raspi3"),
            format!(
                "qemu-system-aarch64 {RASPI3_ARGS} -kernel target/aarch64-unknown-none/debug/bsp-raspi3"
            ),
        ]
    );
}

#[test]
fn ci_plan_runs_checks_then_all_test_layers_then_builds() {
    let mut want = vec![
        "generate docs/generated/syscalls.md (check)".to_string(),
        "generate docs/generated/bsp.md (check)".to_string(),
        "generate docs/generated/tracepoints.md (check)".to_string(),
        "generate docs/SUMMARY.md (check)".to_string(),
        "cargo fmt --all --check".to_string(),
        format!("cargo clippy --workspace {EXCLUDES} --all-targets --all-features -- -D warnings"),
    ];
    want.extend(ALL_TARGET.iter().map(|k| clippy(k)));
    want.push(host_test());
    want.push(MINIMAL_HOST_TEST.to_string());
    want.push(MAKE_DISK.to_string());
    want.push(qemu_test("bsp-qemu-virt", VIRT_RUNNER_ARGS));
    want.push(qemu_test("bsp-raspi3", RASPI3_ARGS));
    want.extend(displays(&plan(Task::Test(TestKind::Snapshot))));
    want.extend(displays(&plan(Task::Test(TestKind::Compat))));
    want.extend(all_builds());
    assert_eq!(displays(&plan(Task::Ci)), want);
}

// ---- snapshot comparison ----

#[test]
fn normalize_removes_carriage_returns_and_trailing_blank_lines() {
    assert_eq!(normalize_output("Hello\r\nworld\r\n\r\n"), "Hello\nworld\n");
}

#[test]
fn compare_accepts_identical_output() {
    assert!(compare_snapshot("Hello\n", "Hello\r\n").is_ok());
}

#[test]
fn compare_reports_first_differing_line() {
    let err = compare_snapshot("Hello\nworld\n", "Hello\nWORLD\n").unwrap_err();
    assert!(err.contains("line 2"), "{err}");
    assert!(err.contains("world") && err.contains("WORLD"), "{err}");
}

#[test]
fn compare_reports_missing_output() {
    assert!(compare_snapshot("Hello\n", "").is_err());
}

#[test]
fn wildcard_matches_any_text_within_a_line() {
    assert!(compare_snapshot("SP = {..}  FP = {..}\n", "SP = 0x10  FP = 0x20\n").is_ok());
    assert!(compare_snapshot("SP = {..}\n", "FP = 0x10\n").is_err());
}

#[test]
fn ellipsis_line_matches_any_number_of_lines() {
    let expected = "backtrace:\n...\nend\n";
    assert!(compare_snapshot(expected, "backtrace:\nend\n").is_ok());
    assert!(compare_snapshot(expected, "backtrace:\n#0\n#1\nend\n").is_ok());
    assert!(compare_snapshot(expected, "backtrace:\n#0\n").is_err());
}

#[test]
fn literal_braces_without_dots_must_match_exactly() {
    assert!(compare_snapshot("a{b}\n", "a{b}\n").is_ok());
    assert!(compare_snapshot("a{b}\n", "axb\n").is_err());
}

#[test]
fn run_with_syscall_trace_builds_the_trace_feature() {
    assert_eq!(
        parse(&["run", "--trace", "syscall"]),
        Ok(Task::Run {
            bsp: Bsp::QemuVirt,
            trace: true,
            gdb: false,
        })
    );
    assert!(parse(&["run", "--trace", "everything"]).is_err());
    let steps = displays(&plan(Task::Run {
        bsp: Bsp::QemuVirt,
        trace: true,
        gdb: false,
    }));
    assert_eq!(
        steps[0],
        "cargo build -p bsp-qemu-virt --target aarch64-unknown-none --features trace-syscalls"
    );
}

#[test]
fn docs_task_generates_and_checks_the_syscall_table() {
    assert_eq!(parse(&["docs"]), Ok(Task::Docs { check: false }));
    assert_eq!(parse(&["docs", "--check"]), Ok(Task::Docs { check: true }));
    assert_eq!(
        displays(&plan(Task::Docs { check: true }))[0],
        "generate docs/generated/syscalls.md (check)"
    );
}

#[test]
fn generated_syscall_table_lists_every_syscall() {
    let md = syscall_table_markdown();
    assert!(md.starts_with("<!-- cargo xtask docs で生成。手で編集しない -->"));
    assert!(md.contains("| 56 | `openat` | 4 |"));
    assert!(md.contains("| 222 | `mmap` | 6 |"));
}

#[test]
fn ci_checks_generated_docs_first() {
    assert_eq!(
        displays(&plan(Task::Ci))[0],
        "generate docs/generated/syscalls.md (check)"
    );
}

#[test]
fn shell_script_drives_the_shell_and_the_repl() {
    assert_eq!(SHELL_SCRIPT[0], ("$ ", "hello\r"));
    assert_eq!(SHELL_SCRIPT.last(), Some(&("$ ", "exit\r")));
    assert!(SHELL_SCRIPT.contains(&("qjs > ", "1+2\r")));
}

#[test]
fn reboot_script_restarts_once_and_then_powers_off() {
    // 1 回目のプロンプトで再起動し、起動し直したことを見てから電源を切る
    assert_eq!(REBOOT_SCRIPT[0], ("$ ", "busybox reboot -f\r"));
    assert_eq!(REBOOT_SCRIPT[1].0, "Pi-OS booting");
    assert_eq!(REBOOT_SCRIPT.last(), Some(&("$ ", "busybox poweroff -f\r")));
}

#[test]
fn gpio_script_presses_the_power_button_from_the_qemu_monitor() {
    assert_eq!(GPIO_SCRIPT[0], ("$ ", "svcman /etc/svcman-gpio.conf\r"));
    assert!(GPIO_SCRIPT.contains(&("(qemu) ", "system_powerdown\r")));
    assert_eq!(GPIO_SCRIPT.last(), Some(&("$ ", "exit\r")));
}

#[test]
fn jobs_script_interrupts_and_stops_jobs_in_both_shells() {
    assert!(JOBS_SCRIPT.contains(&("first-mark", "\x03")));
    assert!(JOBS_SCRIPT.contains(&("second-mark", "\x1a")));
    assert!(JOBS_SCRIPT.contains(&("jobs>", "fg\r")));
    assert_eq!(JOBS_SCRIPT.last(), Some(&("$ ", "exit\r")));
}

#[test]
fn parses_compat_test() {
    assert_eq!(
        parse(&["test", "--compat"]),
        Ok(Task::Test(TestKind::Compat))
    );
}

#[test]
fn compat_test_builds_the_kernel_then_compares() {
    let steps = plan(Task::Test(TestKind::Compat));
    assert_eq!(steps[0], Step::Run(kernel_build(Bsp::QemuVirt)));
    assert!(matches!(steps.last(), Some(Step::Compat { .. })));
}

#[test]
fn compat_script_marks_each_case_and_quotes_arguments() {
    let cases: &[(&str, &[&str])] = &[("compat", &["one"]), ("busybox", &["echo", "it's"])];
    assert_eq!(
        compat_script(cases),
        "echo @@case 0\n/bin/compat 'one' 2>/dev/null\necho @@exit $?\n\
         echo @@case 1\n/bin/busybox 'echo' 'it'\\''s' 2>/dev/null\necho @@exit $?\n"
    );
}

#[test]
fn compat_output_is_split_into_cases() {
    let out =
        "boot noise\r\n@@case 0\r\nhello\r\n@@exit 3\r\n@@case 1\r\n@@exit 0\r\ninit: done\r\n";
    assert_eq!(
        split_compat_output(out),
        vec![(String::from("hello\n"), Some(3)), (String::new(), Some(0)),]
    );
}

#[test]
fn kernel_messages_are_not_part_of_a_programs_output() {
    // カーネルが UART に出す報告(Linux ならカーネルのログに行くもの)は比べない
    let out = "@@case 0\r\n[pi-os] user fault: data abort\r\nsignaled: 1\r\n@@exit 0\r\n";
    assert_eq!(
        split_compat_output(out),
        vec![(String::from("signaled: 1\n"), Some(0))]
    );
}

#[test]
fn disk_get_copies_a_file_out_of_the_virt_disk() {
    let task = parse(&["disk-get", "/eth0.pcap", "target/eth0.pcap"]).unwrap();
    assert_eq!(
        task,
        Task::DiskGet {
            from: "/eth0.pcap".to_string(),
            to: "target/eth0.pcap".to_string(),
        }
    );
    // QEMU を終えたあとのディスクの ext2(ルート)から取り出す
    assert_eq!(
        displays(&plan(task)),
        ["copy /eth0.pcap from target/virt-disk.img to target/eth0.pcap"]
    );
    assert!(parse(&["disk-get", "/eth0.pcap"]).is_err());
}

#[test]
fn the_minimal_kernel_drops_every_optional_feature_in_its_own_target_dir() {
    let build = minimal_build(Bsp::QemuVirt);
    assert!(build.args.iter().any(|a| a == "--no-default-features"));
    assert!(minimal_elf(Bsp::QemuVirt).starts_with("target/minimal/"));
    let steps = snapshot_tests();
    assert!(steps.iter().any(|s| matches!(s,
        Step::Snapshot { expected, .. } if expected == "tests/snapshots/qemu-virt-minimal.txt")));
}

#[test]
fn the_hardware_image_keeps_the_optional_features() {
    // 実機用は semihosting だけを外す(net、fat32、trace は残す)
    let Step::Run(build) = &hardware_image()[0] else {
        panic!("the first step builds")
    };
    let args = build.args.join(" ");
    assert!(
        args.contains("--no-default-features --features full"),
        "{args}"
    );
}

#[test]
fn every_generated_doc_has_a_step() {
    assert_eq!(
        displays(&plan(Task::Docs { check: false })),
        [
            "generate docs/generated/syscalls.md",
            "generate docs/generated/bsp.md",
            "generate docs/generated/tracepoints.md",
            "generate docs/SUMMARY.md",
        ]
    );
}

/// (docs からのパス, 最初の見出し)
fn page(path: &str, title: &str) -> (String, String) {
    (path.to_string(), title.to_string())
}

#[test]
fn the_book_summary_orders_the_notes_like_a_textbook() {
    let pages = [
        page("notes/p2-10-ten.md", "フェーズ2-10 十"),
        page("notes/p2-9-nine.md", "フェーズ2-9 九"),
        page("notes/m1-02-b.md", "M1-02 B"),
        page("notes/m1-01-a.md", "M1-01 A"),
        page("notes/m6-01-js.md", "M6-01 JS"),
        page("notes/p3-01-stats.md", "フェーズ3-01 統計"),
        page("milestones/m1-uart.md", "M1 UART"),
        page("milestones/README.md", "マイルストーン"),
        page("concept.md", "コンセプト"),
        page("architecture.md", "構成"),
        page("plan.md", "計画"),
        page("plan-hardware.md", "実機"),
        page("adr/0002-b.md", "ADR-0002: B"),
        page("adr/0001-a.md", "ADR-0001: A"),
        page("adr/template.md", "ADR-XXXX"),
        page("generated/syscalls.md", "システムコール"),
        page("generated/README.md", "自動生成ドキュメント"),
        page("SUMMARY.md", "目次"),
    ];
    let md = book_summary(&pages);
    assert!(md.starts_with("<!-- cargo xtask docs で生成。手で編集しない -->"));
    let expected = "# Summary

[コンセプト](concept.md)
- [構成](architecture.md)
- [計画](plan.md)
- [実機](plan-hardware.md)

# フェーズ1:qjs hello.js まで

- [マイルストーン](milestones/README.md)
- [M1 UART](milestones/m1-uart.md)
  - [M1-01 A](notes/m1-01-a.md)
  - [M1-02 B](notes/m1-02-b.md)
- [M6-01 JS](notes/m6-01-js.md)

# フェーズ2:Linux のプログラムを無改造で

- [フェーズ2-9 九](notes/p2-9-nine.md)
- [フェーズ2-10 十](notes/p2-10-ten.md)

# フェーズ3:観察と計測、マルチコア

- [フェーズ3-01 統計](notes/p3-01-stats.md)

# 設計判断(ADR)

- [ADR-0001: A](adr/0001-a.md)
- [ADR-0002: B](adr/0002-b.md)

# 自動生成の一覧

- [自動生成ドキュメント](generated/README.md)
- [システムコール](generated/syscalls.md)
";
    assert_eq!(md.split_once('\n').unwrap().1, expected);
}

#[test]
fn every_note_has_a_title_for_the_book() {
    // ノートの最初の行は「# 見出し」(目次の名前になる)
    let pages = book_pages(&root_dir()).unwrap();
    assert!(pages.len() > 100);
    for (path, title) in &pages {
        assert!(!title.is_empty(), "{path} has no heading");
    }
}

#[test]
fn the_tracepoint_list_comes_from_the_kernel() {
    let md = tracepoint_table_markdown();
    assert!(md.starts_with("<!-- cargo xtask docs で生成。手で編集しない -->"));
    assert!(md.contains("| `vfs` | `lookup` |"), "{md}");
    assert!(md.contains("| `syscall` | `syscall` |"), "{md}");
}

const VIRT_TOML: &str = r#"
[dependencies]
hal = { path = "../../hal" }
pl011 = { path = "../../drivers/pl011" }
gicv2 = { path = "../../drivers/gicv2" }
"#;

const VIRT_MAIN: &str = r#"
// アドレスは QEMU より
const UART_PHYS: usize = 0x0900_0000;
/// PL061 GPIO
const GPIO_PHYS: usize = 0x0903_0000;

struct Board;

impl boot::Board for Board {
    const NAME: &'static str = "qemu-virt";
    /// RAM
    const RAM: Range<u64> = 0x4000_0000..0x4800_0000;
    #[allow(clippy::single_range_in_vec_init)]
    const DEVICES: &'static [Range<u64>] =
        &[0x0800_0000..0x0a00_4000];
    type Console = Pl011<MmioRegion>;

    fn console() -> &'static SpinLock<Self::Console> {
        &UART
    }

    /// PSCI
    fn start_cpu(cpu: usize, entry: PhysAddr) -> bool {
        if cpu > 0 { true } else { false }
    }
}

#[cfg(test)]
mod tests {
    const LATER: usize = 1;
    const SCRIPT: &str = "
const f = await tjs.open('/etc/motd', 'r');
";
}
"#;

const RASPI_TOML: &str = r#"
[dependencies]
pl011 = { path = "../../drivers/pl011" }
bcm2836-local-intc = { path = "../../drivers/bcm2836-local-intc" }
"#;

const RASPI_MAIN: &str = r#"
/// BCM2837 の UART0
const UART_PHYS: usize = 0x3F20_1000;

impl boot::Board for Board {
    const NAME: &'static str = "raspi3";
    const TIMER_IRQ: u32 = bcm2836_local_intc::CNTPNSIRQ;
    type Console = Pl011<MmioRegion>;
}
"#;

#[test]
fn the_bsp_table_puts_the_boards_side_by_side() {
    let md = bsp_table_markdown(&[
        BspSource {
            name: "qemu-virt",
            cargo_toml: VIRT_TOML,
            main_rs: VIRT_MAIN,
        },
        BspSource {
            name: "raspi3",
            cargo_toml: RASPI_TOML,
            main_rs: RASPI_MAIN,
        },
    ]);
    assert!(md.starts_with("<!-- cargo xtask docs で生成。手で編集しない -->"));
    assert!(md.contains("| 項目 | qemu-virt | raspi3 |"), "{md}");
    // ドライバ:Cargo.toml の drivers/ への依存
    assert!(md.contains("| `pl011` | ✓ | ✓ |"), "{md}");
    assert!(md.contains("| `gicv2` | ✓ | — |"), "{md}");
    assert!(md.contains("| `bcm2836-local-intc` | — | ✓ |"), "{md}");
    // 定数と型:複数行もまとめる。書いていないものは既定値
    assert!(
        md.contains("| `NAME` | `\"qemu-virt\"` | `\"raspi3\"` |"),
        "{md}"
    );
    assert!(
        md.contains("| `DEVICES` | `&[0x0800_0000..0x0a00_4000]` | (既定) |"),
        "{md}"
    );
    assert!(
        md.contains("| `TIMER_IRQ` | (既定) | `bcm2836_local_intc::CNTPNSIRQ` |"),
        "{md}"
    );
    assert!(
        md.contains("| `Console` | `Pl011<MmioRegion>` | `Pl011<MmioRegion>` |"),
        "{md}"
    );
    // BSP が書いた関数(中身の { } は読み飛ばす)
    assert!(md.contains("| `start_cpu` | ✓ | (既定) |"), "{md}");
    // アドレスの定数と、その説明(/// のもの)
    assert!(
        md.contains("| `GPIO_PHYS` | `0x0903_0000` | PL061 GPIO |"),
        "{md}"
    );
    assert!(
        md.contains("| `UART_PHYS` | `0x3F20_1000` | BCM2837 の UART0 |"),
        "{md}"
    );
    // テストのモジュールの中(と、文字列の中の JavaScript)は拾わない
    assert!(!md.contains("LATER") && !md.contains("tjs.open"), "{md}");
}

#[test]
fn the_real_bsps_are_read_from_the_source_tree() {
    let md = render_doc(
        BSP_DOC,
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(".."),
    )
    .unwrap();
    assert!(
        md.contains("| `NAME` | `\"qemu-virt\"` | `\"raspi3\"` |"),
        "{md}"
    );
    assert!(md.contains("| `gicv2` |"), "{md}");
}

#[test]
fn run_with_gdb_waits_for_the_debugger() {
    assert_eq!(
        parse(&["run", "--gdb"]),
        Ok(Task::Run {
            bsp: Bsp::QemuVirt,
            trace: false,
            gdb: true,
        })
    );
    assert_eq!(
        parse(&["run", "--bsp", "raspi3", "--gdb"]),
        Ok(Task::Run {
            bsp: Bsp::Raspi3,
            trace: false,
            gdb: true,
        })
    );
    // QEMU は 1234 番で GDB を待ち(-s)、最初の命令の前で止まっている(-S)
    let steps = displays(&plan(parse(&["run", "--gdb"]).unwrap()));
    assert!(
        steps
            .last()
            .unwrap()
            .ends_with("-s -S -kernel target/aarch64-unknown-none/debug/bsp-qemu-virt"),
        "{steps:?}"
    );
}

#[test]
fn gdb_connects_to_qemu_with_the_pios_scripts() {
    assert_eq!(
        displays(&plan(parse(&["gdb"]).unwrap())),
        [
            "gdb-multiarch -q -ex target remote :1234 -x tools/gdb/pios.gdb \
          target/aarch64-unknown-none/debug/bsp-qemu-virt"
        ]
    );
    assert_eq!(
        displays(&plan(parse(&["gdb", "--bsp", "raspi3", "boot"]).unwrap())),
        [
            "gdb-multiarch -q -ex target remote :1234 -x tools/gdb/pios.gdb -x tools/gdb/boot.gdb \
          target/aarch64-unknown-none/debug/bsp-raspi3"
        ]
    );
    assert!(parse(&["gdb", "nosuchscript"]).is_err());
    // スクリプトはどれも tools/gdb にある
    for name in GDB_SCRIPTS {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        assert!(
            root.join(format!("tools/gdb/{name}.gdb")).exists(),
            "{name}"
        );
    }
}
