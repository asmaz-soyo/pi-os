// 例外は、起こしたスレッドへの同期のシグナルになる。ハンドラがあれば呼ばれ、siginfo の si_code と
// si_addr で何が起きたかが分かる。OpenSSL などは、CPU が命令を持っているかを、実際に試して SIGILL を
// 受け取るやり方で確かめる(ハンドラから siglongjmp で戻る)。
// ブロックされていたり、ハンドラがなかったりすれば、そのシグナルでプロセスが終わる。
#define _GNU_SOURCE
#include <setjmp.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

static sigjmp_buf back;
static volatile int got_sig, got_code;
static volatile uintptr_t got_addr;

static void handler(int sig, siginfo_t *si, void *ctx) {
    (void)ctx;
    got_sig = sig;
    got_code = si->si_code;
    got_addr = (uintptr_t)si->si_addr;
    siglongjmp(back, 1);
}

static void catch_with(int sig) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = handler;
    sa.sa_flags = SA_SIGINFO;
    sigaction(sig, &sa, NULL);
}

// 未定義の命令(udf #0)を実行する。その命令の場所を返す
extern char undefined_here[];
__asm__(".text\n.global undefined_here\nundefined_here: udf #0\nret\n");
static void run_undefined(void) { ((void (*)(void))undefined_here)(); }

static int child_signal(void (*f)(void)) {
    pid_t pid = fork();
    if (pid == 0) {
        f();
        _exit(0);
    }
    int st;
    waitpid(pid, &st, 0);
    return WIFSIGNALED(st) ? WTERMSIG(st) : -1;
}

static void blocked_undefined(void) {
    catch_with(SIGILL);
    sigset_t s;
    sigemptyset(&s);
    sigaddset(&s, SIGILL);
    sigprocmask(SIG_BLOCK, &s, NULL);
    run_undefined(); // ブロックしていても、同期の SIGILL は止められない
}

static void ignored_segv(void) {
    signal(SIGSEGV, SIG_IGN);
    *(volatile int *)16 = 1; // 無視にしていても、同期の SIGSEGV は無視できない
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    catch_with(SIGILL);
    if (sigsetjmp(back, 1) == 0) run_undefined();
    // si_code(Linux は ILL_ILLOPC)は比べない:qemu-user は別の値を入れる
    printf("SIGILL: %d, at the instruction: %d\n", got_sig == SIGILL,
           got_addr == (uintptr_t)undefined_here);

    catch_with(SIGSEGV);
    if (sigsetjmp(back, 1) == 0) (void)*(volatile int *)16;
    printf("SIGSEGV: %d, SEGV_MAPERR: %d, address: %d\n", got_sig == SIGSEGV,
           got_code == SEGV_MAPERR, got_addr == 16);

    char *page = mmap(NULL, 4096, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (sigsetjmp(back, 1) == 0) page[8] = 1;
    printf("SIGSEGV: %d, SEGV_ACCERR: %d, address: %d\n", got_sig == SIGSEGV,
           got_code == SEGV_ACCERR, got_addr == (uintptr_t)page + 8);

    // 戻ったあとも、ハンドラの中でマスクされたシグナルは元に戻っている(siglongjmp が戻す)
    if (sigsetjmp(back, 1) == 0) run_undefined();
    printf("caught again: %d\n", got_sig == SIGILL);

    // ここからは子の中で、ハンドラなしで試す
    signal(SIGILL, SIG_DFL);
    signal(SIGSEGV, SIG_DFL);

    printf("unhandled SIGILL ends the process with: %d\n", child_signal(run_undefined));
    printf("blocked SIGILL ends the process with: %d\n", child_signal(blocked_undefined));
    printf("ignored SIGSEGV ends the process with: %d\n", child_signal(ignored_segv));
    return 0;
}
