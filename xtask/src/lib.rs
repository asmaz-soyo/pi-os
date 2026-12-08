//! `cargo xtask <task>` の中身。
//!
//! 「何をどの順で実行するか」を [`plan`] が純粋な値([`Step`] の列)として返し、
//! 実際の実行は `main.rs` が受け持つ。こうしておくと計画の部分を単体テストできる。

use std::fmt;

/// カーネル側のクレートをビルドするターゲット。
pub const TARGET: &str = "aarch64-unknown-none";

/// `TARGET` 向けにビルド・検査するクレート。クレートが増えたらここに足す。
pub const TARGET_CRATES: &[&str] = &[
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

/// ホストではビルドできない(`TARGET` 専用の)クレート。ホストのテストと clippy から外す。
pub const TARGET_ONLY_CRATES: &[&str] =
    &["userland", "boot", "ktest", "bsp-qemu-virt", "bsp-raspi3"];

pub const USAGE: &str = "usage: cargo xtask <build | run [--bsp <bsp>] [--gdb] | run --trace syscall | \
                         gdb [--bsp <bsp>] [boot | syscall] | \
                         test [--bsp <bsp> | --snapshot] | docs [--check] | ci | \
                         disk-get <path in Pi-OS> <path on host>>\n  \
                         bsp: qemu-virt, raspi3";

/// xtask のサブコマンド。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Task {
    Build,
    /// QEMU で起動する。`trace` ならシステムコールを表示する。`gdb` なら GDB を待つ(-s -S)
    Run {
        bsp: Bsp,
        trace: bool,
        gdb: bool,
    },
    /// QEMU(`run --gdb`)に GDB をつなぐ。`script` は tools/gdb/<名前>.gdb
    Gdb {
        bsp: Bsp,
        script: Option<String>,
    },
    Test(TestKind),
    /// 自動生成のドキュメントを作る。`check` なら作らずに差分がないことだけ確かめる
    Docs {
        check: bool,
    },
    Ci,
    /// QEMU virt のディスクのルート(ext2)から、ファイルを 1 つホストに写す
    DiskGet {
        from: String,
        to: String,
    },
}

/// どの層のテストを実行するか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestKind {
    /// ホストの単体テスト(`cargo test`)
    Host,
    /// QEMU 上でカーネル内のテストを動かす結合テスト
    Qemu(Bsp),
    /// QEMU で起動し、UART の出力を期待値(スナップショット)と比べる
    Snapshot,
    /// 同じプログラムを Linux(qemu-aarch64)と Pi-OS で動かし、出力と終了コードを比べる
    Compat,
}

/// ボード(BSP)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bsp {
    /// QEMU `-M virt`(開発用)
    QemuVirt,
    /// Raspberry Pi 3B(QEMU `-M raspi3b` と実機で共通)
    Raspi3,
}

impl Bsp {
    pub const ALL: &[Bsp] = &[Bsp::QemuVirt, Bsp::Raspi3];

