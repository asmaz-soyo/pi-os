//! カーネル内テストの枠組み(QEMU の結合テスト)。
//!
//! BSP のクレートが `custom_test_frameworks` で `#[test_case]` を集め、[`runner`] に渡す。
//! 結果はセミホスティングで出力し、QEMU の終了コードで返す。成功は 0、失敗は 1。
#![no_std]

use arch_aarch64::semihosting::{self, SemihostingConsole};
use core::fmt::Write;
use hal::console::Writer;

pub trait Testable {
    fn run(&self);
}

impl<T: Fn()> Testable for T {
    fn run(&self) {
        let mut out = Writer(&mut SemihostingConsole);
        let _ = write!(out, "test {} ... ", core::any::type_name::<T>());
        self();
        let _ = writeln!(out, "ok");
    }
}

pub fn runner(tests: &[&dyn Testable]) {
    let _ = writeln!(
        Writer(&mut SemihostingConsole),
        "running {} tests",
        tests.len()
    );
    for test in tests {
        test.run();
    }
    let _ = writeln!(Writer(&mut SemihostingConsole), "test result: ok");
    semihosting::exit(0);
}

/// テスト中のパニック。BSP の `#[panic_handler]` から呼ぶ。
pub fn panic(info: &core::panic::PanicInfo) -> ! {
    let _ = writeln!(Writer(&mut SemihostingConsole), "FAILED\n{info}");
    semihosting::exit(1)
}

