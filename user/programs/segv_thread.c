// 致命的な例外(ここでは NULL の読み出し)は、例外を起こしたスレッドだけでなく、プロセス
// (スレッドのグループ)全体を終わらせる。Linux では SIGSEGV の既定の動作はグループ全体に効く。
// 子のプロセスの中で、別のスレッドが落ち、main は pthread_join で待ち続ける。親は子の終わり方を見る。
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static void *crash(void *arg) {
    (void)arg;
    struct timespec t = {0, 20 * 1000000};
    nanosleep(&t, NULL); // main が join で待ち始めてから
    return (void *)(long)*(volatile int *)0;
}

int main(void) {
    pid_t pid = fork();
    if (pid == 0) {
        pthread_t t;
        pthread_create(&t, NULL, crash, NULL);
        pthread_join(t, NULL); // 落ちたスレッドは戻らないので、ずっと待つ
        printf("child: join returned (should not happen)\n");
        return 0;
    }
    // 3 秒待っても終わらなければ、残ったスレッドが動いている
    int st = 0;
    for (int i = 0; i < 300 && waitpid(pid, &st, WNOHANG) == 0; i++) {
        struct timespec t = {0, 10 * 1000000};
        nanosleep(&t, NULL);
        if (i == 299) {
            printf("child still running after 3s\n");
            kill(pid, SIGKILL);
            waitpid(pid, &st, 0);
        }
    }
    printf("signaled: %d, signal: %d\n", WIFSIGNALED(st), WIFSIGNALED(st) ? WTERMSIG(st) : 0);
    return 0;
}