    fn parse(name: &str) -> Result<Self, String> {
        Self::ALL
            .iter()
            .copied()
            .find(|bsp| bsp.name() == name)
            .ok_or_else(|| format!("unknown bsp `{name}`\n{USAGE}"))
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::QemuVirt => "qemu-virt",
            Self::Raspi3 => "raspi3",
        }
    }

    /// このボードのカーネルイメージを作るクレート。
    pub fn crate_name(self) -> &'static str {
        match self {
            Self::QemuVirt => "bsp-qemu-virt",
            Self::Raspi3 => "bsp-raspi3",
        }
    }

    /// ビルドしたカーネルの ELF(ワークスペースのルートからの相対パス)。
    pub fn kernel_elf(self) -> String {
        format!("target/{TARGET}/debug/{}", self.crate_name())
    }

    /// QEMU の引数(`-kernel` の手前まで)。`root` はワークスペースのルートへの相対パス
    /// (virt のディスクイメージの場所に使う)。
    fn qemu_args(self, root: &str) -> Vec<String> {
        let mut args: Vec<String> = match self {
            Self::QemuVirt => [
                "-M",
                "virt",
                "-cpu",
                "cortex-a53",
                // Pi 3B と同じく 4 コア
                "-smp",
                "4",
                "-m",
                "128M",
                // 既定のネットワークカードは使わない(ROM ファイルがない環境でも起動できるように)
                "-nic",
                "none",
                "-nographic",
                "-semihosting",
            ]
            .map(String::from)
            .to_vec(),
            // raspi3b は RAM 1GB 固定。-nographic で UART0(PL011)が標準入出力につながる
            Self::Raspi3 => ["-M", "raspi3b", "-nographic", "-semihosting"]
                .map(String::from)
                .to_vec(),
        };
        if self == Self::QemuVirt {
            // virtio-blk のディスク(virtio-mmio の新しい形 version 2 を使う)
            args.extend([
                "-global".to_string(),
                "virtio-mmio.force-legacy=false".to_string(),
                "-drive".to_string(),
                format!("file={root}{VIRT_DISK},if=none,format=raw,id=hd0"),
                "-device".to_string(),
                "virtio-blk-device,drive=hd0".to_string(),
                // virtio-net(virtio-mmio)。QEMU のユーザーモードのネットワーク(slirp)につなぐ:
                // ゲストは 10.0.2.15、ゲートウェイ 10.0.2.2、DNS 10.0.2.3。DHCP にも答える
                // guestfwd:10.0.2.100:7 への接続をホストの `cat` につなぐ(テスト用のエコーサーバー)
                "-netdev".to_string(),
                "user,id=net0,guestfwd=tcp:10.0.2.100:7-cmd:cat".to_string(),
                "-device".to_string(),
                "virtio-net-device,netdev=net0".to_string(),
                // virtio-rng:ホストの乱数(/dev/urandom)を乱数の種にする
                "-device".to_string(),
                "virtio-rng-device".to_string(),
            ]);
        }
        args
    }

    /// `kernel` を起動する QEMU のコマンド(ワークスペースのルートで動かす)。
    fn qemu(self, kernel: &str) -> Cmd {
        let mut args = self.qemu_args("");
        args.extend(["-kernel".to_string(), kernel.to_string()]);
        Cmd::new("qemu-system-aarch64", &args)
    }

    /// cargo の runner として使う QEMU のコマンド。
    ///
    /// cargo はこの後ろにテストの ELF のパスを付け足して実行するので、`-kernel` で終える。
    /// テストが終了しないままになったときのために `timeout` で包む。全部のテストで、WSL2 の上の QEMU では
    /// 50 秒ほどかかる(60 秒にしていたら足りないことがあった)ので、3 倍ほどの余裕をみて 180 秒にする。
    /// cargo はテストを BSP のクレートのディレクトリで動かすので、ルートは `../../`。
    pub fn qemu_runner(self) -> String {
        format!(
            "timeout 300 qemu-system-aarch64 {} -kernel",
            self.qemu_args("../../").join(" ")
        )
    }

    /// QEMU で動かす前に要る手順(virt のディスクイメージを作る)
    fn prepare(self) -> Vec<Step> {
        match self {
            Self::QemuVirt => vec![Step::MakeDisk {
                path: VIRT_DISK.to_string(),
            }],
            Self::Raspi3 => vec![],
        }
    }
}

/// QEMU virt に渡すディスクイメージ(ワークスペースのルートからの相対パス)
pub const VIRT_DISK: &str = "target/virt-disk.img";

/// コマンドライン引数(プログラム名を除く)をタスクに変換する。
pub fn parse(args: &[&str]) -> Result<Task, String> {
    match args {
        ["build"] => Ok(Task::Build),
        ["run"] => Ok(Task::Run {
            bsp: Bsp::QemuVirt,
            trace: false,
            gdb: false,
        }),
        ["run", "--gdb"] => Ok(Task::Run {
            bsp: Bsp::QemuVirt,
            trace: false,
            gdb: true,
        }),
        ["run", "--bsp", bsp] => Ok(Task::Run {
            bsp: Bsp::parse(bsp)?,
            trace: false,
            gdb: false,
        }),
        ["run", "--bsp", bsp, "--gdb"] => Ok(Task::Run {
            bsp: Bsp::parse(bsp)?,
            trace: false,
            gdb: true,
        }),
        ["run", "--trace", "syscall"] => Ok(Task::Run {
            bsp: Bsp::QemuVirt,
            trace: true,
            gdb: false,
        }),
        ["gdb", rest @ ..] => {
            let (bsp, rest) = match rest {
                ["--bsp", bsp, rest @ ..] => (Bsp::parse(bsp)?, rest),
                _ => (Bsp::QemuVirt, rest),
            };
            let script = match rest {
                [] => None,
                [name] if GDB_SCRIPTS.contains(name) => Some(name.to_string()),
                _ => return Err(USAGE.to_string()),
            };
            Ok(Task::Gdb { bsp, script })
        }
        ["docs"] => Ok(Task::Docs { check: false }),
        ["docs", "--check"] => Ok(Task::Docs { check: true }),
        ["test"] => Ok(Task::Test(TestKind::Host)),
        ["test", "--bsp", bsp] => Ok(Task::Test(TestKind::Qemu(Bsp::parse(bsp)?))),
        ["test", "--snapshot"] => Ok(Task::Test(TestKind::Snapshot)),
        ["test", "--compat"] => Ok(Task::Test(TestKind::Compat)),
        ["ci"] => Ok(Task::Ci),
        ["disk-get", from, to] => Ok(Task::DiskGet {
            from: from.to_string(),
            to: to.to_string(),
        }),
        _ => Err(USAGE.to_string()),
    }
}