/// どの BSP でも成り立つべきテスト。BSP のテストモジュールの中で `ktest::common_tests!();` と書く。
#[macro_export]
macro_rules! common_tests {
    () => {
        #[test_case]
        fn kernel_runs_at_el1() {
            assert_eq!(arch_aarch64::cpu::current_el(), 1);
        }

        #[test_case]
        fn waking_a_queue_from_an_interrupt_does_not_use_the_heap() {
            // ヒープのロックは割り込みを許したまま取られる。割り込みの中でヒープを使うと、
            // 持っているところへ来た割り込みが待ち続ける。デバッグのビルドでは、ロックの検査が
            // 「割り込みの中と外の両方で取った」とパニックする
            let q = kernel::wait::WaitQueue::new();
            let queues = [&q];
            let reg = kernel::wait::register(&queues);
            let flags = kernel::sync::irq_save();
            kernel::sync::irq_enter();
            q.wake_all();
            kernel::sync::irq_exit();
            kernel::sync::irq_restore(flags);
            drop(reg);
            assert_eq!(q.waiting(), 0);
        }

        #[test_case]
        fn waking_many_tasks_from_an_interrupt_does_not_grow_the_run_queue() {
            // 実行待ちの列が割り込みの中で伸びると、ヒープから確保する
            fn nothing(_: usize) {}
            let tids: [_; 40] =
                core::array::from_fn(|_| kernel::sched::spawn_paused(nothing, 0).unwrap());
            let flags = kernel::sync::irq_save();
            kernel::sync::irq_enter();
            for &tid in &tids {
                kernel::sched::wake(tid);
            }
            kernel::sync::irq_exit();
            kernel::sync::irq_restore(flags);
            while tids.iter().any(|&t| kernel::sched::is_alive(t)) {
                kernel::sched::yield_now();
            }
        }

        #[test_case]
        fn brk_traps_to_handler_which_can_edit_registers_and_resume() {
            use arch_aarch64::esr::ExceptionClass;
            use arch_aarch64::exception::{self, Handler};
            use arch_aarch64::trap::TrapFrame;
            use core::sync::atomic::{AtomicUsize, Ordering};

            static HITS: AtomicUsize = AtomicUsize::new(0);
            struct Test;
            impl Handler for Test {
                fn synchronous(&self, frame: &mut TrapFrame) {
                    assert_eq!(ExceptionClass::from_esr(frame.esr), ExceptionClass::Brk);
                    assert_eq!(frame.x[0], 5);
                    frame.x[0] = 99;
                    frame.elr += 4; // brk の次の命令から再開する
                    HITS.fetch_add(1, Ordering::SeqCst);
                }
                fn irq(&self, _frame: &mut TrapFrame) {}
            }
            static TEST: Test = Test;

            // 差し替えている間に来たタイマ割り込みを Test が無視すると、割り込みが下がらず
            // 入り直し続けて先に進めない。IRQ を止めておく(brk は同期例外なので届く)
            arch_aarch64::cpu::disable_irq();
            let previous = exception::set_handler(Some(&TEST));
            let mut x0: u64 = 5;
            // SAFETY: brk は例外を起こすだけ。ハンドラが次の命令に戻す
            unsafe { core::arch::asm!("brk #42", inout("x0") x0) };
            exception::set_handler(previous);
            arch_aarch64::cpu::enable_irq();

            assert_eq!(HITS.load(Ordering::SeqCst), 1);
            assert_eq!(x0, 99);
        }

        #[test_case]
        fn timer_interrupts_advance_the_tick_count() {
            let start = kernel::time::CLOCK.ticks();
            kernel::time::wait_ticks(3);
            assert!(kernel::time::CLOCK.ticks() >= start + 3);
            assert_eq!(kernel::irq::IRQS.unhandled(), 0);
        }

        #[test_case]
        fn kernel_runs_in_the_higher_half() {
            let pc: u64;
            // SAFETY: 今の命令のアドレスを読むだけ
            unsafe { core::arch::asm!("adr {}, .", out(reg) pc) };
            assert!(pc >= arch_aarch64::mmu::KERNEL_VBASE, "pc = {pc:#x}");
        }

        #[test_case]
        fn mmu_maps_ram_linearly_and_leaves_low_addresses_unmapped() {
            use arch_aarch64::mmu::{phys_to_virt, virt_to_phys};
            use hal::addr::VirtAddr;
            let image = arch_aarch64::boot::kernel_image_phys();
            assert!(arch_aarch64::cpu::mmu_enabled());
            // カーネルの先頭は線形マップの位置に見える
            assert_eq!(
                arch_aarch64::cpu::translate(phys_to_virt(image.start)),
                Some(image.start)
            );
            // 恒等マップ(低いアドレス)は消えている。ユーザー空間のために空けてある
            assert_eq!(arch_aarch64::cpu::translate(VirtAddr(image.start.0)), None);
            assert_eq!(virt_to_phys(phys_to_virt(image.start)), image.start);
        }

        #[test_case]
        fn frame_allocator_hands_out_usable_ram() {
            let frame = kernel::mm::alloc_frame().expect("free frame");
            let ptr = arch_aarch64::mmu::phys_to_virt(frame).0 as *mut u64;
            // SAFETY: 割り当てたばかりのフレームで、線形マップに見えている
            unsafe {
                ptr.write_volatile(0xdead_beef);
                assert_eq!(ptr.read_volatile(), 0xdead_beef);
            }
            kernel::mm::release_frame(frame).unwrap();
        }

        #[test_case]
        fn heap_supports_box_vec_and_string_and_returns_memory() {
            extern crate alloc;
            // 測るあいだは切り替わらないようにする(ロックを持つと preempt_count が 0 でなくなる)。
            // 切り替わると、スケジューラが終わったタスクのスタックをその場で返し、空きが増えてしまう。
            // ヒープは全部のコアで 1 つなので、ほかのコアがちょうど確保・解放すると空きの量がずれる。
            // そのため数回までやり直し、一度でも元に戻れば返せている(毎回ずれるなら返していない)
            let no_preempt = kernel::sync::SpinLock::new(());
            let _guard = no_preempt.lock();
            let mut returned = false;
            for _ in 0..10 {
                let before = kernel::mm::HEAP.free_bytes();
                assert!(before > 0, "heap is initialized");
                {
                    let b = alloc::boxed::Box::new(41u64);
                    let v: alloc::vec::Vec<u32> = (0..1000).collect();
                    let s = alloc::format!("{}-{}", *b + 1, v.len());
                    assert_eq!(s, "42-1000");
                }
                if kernel::mm::HEAP.free_bytes() == before {
                    returned = true;
                    break;
                }
            }
            assert!(returned, "the heap got back what it handed out");
        }

        #[test_case]
        fn user_program_runs_at_el0_and_returns_its_exit_status() {
            assert_eq!(boot::run_program("/bin/exit42", &[b"exit42"]), Ok(42));
        }

        #[test_case]
        fn bad_pointer_in_a_syscall_is_efault_not_a_crash() {
            assert_eq!(boot::run_program("/bin/efault", &[b"efault"]), Ok(14));
        }

        #[test_case]
        fn user_fault_ends_only_the_process() {
            assert_eq!(boot::run_program("/bin/fault", &[b"fault"]), Ok(boot::STATUS_SEGV));
        }

        #[test_case]
        fn running_a_process_returns_all_its_frames() {
            // 終わったタスクのカーネルスタックは、次にスケジューラが動いたときに返す。
            // ほかのタスク(後ろで書き出すスレッドなど)がいつ動くかで返す時期がずれないよう、
            // 測る前にスケジューラを一度通して、返し待ちを片付ける
            boot::run_program("/bin/exit42", &[b"exit42"]).unwrap();
            kernel::sched::relax();
            let before = kernel::mm::frame_stats().0;
            boot::run_program("/bin/exit42", &[b"exit42"]).unwrap();
            kernel::sched::relax();
            assert_eq!(kernel::mm::frame_stats().0, before);
        }

        #[test_case]
        fn missing_program_is_enoent() {
            assert_eq!(boot::run_program("/bin/nope", &[b"nope"]), Err(kernel::Errno::ENOENT));
        }

        #[test_case]
        fn quickjs_evaluates_javascript() {
            let argv: [&[u8]; 4] = [b"qjs", b"--std", b"-e", b"std.exit(6 * 7)"];
            assert_eq!(boot::run_program("/bin/qjs", &argv), Ok(42));
        }

        #[test_case]
        fn files_without_exec_permission_cannot_be_run() {
            assert_eq!(
                boot::run_program("/etc/motd", &[b"motd"]),
                Err(kernel::Errno::EACCES)
            );
        }

        #[test_case]
        fn kernel_threads_take_turns_with_yield() {
            // 2 つのスレッドが「自分の番になるまで yield で待つ」を 3 回ずつ繰り返す。1 コアなら、
            // yield が相手に順番を譲らない限り先へ進めない。何コアでも結果は ABABAB になる。
            // (前は「書いて yield」だけで順番を見ていたが、4 コアでは 2 つが別のコアで同時に走り、
            // QEMU の仮想 CPU がホストの都合で止まると AAABBB になって、たまに落ちていた)
            use core::sync::atomic::{AtomicUsize, Ordering};
            static LOG: kernel::sync::SpinLock<[u8; 8]> = kernel::sync::SpinLock::new([0; 8]);
            static TURN: AtomicUsize = AtomicUsize::new(0);
            fn worker(id: usize) {
                for _ in 0..3 {
                    while TURN.load(Ordering::SeqCst) % 2 != id {
                        kernel::sched::yield_now();
                    }
                    let n = TURN.load(Ordering::SeqCst);
                    LOG.lock()[n] = b'A' + id as u8;
                    TURN.fetch_add(1, Ordering::SeqCst);
                }
            }
            let before = kernel::sched::task_count();
            let a = kernel::sched::spawn_paused(worker, 0).unwrap();
            let b = kernel::sched::spawn_paused(worker, 1).unwrap();
            kernel::sched::wake(b); // 後の番のほうを先に起こしても、順番は崩れない
            kernel::sched::wake(a);
            while TURN.load(Ordering::SeqCst) < 6 || kernel::sched::task_count() > before {
                kernel::sched::yield_now();
            }
            assert_eq!(&LOG.lock()[..6], b"ABABAB");
        }

        #[test_case]
        fn a_thread_shares_memory_and_clears_its_tid_on_exit() {
            assert_eq!(boot::run_program("/bin/thread0", &[b"thread0"]), Ok(0));
        }

        #[test_case]
        fn pthreads_share_a_mutex_a_condition_and_join() {
            assert_eq!(boot::run_program("/bin/threads", &[b"threads"]), Ok(0));
        }

        #[test_case]
        fn kill_ends_a_sleeping_process_at_once() {
            // 30 秒眠るプロセスに SIGTERM を送ると、眠りが中断されて(EINTR)すぐ終わる
            let script = b"/bin/busybox sleep 30 &
                pid=$!
                kill -0 $pid || exit 7
                kill $pid
                /bin/busybox sleep 1
                test ! -e /proc/$pid";
            let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
            let start = kernel::time::now_ns();
            assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
            assert!(kernel::time::now_ns() - start < 10_000_000_000);
        }

        #[test_case]
        fn signal_handlers_masks_and_default_actions_work() {
            assert_eq!(boot::run_program("/bin/signals", &[b"signals"]), Ok(0));
        }

        #[test_case]
        fn signals_interrupt_and_restart_waits() {
            assert_eq!(boot::run_program("/bin/sigwait", &[b"sigwait"]), Ok(0));
        }

        #[test_case]
        fn the_musl_dynamic_loader_runs_on_its_own_and_tells_its_version() {
            // uv は、動的リンカを引数なしで動かして標準エラー出力の「Version 1.2.x」を読み、
            // libc が musl だと知る(Alpine などと同じく、動的リンカは実行できるファイル)
            let script = b"/lib/ld-musl-aarch64.so.1 2>&1 >/dev/null | grep -q '^Version 1\\.2'";
            let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
            assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
        }

        #[test_case]
        fn busybox_mounts_and_unmounts_a_tmpfs() {
            let script = b"mkdir -p /tmp/m && mount -t tmpfs scratch /tmp/m || exit 3
                echo hi > /tmp/m/f && test \"$(cat /tmp/m/f)\" = hi || exit 4
                grep -q '^scratch /tmp/m tmpfs ' /proc/mounts || exit 5
                umount /tmp/m || exit 6
                test ! -e /tmp/m/f && ! grep -q /tmp/m /proc/mounts || exit 7
                grep -q 'nodev.tmpfs' /proc/filesystems";
            let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
            assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
        }

        #[test_case]
        fn a_nonblocking_connect_finishes_in_the_background_on_both_tcps() {
            let script = b"/bin/nbconnect || exit 1; echo own > /proc/sys/net/pios/tcp;
                /bin/nbconnect; r=$?; echo smoltcp > /proc/sys/net/pios/tcp; exit $r";
            let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
            assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
        }

        #[test_case]
        fn msg_peek_works_on_both_tcps_udp_and_unix_sockets() {
            assert_eq!(boot::run_program("/bin/peek", &[b"peek"]), Ok(0));
            // 自作の TCP でも(切り替えて同じプログラムを動かし、戻す)
            let script = b"echo own > /proc/sys/net/pios/tcp; /bin/peek; r=$?;
                echo smoltcp > /proc/sys/net/pios/tcp; exit $r";
            let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
            assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
        }

        #[test_case]
        fn ptrace_stops_a_child_at_each_syscall_and_reads_its_registers_and_memory() {
            assert_eq!(boot::run_program("/bin/ptrace", &[b"ptrace"]), Ok(0));
        }

        #[test_case]
        fn inotify_reports_changes_in_a_directory() {
            assert_eq!(boot::run_program("/bin/inotify", &[b"inotify"]), Ok(0));
        }

        #[test_case]
        fn posix_timers_signal_threads_and_count_overruns() {
            assert_eq!(boot::run_program("/bin/posixtimer", &[b"posixtimer"]), Ok(0));
        }

        #[test_case]
        fn sched_setaffinity_moves_the_process_to_each_cpu() {
            assert_eq!(boot::run_program("/bin/affinity", &[b"affinity"]), Ok(0));
        }

        #[test_case]
        fn dev_hwrng_gives_different_bytes_each_time() {
            // ハードウェアの乱数源(virtio-rng か BCM2835 の RNG)の生のバイト
            let script = b"test -c /dev/hwrng || exit 3
                hex() { hexdump -n 16 -v -e '1/1 \"%02x\"' $1; }
                a=$(hex /dev/hwrng); b=$(hex /dev/hwrng)
                test ${#a} -eq 32 -a \"$a\" != \"$b\" || exit 4
                test ${#a} -eq 32 && test \"$(hex /dev/urandom)\" != \"$(hex /dev/urandom)\"";
            let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
            assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
        }

        #[test_case]
        fn date_sets_the_realtime_clock() {
            // date -s は clock_settime を呼ぶ。2001-09-09 01:46:40 UTC(1000000000 秒)に合わせ、
            // 時計がそこから進むことを見て、元の時刻に戻す
            let script = b"now=$(date +%s); date -s @1000000000 > /dev/null || exit 3
                t=$(date +%s); test $t -ge 1000000000 -a $t -le 1000000005 || exit 4
                test \"$(date -u -d @$t +%Y)\" = 2001 || exit 5
                touch /tmp/stamp; test $(date -r /tmp/stamp +%s) -lt 1000000010 || exit 6
                rm /tmp/stamp; date -s @$now > /dev/null";
            let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
            assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
        }

        #[test_case]
        fn tmp_holds_a_file_larger_than_the_kernel_heap() {
            // /tmp(tmpfs)の中身はページに置くので、カーネルのヒープ(4MB)より大きなファイルも持てる。
            // 2 倍ずつ 16MB まで育て、消すと使っていたページが空く
            let script = b"cd /tmp; echo x > grow
                for i in $(seq 23); do cat grow grow > next; mv next grow; done
                test $(wc -c < grow) -eq 16777216 || exit 3
                set -- $(df /tmp | tail -n 1); test $3 -ge 16384 || exit 4
                rm grow
                set -- $(df /tmp | tail -n 1); test $3 -lt 1024";
            let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
            assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
        }

        #[test_case]
        fn openat2_limits_how_a_path_is_walked() {
            // マジックリンク(/proc/self/exe)、リンク、/tmp の外、マウントの境目
            assert_eq!(boot::run_program("/bin/openat2", &[b"openat2"]), Ok(0));
        }

        #[test_case]
        fn programs_start_with_the_environment_init_gives() {
            // Linux のカーネルが init に渡す HOME と TERM、init が足す PATH(BusyBox の init と同じ)。
            // PATH がないと、PATH を環境から読むプログラム(uv など)はコマンドを探せない
            let script = b"env | grep -qx 'PATH=/sbin:/usr/sbin:/bin:/usr/bin' || exit 3
                env | grep -qx 'HOME=/' || exit 4
                env | grep -qx 'TERM=linux' || exit 5";
            let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
            assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
        }

        #[test_case]
        fn programs_see_the_cpu_features_in_at_hwcap() {
            assert_eq!(boot::run_program("/bin/hwcap", &[b"hwcap"]), Ok(0));
        }

        #[test_case]
        fn all_four_cores_are_online() {
            // Pi 3B のコアは 4 つ。QEMU の virt にも -smp 4 で 4 つ渡す
            assert_eq!(kernel::percpu::ONLINE.count(), 4);
        }

        #[test_case]
        fn threads_on_different_cores_do_not_break_each_other() {
            // TLS とミューテックス、それに 4 つのコアから同時に mmap・mprotect・madvise・munmap
            assert_eq!(boot::run_program("/bin/smpstress", &[b"smpstress"]), Ok(0));
        }

        #[test_case]
        fn a_root_process_drops_to_a_user_and_a_setuid_file_lifts_it_back() {
            assert_eq!(boot::run_program("/bin/setuid", &[b"setuid"]), Ok(0));
        }

        #[test_case]
        fn a_task_woken_for_another_core_runs_there_without_waiting_for_a_tick() {
            assert_eq!(boot::run_program("/bin/ipiwake", &[b"ipiwake"]), Ok(0));
        }

        #[test_case]
        fn four_threads_run_at_the_same_time_on_four_cores() {
            assert_eq!(boot::run_program("/bin/parallel", &[b"parallel"]), Ok(0));
        }

        #[test_case]
        fn every_core_takes_its_own_timer_interrupts() {
            // タイマはコアごと。どのコアの列にもタイマの割り込みが数えられる
            kernel::time::wait_ticks(3);
            let counts = kernel::irq::IRQS.counts();
            let (_, _, per_cpu) = counts
                .iter()
                .find(|(_, name, _)| *name == "timer")
                .expect("timer is registered");
            assert!(per_cpu.iter().all(|&n| n > 0), "{per_cpu:?}");
        }

        #[test_case]
        fn proc_trace_records_the_chosen_kinds_of_events() {
            // システムコールと切り替えを記録して子のプログラムを動かし、止めてから読む
            let script = b"echo syscall sched fault > /proc/pios/trace; ls -l /usr > /dev/null; echo off > /proc/pios/trace
                cat /proc/pios/trace > /tmp/trace
                grep -q '^# categories: (off)' /tmp/trace || exit 1
                grep -q ' syscall execve(0x[0-9a-f]*) = 0 ' /tmp/trace || exit 2
                grep -q ' switch -> ' /tmp/trace || exit 3
                grep -q ' page_fault 0x' /tmp/trace || exit 4
                ! grep -q ' irq ' /tmp/trace";
            let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
            assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
        }

        #[test_case]
        fn proc_trace_shows_vfs_lookups_and_frames() {
            // 名前を探すたびの dentry キャッシュの当たり外れと、リンク層のフレーム。
            // 1 度目に外れた名前は 2 度目に当たる。ループバックで閉じたポートにつなぐと、SYN と RST のフレームが行き来する
            let script = b"echo vfs net > /proc/pios/trace
                cat /etc/nope-pios 2> /dev/null; cat /etc/nope-pios 2> /dev/null
                echo x | busybox nc 127.0.0.1 1 2> /dev/null
                echo off > /proc/pios/trace; cat /proc/pios/trace > /tmp/trace
                grep -q ' lookup /etc/nope-pios miss ENOENT (' /tmp/trace || exit 1
                grep -q ' lookup /etc/nope-pios hit$' /tmp/trace || exit 2
                grep -q ' net_tx if0 [0-9]* bytes ipv4/tcp$' /tmp/trace || exit 3
                grep -q ' net_rx if0 [0-9]* bytes ipv4/tcp$' /tmp/trace || exit 4
                ! grep -q ' syscall ' /tmp/trace";
            let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
            assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
        }

        #[test_case]
        fn proc_counters_show_page_faults_and_disk_reads() {
            // 数え直してからプログラムを動かす:ページフォールトが増える。ディスクがあれば
            // (qemu-virt。raspi3 のルートはメモリの中)、ディスクの読み込みも増える
            let script = b"echo 0 > /proc/pios/counters; ls /usr > /dev/null
                set -- $(grep '^page_fault' /proc/pios/counters); test $2 -gt 0 || exit 1
                test -e /dev/vda || exit 0
                set -- $(grep '^disk_read' /proc/pios/counters); test $2 -gt 0 && test $3 -gt 0";
            let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
            assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
        }

        #[test_case]
        fn time_reports_the_cpu_time_of_a_command_and_its_children() {
            // BusyBox の time は wait4 の rusage を読む。子の sh が回った時間がユーザー時間に出る
            let script = b"time -p sh -c 'i=0; while [ $i -lt 30000 ]; do i=$((i+1)); done' 2> /tmp/t
                set -- $(grep '^user' /tmp/t); test \"$2\" != 0.00";
            let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
            assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
        }

        #[test_case]
        fn rm_rf_removes_a_directory_with_many_files() {
            // rm は少しずつ読みながら消す。300 項目でも残さない
            let script = b"mkdir /tmp/many; cd /tmp/many
                for i in $(seq 300); do : > file-with-a-long-name-$i; done
                cd /; rm -rf /tmp/many && test ! -e /tmp/many";
            let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
            assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
        }

        #[test_case]
        fn scripts_can_start_with_usr_bin_env() {
            // `#!/usr/bin/env <命令>`:PATH から命令を探して動かす(npm の npm-cli.js もこの形)
            let script = b"printf '#!/usr/bin/env sh\\necho via env\\n' > /tmp/e.sh; chmod +x /tmp/e.sh
                test \"$(/tmp/e.sh)\" = 'via env'";
            let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
            assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
        }

        #[test_case]
        fn proc_self_exe_is_the_running_program() {
            // ls は BusyBox のアプレット(/bin/ls → /bin/busybox)なので、ls が見る自分の
            // /proc/self/exe は /bin/busybox を指す(readlink のアプレットは入れていない)。
            // 開くと、リンクをたどった先(BusyBox の ELF)が読める
            let script = b"ls -l /proc/self/exe | grep -q -- '-> /bin/busybox$' || exit 3
                grep -q ELF /proc/self/exe || exit 4
                ls -l /proc/$$/exe | grep -q -- '-> /bin/busybox$'";
            let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
            assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
        }

        #[test_case]
        fn the_shell_can_wait_for_a_background_job() {
            // ash の wait は、SIGCHLD を待つのに sigsuspend を使う
            let script = b"/bin/busybox sleep 1 &
                wait $!
                test $? = 0 || exit 3
                /bin/busybox sh -c 'exit 5' &
                wait $!
                test $? = 5";
            let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
            assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
        }

        #[test_case]
        fn rust_std_threads_work() {
            assert_eq!(boot::run_program("/bin/rthreads", &[b"rthreads"]), Ok(0));
        }

        #[test_case]
        fn a_task_waiting_on_a_wait_queue_sleeps_until_woken() {
            use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
            static Q: kernel::wait::WaitQueue = kernel::wait::WaitQueue::new();
            static READY: AtomicBool = AtomicBool::new(false);
            static LOOKED: AtomicUsize = AtomicUsize::new(0);
            static DONE: AtomicBool = AtomicBool::new(false);
            fn waiter(_: usize) {
                kernel::wait::wait_event(&[&Q], None, || {
                    LOOKED.fetch_add(1, Ordering::SeqCst);
                    READY.load(Ordering::SeqCst).then_some(())
                });
                DONE.store(true, Ordering::SeqCst);
            }
            let t = kernel::sched::spawn(waiter, 0).unwrap();
            // 30ms のあいだ譲り続ける。回って待つなら、そのたびに条件を見る(何千回にもなる)
            let start = kernel::time::now_ns();
            while kernel::time::now_ns() - start < 30_000_000 {
                kernel::sched::yield_now();
            }
            assert!(kernel::sched::is_sleeping(t), "waiting task should be blocked");
            assert_eq!(Q.waiting(), 1);
            READY.store(true, Ordering::SeqCst);
            Q.wake_all();
            while !DONE.load(Ordering::SeqCst) {
                kernel::sched::yield_now();
            }
            let looked = LOOKED.load(Ordering::SeqCst);
            assert!(looked <= 3, "condition was checked {looked} times");
            assert_eq!(Q.waiting(), 0);
        }

        #[test_case]
        fn a_process_waiting_in_tcp_accept_sleeps() {
            // nc -l が accept で待っているあいだの State を写す。そのあと一度つないで閉じ、nc を終わらせる
            let script = b"{ sleep 1; cat /proc/$(cat /tmp/accept_pid)/status > /tmp/accept_state; \
                nc 127.0.0.1 7330 < /dev/null; true; } \
                | sh -c 'echo $$ > /tmp/accept_pid; exec /bin/busybox nc -l -p 7330 > /dev/null'
                grep -q 'S (sleeping)' /tmp/accept_state || { cat /tmp/accept_state; exit 1; }";
            let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
            assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
        }

        #[test_case]
        fn a_shell_waiting_for_its_child_sleeps() {
            // 右の sh は、子(/bin/busybox sleep 2。パスを書くので fork と exec になる)の終わりを wait4 で待つ
            let script = b"{ sleep 1; cat /proc/$(cat /tmp/wait_pid)/status > /tmp/wait_state; true; } \
                | sh -c 'echo $$ > /tmp/wait_pid; /bin/busybox sleep 2; true'
                grep -q 'S (sleeping)' /tmp/wait_state || { cat /tmp/wait_state; exit 1; }";
            let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
            assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
        }

        #[test_case]
        fn a_process_waiting_in_poll_sleeps() {
            // ash の read -t は、標準入力(空のパイプ)を poll で待つ
            let script = b"{ sleep 1; cat /proc/$(cat /tmp/poll_pid)/status > /tmp/poll_state; true; } \
                | sh -c 'echo $$ > /tmp/poll_pid; read -t 5 x; true'
                grep -q 'S (sleeping)' /tmp/poll_state || { cat /tmp/poll_state; exit 1; }";
            let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
            assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
        }

        #[test_case]
        fn sleep_through_ignores_an_early_wake() {
            // 待ち行列では、関係のない「起こされた」印が残ることがある(登録してから条件を見るまでの
            // あいだに起こされ、眠らずに済んだとき)。nanosleep はそれで早く起きてはいけない
            kernel::sched::wake(kernel::sched::current());
            let start = kernel::time::now_ns();
            kernel::sched::sleep_through(start + 20_000_000);
            let slept = kernel::time::now_ns() - start;
            assert!(slept >= 20_000_000, "slept only {} us", slept / 1000);
        }

        #[test_case]
        fn a_process_reading_an_empty_pipe_sleeps() {
            // 右の sh は自分の番号を書いてから cat になる(exec なので番号は同じ)。cat は空のパイプを
            // 読んで待つ。左は 1 秒待ってから、その cat の State を写し、終わる(パイプが閉じて cat も終わる)。
            // 左の最後に true を置く:最後のコマンドは fork せずに exec され、そのリダイレクトで
            // パイプが先に閉じて、cat が終わってしまうので
            let script = b"{ sleep 1; cat /proc/$(cat /tmp/pipe_pid)/status > /tmp/pipe_state; true; } \
                | sh -c 'echo $$ > /tmp/pipe_pid; exec /bin/busybox cat > /dev/null'
                grep -q 'S (sleeping)' /tmp/pipe_state || { cat /tmp/pipe_state; exit 1; }";
            let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
            assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
        }

        #[test_case]
        fn wake_cuts_a_sleep_short_and_is_not_lost_when_early() {
            use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
            static WOKE_AFTER: AtomicU64 = AtomicU64::new(0);
            static SLEPT: AtomicUsize = AtomicUsize::new(0);
            fn sleeper(_: usize) {
                // 10 秒眠るつもりで寝る(割り込みのハンドラなどが wake で起こす)
                for _ in 0..2 {
                    let start = kernel::time::now_ns();
                    kernel::sched::sleep_until(start + 10_000_000_000);
                    WOKE_AFTER.store(kernel::time::now_ns() - start, Ordering::SeqCst);
                    SLEPT.fetch_add(1, Ordering::SeqCst);
                }
            }
            let tid = kernel::sched::spawn(sleeper, 0).unwrap();
            // 眠りに入るまで待ってから起こす
            kernel::sched::sleep_until(kernel::time::now_ns() + 5_000_000);
            kernel::sched::wake(tid);
            while SLEPT.load(Ordering::SeqCst) < 1 {
                kernel::sched::yield_now();
            }
            assert!(WOKE_AFTER.load(Ordering::SeqCst) < 100_000_000);
            // 眠る前に起こされた分は取っておかれ、次の眠りがすぐ終わる(起こしたことを失わない)
            kernel::sched::wake(tid);
            let before = kernel::time::now_ns();
            while SLEPT.load(Ordering::SeqCst) < 2 {
                assert!(kernel::time::now_ns() - before < 1_000_000_000, "lost wake-up");
                kernel::sched::yield_now();
            }
        }

        #[test_case]
        fn a_paused_task_starts_only_when_woken() {
            use core::sync::atomic::{AtomicBool, Ordering};
            static RAN: AtomicBool = AtomicBool::new(false);
            fn task(_: usize) {
                RAN.store(true, Ordering::SeqCst);
            }
            // 作ってから表に入れるまでのあいだに動き出さないように、止めたまま作る
            // (プリエンプションがあるので「譲るまで動かない」とは言えない)
            let tid = kernel::sched::spawn_paused(task, 0).unwrap();
            kernel::sched::sleep_until(kernel::time::now_ns() + 20_000_000);
            assert!(!RAN.load(Ordering::SeqCst));
            kernel::sched::wake(tid);
            // 動いた印が立つまで待つ(タスクの数で待つと、前のテストのプロセスが終わって数が
            // 減ったときに、動く前に抜けてしまう)
            let deadline = kernel::time::now_ns() + 1_000_000_000;
            while !RAN.load(Ordering::SeqCst) && kernel::time::now_ns() < deadline {
                kernel::sched::yield_now();
            }
            assert!(RAN.load(Ordering::SeqCst));
        }

        #[test_case]
        fn a_kernel_thread_that_never_yields_is_preempted() {
            use core::sync::atomic::{AtomicBool, Ordering};
            static STOP: AtomicBool = AtomicBool::new(false);
            fn spinner(_: usize) {
                // 譲らずに回り続ける(ロックは持たない)。最大 2 秒
                let start = kernel::time::now_ns();
                while !STOP.load(Ordering::SeqCst)
                    && kernel::time::now_ns() - start < 2_000_000_000
                {
                    core::hint::spin_loop();
                }
            }
            STOP.store(false, Ordering::SeqCst);
            let before = kernel::sched::task_count();
            kernel::sched::spawn(spinner, 0).unwrap();
            // 回っているスレッドに CPU を渡し、渡したときから数えて 20ms で起きるつもりで眠る
            // (切り替えられなければ、yield_now から戻るのは spinner が回り終わったあと)
            let start = kernel::time::now_ns();
            kernel::sched::yield_now();
            kernel::sched::sleep_until(start + 20_000_000);
            let late = kernel::time::now_ns() - start - 20_000_000;
            STOP.store(true, Ordering::SeqCst);
            while kernel::sched::task_count() > before {
                kernel::sched::yield_now();
            }
            assert!(late < 50_000_000, "woke {} ms late", late / 1_000_000);
        }

        #[test_case]
        fn spinning_user_programs_are_preempted_by_the_timer() {
            // 終わらないプログラムを 2 つ動かしても、このタスク(カーネル)が動き続け、
            // ほかのプログラムも最後まで動く
            let a = boot::spawn_program("/bin/spin", &[b"spin"]).unwrap();
            let b = boot::spawn_program("/bin/spin", &[b"spin"]).unwrap();
            assert_eq!(boot::run_program("/bin/exit42", &[b"exit42"]), Ok(42));
            boot::kill(a, 9);
            boot::kill(b, 9);
            assert_eq!(boot::wait(a), 128 + 9);
            assert_eq!(boot::wait(b), 128 + 9);
        }

        #[test_case]
        fn fork_exec_wait_and_shebang_work_from_c() {
            assert_eq!(boot::run_program("/bin/forktest", &[b"forktest"]), Ok(0));
        }

        #[test_case]
        fn each_process_keeps_its_own_thread_pointer() {
            let a = boot::spawn_program("/bin/tls", &[b"tls"]).unwrap();
            let b = boot::spawn_program("/bin/tls", &[b"tls", b"x"]).unwrap();
            assert_eq!(boot::wait(a), 0);
            assert_eq!(boot::wait(b), 0);
        }

        #[test_case]
        fn each_process_keeps_its_own_fp_registers() {
            let a = boot::spawn_program("/bin/fpregs", &[b"fpregs"]).unwrap();
            let b = boot::spawn_program("/bin/fpregs", &[b"fpregs", b"x"]).unwrap();
            assert_eq!(boot::wait(a), 0);
            assert_eq!(boot::wait(b), 0);
        }

        #[test_case]
        fn tmpfs_supports_files_and_directories_from_c() {
            assert_eq!(boot::run_program("/bin/tmpfiles", &[b"tmpfiles"]), Ok(0));
        }

        #[test_case]
        fn timerfd_and_epoll_wake_a_program_periodically() {
            assert_eq!(boot::run_program("/bin/periodic", &[b"periodic"]), Ok(0));
        }

        #[test_case]
        fn busybox_applets_run() {
            let argv: [&[u8]; 3] = [b"busybox", b"echo", b"hello from busybox"];
            assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
            // ash で複数のコマンドと算術
            let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", b"x=$((6*7)); test $x = 42 && ls /etc"];
            assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
        }

        #[test_case]
        fn busybox_applets_are_reachable_through_symlinks() {
            // /bin/seq → busybox:argv[0] の名前でアプレットが選ばれる
            assert_eq!(boot::run_program("/bin/seq", &[b"seq", b"3"]), Ok(0));
            assert_eq!(boot::run_program("/bin/true", &[b"true"]), Ok(0));
            assert_eq!(boot::run_program("/bin/false", &[b"false"]), Ok(1));
        }

        #[test_case]
        fn busybox_shell_pipes_and_command_substitution_work() {
            let script = b"n=$(seq 1 100 | grep 7 | wc -l); echo \"lines with 7: $n\"; test $n -eq 19";
            let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
            assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
        }

        #[test_case]
        fn two_processes_talk_over_tcp_on_loopback() {
            // サーバー(nc -l)を後ろで動かし、クライアントがつながるまで試し直す
            // (シェルの wait は rt_sigsuspend を使うのでまだ使えない。受け取ったファイルができるまで待つ)
            // サーバーの標準入力は 2 秒閉じないパイプにする。/dev/null だとサーバーがすぐ FIN を送り、
            // BusyBox の nc のクライアントは、その EOF を読むと送る前に終わることがある
            let script = b"/bin/busybox sleep 2 | nc -l -p 7300 > /tmp/got & \
                for i in $(seq 20); do echo hello over tcp | nc 127.0.0.1 7300 && break; done; \
                for i in $(seq 1000); do test -s /tmp/got && break; done; \
                test \"$(cat /tmp/got)\" = \"hello over tcp\"";
            let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
            assert_eq!(boot::run_program("/bin/busybox", &argv), Ok(0));
        }

        #[test_case]
        fn programs_use_the_own_tcp_after_switching_the_default() {
            // 既定の TCP を自作に切り替えると、ふつうのプログラム(protocol 0 で作る nc)も自作の TCP を使う。
            // 待ち受けが /proc/pios/tcp(自作の TCP の一覧)に出ることで確かめる。
            // サーバーの nc は標準入力(/dev/null)の EOF ですぐに FIN を送り、クライアントの nc は FIN を
            // 読むと標準入力が残っていても終わる。`echo … | nc` だと echo が書く前に FIN が届くことがあり、
            // 何も送らずに 0 で終わる(Linux でも同じ)。送る中身はファイルから読ませ、最初の poll で
            // 必ず読めるようにする。受け取りはサーバーの nc の終わりを wait で待つ
            let script = b"echo own > /proc/sys/net/pios/tcp
                test \"$(cat /proc/sys/net/pios/tcp)\" = own || exit 7
                echo hello over own tcp > /tmp/msg_own
                nc -l -p 7310 < /dev/null > /tmp/got_own &
                server=$!
                ok=no
                for i in $(seq 200); do grep -q '^0.0.0.0:7310 .*LISTEN' /proc/pios/tcp && ok=yes && break; done
                test $ok = yes || exit 9
                nc 127.0.0.1 7310 < /tmp/msg_own || exit 8
                wait $server || exit 10
                test \"$(cat /tmp/got_own)\" = \"hello over own tcp\"";
            let argv: [&[u8]; 4] = [b"busybox", b"sh", b"-c", script];
            let r = boot::run_program("/bin/busybox", &argv);
            kernel::net::inet::set_default_tcp(b"smoltcp").unwrap();
            assert_eq!(r, Ok(0));
        }

        #[test_case]
        fn both_tcps_carry_a_bulk_transfer_over_loopback() {
            // 256KB を流し、全部が正しく届くことを確かめる。かかった時間は tcpbulk が出す(比べるため)
            for (proto, port) in [(&b"0"[..], &b"7320"[..]), (b"253", b"7321")] {
                let argv: [&[u8]; 4] = [b"tcpbulk", port, b"262144", proto];
                assert_eq!(boot::run_program("/bin/tcpbulk", &argv), Ok(0));
            }
        }

        #[test_case]
        fn dynamically_linked_programs_run_through_ld_musl() {
            assert_eq!(boot::run_program("/bin/dynhello", &[b"dynhello"]), Ok(0));
        }

        #[test_case]
        fn micropython_runs_code_and_scripts() {
            let argv: [&[u8]; 3] = [
                b"micropython",
                b"-c",
                b"import sys; assert sum(range(10)) == 45; print('Hello from MicroPython')",
            ];
            assert_eq!(boot::run_program("/bin/micropython", &argv), Ok(0));
            // ファイルの読み書き、os.listdir、sys.exit(3)
            let argv: [&[u8]; 2] = [b"micropython", b"/hello.py"];
            assert_eq!(boot::run_program("/bin/micropython", &argv), Ok(3));
        }

        #[test_case]
        fn a_realtime_task_wakes_on_time_despite_a_busy_task() {
            // 5ms 周期で起き、遅れの平均が 3ms 以内(低い優先度のタスクが CPU を回していても)。
            // 目覚ましがなく、ティック(10ms)でしか起こせなければ、平均は 5ms を超える(測ると 6.7ms)。
            // 最大で判定しないのは、ホストの都合で一度だけ大きく遅れることがあるため(WSL2 の QEMU では、
            // 目覚ましが働いていても平均 0.8〜1.6ms、最大は 1.7〜9.7ms だった)
            let argv: [&[u8]; 3] = [b"jitter", b"rt", b"3000"];
            assert_eq!(boot::run_program("/bin/jitter", &argv), Ok(0));
        }

        #[test_case]
        fn service_manager_runs_startup_periodic_and_restarting_services() {
            let argv: [&[u8]; 2] = [b"svcman", b"/etc/svcman-test.conf"];
            // startup 1 回 + 周期 3 回 + 失敗して起動し直し 3 回 = 7
            assert_eq!(boot::run_program("/bin/svcman", &argv), Ok(7));
        }

        #[test_case]
        fn procfs_shows_the_process_and_memory() {
            assert_eq!(boot::run_program("/bin/procread", &[b"procread"]), Ok(0));
        }

        #[test_case]
        fn fp_simd_is_usable() {
            let x = core::hint::black_box(1.5f64);
            assert_eq!(x * 2.0, 3.0);
        }
    };
}
