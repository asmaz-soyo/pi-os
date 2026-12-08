// ptrace:小さな strace。子は PTRACE_TRACEME してから自分を "child" で execve し、write と
// _exit(7) をする。親は PTRACE_SYSCALL で 1 つずつ止めて、システムコールの番号(x8)と引数、
// 戻り値(x0)をレジスタから読み、write の中身は PTRACE_PEEKDATA で子のメモリから読む
// (qemu-aarch64 は ptrace を持たないので、互換テストではなく QEMU の結合テストで確かめる)
#define _GNU_SOURCE
#include <elf.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>

struct regs {
    unsigned long x[31], sp, pc, pstate;
};

static int fail(const char *what) {
    printf("ptrace: FAIL %s\n", what);
    return 1;
}

int main(int argc, char **argv) {
    if (argc > 1 && strcmp(argv[1], "child") == 0) {
        write(1, "hi from the tracee\n", 19);
        _exit(7);
    }
    pid_t pid = fork();
    if (pid == 0) {
        ptrace(PTRACE_TRACEME, 0, 0, 0);
        execl("/proc/self/exe", "ptrace", "child", (char *)0);
        _exit(99);
    }
    int st;
    // execve のあと、SIGTRAP で止まる(WUNTRACED なしでも報告される)
    if (waitpid(pid, &st, 0) != pid || !WIFSTOPPED(st) || WSTOPSIG(st) != SIGTRAP)
        return fail("no exec stop");
    if (ptrace(PTRACE_SETOPTIONS, pid, 0, PTRACE_O_TRACESYSGOOD) != 0) return fail("setoptions");
    int entering = 1, calls = 0, saw_write = 0, write_ret = -1, saw_exit = 0;
    for (;;) {
        if (ptrace(PTRACE_SYSCALL, pid, 0, 0) != 0) return fail("PTRACE_SYSCALL");
        if (waitpid(pid, &st, 0) != pid) return fail("waitpid");
        if (WIFEXITED(st)) break;
        if (!WIFSTOPPED(st) || WSTOPSIG(st) != (SIGTRAP | 0x80)) return fail("not a syscall stop");
        struct regs r;
        struct iovec iov = {&r, sizeof r};
        if (ptrace(PTRACE_GETREGSET, pid, NT_PRSTATUS, &iov) != 0 || iov.iov_len != sizeof r)
            return fail("getregset");
        if (entering) {
            calls++;
            if (r.x[8] == SYS_write && r.x[0] == 1) {
                // 書く中身(x1 の指す所)を子のメモリから 8 バイトずつ読む
                char buf[24] = {0};
                for (unsigned i = 0; i < 16; i += 8) {
                    long w = ptrace(PTRACE_PEEKDATA, pid, r.x[1] + i, 0);
                    memcpy(buf + i, &w, 8);
                }
                printf("ptrace: write(1, \"%.16s...\", %lu)\n", buf, r.x[2]);
                saw_write = strncmp(buf, "hi from the trac", 16) == 0;
            }
            if (r.x[8] == SYS_exit || r.x[8] == SYS_exit_group) {
                printf("ptrace: exit(%lu)\n", r.x[0]);
                saw_exit = r.x[0] == 7;
            }
        } else if (r.x[8] == SYS_write && saw_write && write_ret < 0) {
            write_ret = (int)r.x[0];
            printf("ptrace: write returned %d\n", write_ret);
        }
        entering = !entering;
    }
    printf("ptrace: child exited %d after %d syscalls\n", WEXITSTATUS(st), calls);
    if (!saw_write) return fail("write not seen");
    if (write_ret != 19) return fail("write return value");
    if (!saw_exit || WEXITSTATUS(st) != 7) return fail("exit");
    // 見張っていないプロセスには使えない
    if (ptrace(PTRACE_CONT, 1, 0, 0) != -1) return fail("CONT on pid 1");
    puts("ptrace: ok");
    return 0;
}