/// 実行する1つのコマンド。`Display` で `cargo test --workspace` のような形になる。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cmd {
    pub program: String,
    pub args: Vec<String>,
    /// 追加で設定する環境変数
    pub env: Vec<(String, String)>,
}

impl Cmd {
    fn new<S: AsRef<str>>(program: &str, args: &[S]) -> Self {
        Self {
            program: program.to_string(),
            args: args.iter().map(|a| a.as_ref().to_string()).collect(),
            env: Vec::new(),
        }
    }

    fn cargo<S: AsRef<str>>(args: &[S]) -> Self {
        Self::new("cargo", args)
    }

    fn env(mut self, key: &str, value: impl Into<String>) -> Self {
        self.env.push((key.to_string(), value.into()));
        self
    }

    /// `timeout <secs>` で包んだコマンドにする。
    fn with_timeout(self, secs: u32) -> Self {
        let mut args = vec![secs.to_string(), self.program];
        args.extend(self.args);
        Self {
            program: "timeout".to_string(),
            args,
            env: self.env,
        }
    }
}

impl fmt::Display for Cmd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (key, value) in &self.env {
            if value.contains(' ') {
                write!(f, "{key}='{value}' ")?;
            } else {
                write!(f, "{key}={value} ")?;
            }
        }
        write!(f, "{}", self.program)?;
        for arg in &self.args {
            write!(f, " {arg}")?;
        }
        Ok(())
    }
}

/// 計画の1手順。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// コマンドを実行し、失敗したら止める
    Run(Cmd),
    /// 自動生成のドキュメント `path` を作る(`check` なら差分がないことだけ確かめる)
    GenerateDocs { path: String, check: bool },
    /// QEMU に渡すディスクイメージを作る
    MakeDisk { path: String },
    /// コマンドの標準出力を `expected`(ルートからの相対パス)の内容と比べ、
    /// 終了コードが `exit_code` であることを確かめる
    Snapshot {
        expected: String,
        exit_code: i32,
        /// コマンドの標準入力に送る内容(QEMU では UART への入力になる)。
        /// (この文字列が出たら, これを打つ)を順に行う
        script: Vec<(String, String)>,
        cmd: Cmd,
    },
    /// 互換テスト:`cases` を Linux(qemu-aarch64)と Pi-OS(`cmd` の QEMU)で動かして比べる
    Compat {
        cases: Vec<(String, Vec<String>)>,
        cmd: Cmd,
    },
    /// GDB:`qemu` を GDB 待ちで起動し、`gdb` でスクリプトを流して、出力に `expect` が
    /// すべて出ることを確かめる
    Gdb {
        script: String,
        expect: Vec<String>,
        qemu: Cmd,
        gdb: Cmd,
    },
    /// ディスクイメージ `disk` のルートの ext2 から、`from` を `to` に写す
    DiskGet {
        disk: String,
        from: String,
        to: String,
    },
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Run(cmd) => write!(f, "{cmd}"),
            Self::MakeDisk { path } => write!(f, "make disk {path}"),
            Self::DiskGet { disk, from, to } => write!(f, "copy {from} from {disk} to {to}"),
            Self::Gdb {
                script,
                expect,
                qemu,
                gdb,
            } => write!(f, "gdb {script} (expect {expect:?}) <= {qemu} | {gdb}"),
            Self::GenerateDocs { path, check } => {
                write!(f, "generate {path}{}", if *check { " (check)" } else { "" })
            }
            Self::Snapshot {
                expected,
                exit_code,
                script,
                cmd,
            } => write!(
                f,
                "snapshot {expected} (exit {exit_code}, script {script:?}) <= {cmd}"
            ),
            Self::Compat { cases, cmd } => {
                write!(f, "compat {} case(s): qemu-aarch64 vs {cmd}", cases.len())
            }
        }
    }
}

/// タスクを、順に実行する手順の列に変換する。
pub fn plan(task: Task) -> Vec<Step> {
    match task {
        Task::Build => target_builds(),
        Task::Run { bsp, trace, gdb } => {
            let mut build = kernel_build(bsp);
            if trace {
                build
                    .args
                    .extend(["--features".into(), "trace-syscalls".into()]);
            }
            let mut steps = vec![Step::Run(build)];
            steps.extend(bsp.prepare());
            let mut qemu = bsp.qemu(&bsp.kernel_elf());
            if gdb {
                // -s:1234 番で GDB を待つ。-S:最初の命令の前で止まっている(`cargo xtask gdb` でつなぐ)
                let at = qemu.args.len() - 2;
                qemu.args
                    .splice(at..at, ["-s".to_string(), "-S".to_string()]);
            }
            steps.push(Step::Run(qemu));
            steps
        }
        Task::Gdb { bsp, script } => vec![Step::Run(gdb_command(
            &bsp.kernel_elf(),
            GDB_PORT,
            script.as_deref(),
            false,
        ))],
        Task::Docs { check } => docs_steps(check),
        Task::DiskGet { from, to } => vec![Step::DiskGet {
            disk: VIRT_DISK.to_string(),
            from,
            to,
        }],
        Task::Test(TestKind::Host) => host_tests(),
        Task::Test(TestKind::Qemu(bsp)) => qemu_test_steps(bsp),
        Task::Test(TestKind::Snapshot) => snapshot_tests(),
        Task::Test(TestKind::Compat) => compat_test(),
        Task::Ci => {
            let mut steps = docs_steps(true);
            steps.push(Step::Run(Cmd::cargo(&["fmt", "--all", "--check"])));
            let mut host_clippy = vec!["clippy".to_string(), "--workspace".to_string()];
            host_clippy.extend(exclude_target_only());
            host_clippy.extend(
                ["--all-targets", "--all-features", "--", "-D", "warnings"].map(String::from),
            );
            steps.push(Step::Run(Cmd::cargo(&host_clippy)));
            steps.extend(TARGET_CRATES.iter().map(|krate| {
                Step::Run(Cmd::cargo(&[
                    "clippy", "-p", krate, "--target", TARGET, "--", "-D", "warnings",
                ]))
            }));
            steps.extend(host_tests());
            steps.extend(Bsp::ALL.iter().flat_map(|&bsp| qemu_test_steps(bsp)));
            steps.extend(snapshot_tests());
            steps.extend(compat_test());
            steps.extend(target_builds());
            steps
        }
    }
}

fn compat_test() -> Vec<Step> {
    vec![
        Step::Run(kernel_build(Bsp::QemuVirt)),
        Step::Compat {
            cases: COMPAT_CASES
                .iter()
                .map(|(prog, args)| {
                    (
                        prog.to_string(),
                        args.iter().map(|a| a.to_string()).collect(),
                    )
                })
                .collect(),
            cmd: Bsp::QemuVirt
                .qemu(&Bsp::QemuVirt.kernel_elf())
                .with_timeout(60),
        },
    ]
}

fn exclude_target_only() -> Vec<String> {
    TARGET_ONLY_CRATES
        .iter()
        .flat_map(|krate| ["--exclude".to_string(), krate.to_string()])
        .collect()
}

/// ホストの単体テスト。カーネルは、選べる機能(net、fat32、trace)を外しても通ることも確かめる
fn host_tests() -> Vec<Step> {
    let mut args = vec!["test".to_string(), "--workspace".to_string()];
    args.extend(exclude_target_only());
    vec![
        Step::Run(Cmd::cargo(&args)),
        Step::Run(Cmd::cargo(&[
            "test",
            "-p",
            "kernel",
            "--lib",
            "--no-default-features",
        ])),
    ]
}

fn qemu_test_steps(bsp: Bsp) -> Vec<Step> {
    let mut steps = bsp.prepare();
    steps.push(Step::Run(qemu_tests(bsp)));
    steps
}

fn qemu_tests(bsp: Bsp) -> Cmd {
    Cmd::cargo(&["test", "-p", bsp.crate_name(), "--target", TARGET]).env(
        "CARGO_TARGET_AARCH64_UNKNOWN_NONE_RUNNER",
        bsp.qemu_runner(),
    )
}

fn kernel_build(bsp: Bsp) -> Cmd {
    Cmd::cargo(&["build", "-p", bsp.crate_name(), "--target", TARGET])
}

/// スナップショットで打つ入力:(この文字列が出たら, これを打つ)の並び。
/// 起動の最後に動くシェルで hello と ls / を実行し、qjs の REPL で 1+2 を計算して ^D で戻り、exit する。
/// UART の初期化より前の入力は捨てられ、REPL はまとめて打つと取りこぼすので、プロンプトを待って1つずつ打つ
pub const SHELL_SCRIPT: &[(&str, &str)] = &[
    ("$ ", "hello\r"),
    ("$ ", "ls /\r"),
    ("$ ", "cat /proc/version\r"),
    ("$ ", "qjs\r"),
    ("qjs > ", "1+2\r"),
    ("qjs > ", "\x04"),
    ("$ ", "exit\r"),
];

/// virt で GPIO の割り込みを確かめる入力:サービスマネージャに GPIO 3 で起動するサービスを
/// 待たせ、QEMU のモニタ(Ctrl-A c)で電源ボタンを押し(system_powerdown → PL061 の GPIO 3)、
/// シリアルに戻って exit する
pub const GPIO_SCRIPT: &[(&str, &str)] = &[
    ("$ ", "svcman /etc/svcman-gpio.conf\r"),
    ("svcman: watching", "\x01c"),
    ("(qemu) ", "system_powerdown\r"),
    ("(qemu) ", "\x01c"),
    ("$ ", "exit\r"),
];

/// tools/gdb にある GDB のスクリプト(`cargo xtask gdb <名前>`)
pub const GDB_SCRIPTS: &[&str] = &["boot", "syscall"];
/// `run --gdb` の QEMU が GDB を待つポート(QEMU の -s と同じ)
const GDB_PORT: u16 = 1234;
/// テストの QEMU が GDB を待つポート(手で動かしている `run --gdb` とぶつからないように)
const GDB_TEST_PORT: u16 = 12340;
/// boot.gdb の出力に出るはずのもの:物理アドレスの _start(MMU off)から、higher half に跳んで
/// (MMU on)kernel_main で止まるまで
pub const GDB_BOOT_EXPECT: &[&str] = &[
    "<_start>:",
    "MMU off",
    "--- higher half",
    "MMU on",
    "kernel_main ()",
];
/// syscall.gdb の出力に出るはずのもの:最初のプログラム(/bin/hello)の write と exit_group、
/// 次のプログラム(musl)の set_tid_address
pub const GDB_SYSCALL_EXPECT: &[&str] = &["64 write", "94 exit_group", "96 set_tid_address"];

/// QEMU につなぐ GDB のコマンド。`batch` なら、スクリプトを流したら QEMU ごと終わる(テスト用)
fn gdb_command(elf: &str, port: u16, script: Option<&str>, batch: bool) -> Cmd {
    let mut args = vec!["-q".to_string()];
    if batch {
        args.push("-batch".to_string());
    }
    args.extend([
        "-ex".to_string(),
        format!("target remote :{port}"),
        "-x".to_string(),
        "tools/gdb/pios.gdb".to_string(),
    ]);
    if let Some(name) = script {
        args.extend(["-x".to_string(), format!("tools/gdb/{name}.gdb")]);
    }
    if batch {
        args.extend(["-ex".to_string(), "kill".to_string()]);
    }
    args.push(elf.to_string());
    Cmd::new("gdb-multiarch", &args)
}

/// GDB のスクリプトを QEMU で流し、出力に `expect` が出ることを確かめる手順
fn gdb_check(bsp: Bsp, script: &str, expect: &[&str]) -> Step {
    let mut qemu = bsp.qemu(&bsp.kernel_elf());
    let at = qemu.args.len() - 2;
    qemu.args.splice(
        at..at,
        [
            "-gdb".to_string(),
            format!("tcp::{GDB_TEST_PORT}"),
            "-S".to_string(),
        ],
    );
    Step::Gdb {
        script: format!("tools/gdb/{script}.gdb"),
        expect: expect.iter().map(|s| s.to_string()).collect(),
        qemu: qemu.with_timeout(60),
        gdb: gdb_command(&bsp.kernel_elf(), GDB_TEST_PORT, Some(script), true).with_timeout(60),
    }
}

/// virt で reboot(2) を確かめる入力:BusyBox の reboot -f で再起動し(PSCI の SYSTEM_RESET。
/// QEMU はカーネルを読み直して起動し直す)、2 回目の起動のプロンプトで poweroff -f する
/// (セミホスティングで終了コード 0)。Pi-OS の init はカーネルの中にあって PID 1 がいないので、
/// init に頼まず reboot(2) を直接呼ぶ -f を使う
pub const REBOOT_SCRIPT: &[(&str, &str)] = &[
    ("$ ", "busybox reboot -f\r"),
    ("Pi-OS booting", ""),
    ("$ ", "busybox poweroff -f\r"),
];

/// virt でジョブ制御を確かめる入力。自作のシェルと BusyBox の ash で、Ctrl-C(\x03)で前面の
/// ジョブを終わらせ、Ctrl-Z(\x1a)で止めて fg で続ける。キーを打つのは、ジョブが前面になってから
/// 出す印(ready、go)を見てから。自作のシェルは空白で区切るだけなので、sh -c の中の空白は ${IFS}
pub const JOBS_SCRIPT: &[(&str, &str)] = &[
    (
        "$ ",
        "busybox sh -c echo${IFS}first\"\"-mark;exec${IFS}sleep${IFS}30\r",
    ),
    ("first-mark", "\x03"),
    (
        "$ ",
        "busybox sh -c echo${IFS}second\"\"-mark;sleep${IFS}1;echo${IFS}second\"\"-done\r",
    ),
    ("second-mark", "\x1a"),
    ("$ ", "fg\r"),
    ("second-done", ""),
    ("$ ", "busybox env PS1=jo${IFS:+b}s> busybox sh\r"),
    (
        "jobs>",
        "sh -c 'echo third\"\"-mark; sleep 1; echo third\"\"-done'\r",
    ),
    ("third-mark", "\x1a"),
    ("jobs>", "jobs\r"),
    ("jobs>", "fg\r"),
    ("third-done", ""),
    ("jobs>", "sh -c 'echo fourth\"\"-mark; exec sleep 30'\r"),
    ("fourth-mark", "\x03"),
    ("jobs>", "echo status $?\r"),
    // パイプラインの先頭(echo)はすぐ終わる。ゾンビのグループに次のコマンドを入れられること
    ("jobs>", "echo pipe\"\"-mark | cat\r"),
    ("jobs>", "exit\r"),
    ("$ ", "exit\r"),
];

fn to_script(script: &[(&str, &str)]) -> Vec<(String, String)> {
    script
        .iter()
        .map(|&(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

fn shell_script() -> Vec<(String, String)> {
    to_script(SHELL_SCRIPT)
}

/// 起動後にわざと異常を起こす feature(`<名前>-demo`)。報告の形をスナップショットで固定する。
pub const DEMOS: &[&str] = &["panic", "fault"];

/// 各 BSP で「通常の起動」と、各デモ(パニック、未処理の例外)の UART 出力を確かめる。
fn snapshot_tests() -> Vec<Step> {
    Bsp::ALL
        .iter()
        .flat_map(|&bsp| {
            let snapshot = |suffix: &str, exit_code| Step::Snapshot {
                expected: format!("tests/snapshots/{}{suffix}.txt", bsp.name()),
                exit_code,
                script: shell_script(),
                cmd: bsp.qemu(&bsp.kernel_elf()).with_timeout(30),
            };
            let mut steps = bsp.prepare();
            steps.extend([Step::Run(kernel_build(bsp)), snapshot("", 0)]);
            for demo in DEMOS {
                let mut build = kernel_build(bsp);
                build
                    .args
                    .extend(["--features".into(), format!("{demo}-demo")]);
                steps.push(Step::Run(build));
                steps.push(snapshot(&format!("-{demo}"), 1));
            }
            if bsp == Bsp::QemuVirt {
                // 電源ボタン(GPIO 3)の割り込み
                steps.push(Step::Run(kernel_build(bsp)));
                steps.push(Step::Snapshot {
                    expected: "tests/snapshots/qemu-virt-gpio.txt".to_string(),
                    exit_code: 0,
                    script: to_script(GPIO_SCRIPT),
                    cmd: bsp.qemu(&bsp.kernel_elf()).with_timeout(30),
                });
                // ジョブ制御(Ctrl-C、Ctrl-Z、fg)
                steps.push(Step::Snapshot {
                    expected: "tests/snapshots/qemu-virt-jobs.txt".to_string(),
                    exit_code: 0,
                    script: to_script(JOBS_SCRIPT),
                    cmd: bsp.qemu(&bsp.kernel_elf()).with_timeout(30),
                });
                // GDB:起動を 1 命令ずつ追う、システムコールを見張る
                steps.push(gdb_check(bsp, "boot", GDB_BOOT_EXPECT));
                steps.push(gdb_check(bsp, "syscall", GDB_SYSCALL_EXPECT));
                // 再起動して、2 回目の起動で電源を切る(2 回起動するので長めに待つ)
                steps.push(Step::Snapshot {
                    expected: "tests/snapshots/qemu-virt-reboot.txt".to_string(),
                    exit_code: 0,
                    script: to_script(REBOOT_SCRIPT),
                    cmd: bsp.qemu(&bsp.kernel_elf()).with_timeout(60),
                });
                // 選べる機能(net、fat32、trace)をすべて外したカーネル
                steps.push(Step::Run(minimal_build(bsp)));
                steps.push(Step::Snapshot {
                    expected: "tests/snapshots/qemu-virt-minimal.txt".to_string(),
                    exit_code: 0,
                    script: to_script(MINIMAL_SCRIPT),
                    cmd: bsp.qemu(&minimal_elf(bsp)).with_timeout(30),
                });
            }
            steps
        })
        .chain(hardware_image())
        .chain([Step::Snapshot {
            // 実機用のイメージを、実機と同じくセミホスティングなしで起動する。
            // 終われずに止まるので、timeout の終了コード 124 が正しい結果
            expected: "tests/snapshots/raspi3-hw.txt".to_string(),
            exit_code: 124,
            script: shell_script(),
            cmd: Cmd::new(
                "qemu-system-aarch64",
                &["-M", "raspi3b", "-nographic", "-kernel", KERNEL8_IMG],
            )
            .with_timeout(10),
        }])
        .collect()
}

/// 機能を外したカーネルの置き場所(ふだんのビルドのキャッシュと混ぜない)
const MINIMAL_TARGET_DIR: &str = "target/minimal";

/// `net`・`fat32`・`trace` をすべて外したカーネルのビルド
pub fn minimal_build(bsp: Bsp) -> Cmd {
    let mut build = kernel_build(bsp);
    build
        .args
        .extend(["--no-default-features", "--target-dir", MINIMAL_TARGET_DIR].map(String::from));
    build
}

pub fn minimal_elf(bsp: Bsp) -> String {
    format!("{MINIMAL_TARGET_DIR}/{TARGET}/debug/{}", bsp.crate_name())
}

/// 機能を外したカーネルで:TCP/IP のソケットは作れない、/boot に FAT32 はマウントされない
/// (マウント先の空のディレクトリだけ)、vfat は種類の一覧に無い、トレースは無い。
/// それでも JS は動く
pub const MINIMAL_SCRIPT: &[(&str, &str)] = &[
    ("$ ", "busybox nc 127.0.0.1 1\r"),
    ("$ ", "ls /boot\r"),
    ("$ ", "cat /proc/filesystems\r"),
    ("$ ", "cat /proc/pios/trace\r"),
    ("$ ", "exit\r"),
];

fn target_builds() -> Vec<Step> {
    let mut steps: Vec<Step> = TARGET_CRATES
        .iter()
        .map(|krate| Step::Run(Cmd::cargo(&["build", "-p", krate, "--target", TARGET])))
        .collect();
    steps.extend(hardware_image());
    steps
}

/// 実機用の kernel8.img の置き場所
pub const KERNEL8_IMG: &str = "target/hw/kernel8.img";

/// 実機の Pi 3B 用のイメージを作る。
///
/// 実機にはセミホスティングがないので、`semihosting` feature を外し、
/// QEMU 用のビルドと混ざらないよう別の target ディレクトリでビルドする。
/// ファームウェアは ELF を読めないので、生のバイナリ(kernel8.img)にする。
fn hardware_image() -> Vec<Step> {
    let build = Cmd::cargo(&[
        "build",
        "-p",
        Bsp::Raspi3.crate_name(),
        "--target",
        TARGET,
        "--no-default-features",
        "--features",
        "full",
        "--target-dir",
        "target/hw",
    ]);
    let elf = format!("target/hw/{TARGET}/debug/{}", Bsp::Raspi3.crate_name());
    let objcopy = Cmd::new("llvm-objcopy", &["-O", "binary", &elf, KERNEL8_IMG]);
    vec![Step::Run(build), Step::Run(objcopy)]
}

/// QEMU のシリアル出力を比較しやすい形にそろえる(`\r` を消し、末尾の空行を1つの改行にまとめる)。
pub fn normalize_output(raw: &str) -> String {
    let text = raw.replace('\r', "");
    let trimmed = text.trim_end_matches('\n');
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("{trimmed}\n")
    }
}

/// 互換テストで動かすもの:(/bin の下のプログラム, 引数)。出力が環境で変わらないものだけ
pub const COMPAT_CASES: &[(&str, &[&str])] = &[
    ("compat", &["one"]),
    ("thread0", &[]),
    ("threads", &[]),
    ("rthreads", &[]),
    ("signals", &[]),
    ("sigwait", &[]),
    ("madvise", &[]),
    ("eventfd", &[]),
    ("rlimit", &[]),
    ("flock", &[]),
    ("vfork", &[]),
    ("cntvct", &[]),
    ("segv_thread", &[]),
    ("statx", &[]),
    ("nonblock", &[]),
    ("seqpacket", &[]),
    ("cowfork", &[]),
    ("pgrp", &[]),
    ("copyrange", &[]),
    ("pidfd", &[]),
    ("faultsig", &[]),
    ("memfd", &[]),
    ("clonefs", &[]),
    ("procself", &[]),
    ("alarm", &[]),
    ("devrandom", &[]),
    ("mremap", &[]),
    ("cputime", &[]),
    ("childtime", &[]),
    ("jitcache", &[]),
    ("realloc", &[]),
    ("shmem", &[]),
    ("protnone", &[]),
    ("jobstop", &[]),
    ("pty", &[]),
    ("ipv6", &[]),
    ("posixtimer", &[]),
    ("inotify", &[]),
    ("peek", &[]),
    ("nbconnect", &[]),
    ("busybox", &["echo", "hello", "world"]),
    ("busybox", &["seq", "3"]),
    ("busybox", &["uname", "-sm"]),
    ("busybox", &["expr", "6", "*", "7"]),
    ("busybox", &["printf", "%05d|%s|%x\\n", "42", "str", "255"]),
    ("busybox", &["sh", "-c", "x=$((2 ** 10)); echo $x; exit 4"]),
    ("busybox", &["test", "-d", "/nonexistent"]),
    ("busybox", &["ls", "/nonexistent"]),
    (
        "micropython",
        &[
            "-c",
            "import sys; print(sum(range(100)), [x * x for x in range(5)], 'ok'); sys.exit(5)",
        ],
    ),
];

/// Pi-OS で互換テストを動かすシェルスクリプト。ケースごとに印を出し、終了コードを出す。
/// 標準エラー出力は捨てる(Pi-OS では UART に混ざるが、Linux 側は標準出力だけを比べるため)
pub fn compat_script(cases: &[(&str, &[&str])]) -> String {
    let quote = |a: &str| format!("'{}'", a.replace('\'', "'\\''"));
    let mut out = String::new();
    for (i, (prog, args)) in cases.iter().enumerate() {
        let args: Vec<String> = args.iter().map(|a| quote(a)).collect();
        let sep = if args.is_empty() { "" } else { " " };
        out.push_str(&format!(
            "echo @@case {i}\n/bin/{prog}{sep}{} 2>/dev/null\necho @@exit $?\n",
            args.join(" ")
        ));
    }
    out
}

/// Pi-OS の出力を、ケースごとの (出力, 終了コード) に分ける。`[pi-os] ` で始まる行(カーネルの報告)は除く
pub fn split_compat_output(raw: &str) -> Vec<(String, Option<i32>)> {
    let text = raw.replace('\r', "");
    let mut cases = Vec::new();
    let mut current: Option<String> = None;
    for line in text.lines() {
        if line.starts_with("@@case ") {
            if let Some(out) = current.take() {
                cases.push((out, None)); // 終了コードが出なかった
            }
            current = Some(String::new());
        } else if let Some(code) = line.strip_prefix("@@exit ") {
            if let Some(out) = current.take() {
                cases.push((out, code.trim().parse().ok()));
            }
        } else if line.starts_with("[pi-os] ") {
            // カーネルの報告(Linux ならカーネルのログに行く)。プログラムの出力ではない
        } else if let Some(out) = current.as_mut() {
            out.push_str(line);
            out.push('\n');
        }
    }
    if let Some(out) = current {
        cases.push((out, None));
    }
    cases
}

/// 期待する出力(パターン)と実際の出力を比べる。
///
/// パターンでは次が使える(アドレスのようにビルドごとに変わる値のため):
/// - 行の中の `{..}`:任意の文字列
/// - `...` だけの行:任意の行数(0 行も含む)
pub fn compare_snapshot(expected: &str, actual: &str) -> Result<(), String> {
    let expected = normalize_output(expected);
    let actual = normalize_output(actual);
    let patterns: Vec<&str> = expected.lines().collect();
    let lines: Vec<&str> = actual.lines().collect();
    if lines_match(&patterns, &lines) {
        return Ok(());
    }
    // 最初に食い違った行を探す(`...` より前の部分で)
    let line = patterns
        .iter()
        .take_while(|&&p| p != "...")
        .zip(lines.iter().map(Some).chain(std::iter::repeat(None)))
        .position(|(p, l)| !l.is_some_and(|l| line_matches(p, l)))
        .unwrap_or(patterns.iter().take_while(|&&p| p != "...").count());
    let hint = if patterns.contains(&"...") && patterns.get(line) == Some(&"...") {
        " (somewhere after a `...` line; compare the full output)"
    } else {
        ""
    };
    Err(format!(
        "snapshot mismatch at line {}{hint}\n  expected: {}\n  actual:   {}\n--- full output ---\n{actual}",
        line + 1,
        patterns.get(line).unwrap_or(&"<end of pattern>"),
        lines.get(line).unwrap_or(&"<end of output>"),
    ))
}

fn lines_match(patterns: &[&str], lines: &[&str]) -> bool {
    match patterns.split_first() {
        None => lines.is_empty(),
        Some((&"...", rest)) => (0..=lines.len()).any(|skip| lines_match(rest, &lines[skip..])),
        Some((pattern, rest)) => {
            !lines.is_empty() && line_matches(pattern, lines[0]) && lines_match(rest, &lines[1..])
        }
    }
}

fn line_matches(pattern: &str, line: &str) -> bool {
    let parts: Vec<&str> = pattern.split("{..}").collect();
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if parts.len() == 1 {
        return pattern == line;
    }
    let Some(mut rest) = line.strip_prefix(first) else {
        return false;
    };
    for middle in &parts[1..parts.len() - 1] {
        match rest.find(middle) {
            Some(i) => rest = &rest[i + middle.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

mod gendocs;
pub use gendocs::*;

#[cfg(test)]
mod tests;
