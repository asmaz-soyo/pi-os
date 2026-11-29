// alarm と setitimer(ITIMER_REAL):期限が来ると SIGALRM が届く。間隔を付ければ繰り返す。
// getitimer で残りの時間を見る。ハンドラがなければ、SIGALRM でプロセスが終わる
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static volatile int alarms;
static void on_alarm(int sig) { (void)sig; alarms++; }

static long now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    signal(SIGALRM, on_alarm);

    long t0 = now_ms();
    printf("alarm(1) returns the previous: %u\n", alarm(1));
    pause(); // SIGALRM で起きる
    long took = now_ms() - t0;
    printf("woken by SIGALRM: %d, after about a second: %d\n", alarms == 1, took >= 900 && took < 2000);

    // 50ms ごとに繰り返す
    struct itimerval it = {{0, 50000}, {0, 50000}};
    printf("setitimer: %d\n", setitimer(ITIMER_REAL, &it, NULL));
    while (alarms < 4) pause();
    struct itimerval cur;
    getitimer(ITIMER_REAL, &cur);
    printf("repeats, remaining at most the interval: %d\n",
           cur.it_value.tv_sec == 0 && cur.it_value.tv_usec <= 50000 && cur.it_interval.tv_usec == 50000);
    // 止める:古い値が返る
    struct itimerval off = {{0, 0}, {0, 0}}, old;
    setitimer(ITIMER_REAL, &off, &old);
    printf("stopped, old interval kept: %d\n", old.it_interval.tv_usec == 50000);
    getitimer(ITIMER_REAL, &cur);
    printf("now off: %d\n", cur.it_value.tv_sec == 0 && cur.it_value.tv_usec == 0);

    // alarm は前の残りの秒(切り上げ)を返す
    alarm(5);
    printf("alarm(0) returns the rest: %u\n", alarm(0));

    // 誤り
    struct itimerval bad = {{0, 0}, {0, 1000000}};
    printf("tv_usec too big: %s\n", setitimer(ITIMER_REAL, &bad, NULL) ? strerror(errno) : "ok");
    printf("unknown timer: %s\n", setitimer(7, &it, NULL) ? strerror(errno) : "ok");

    // ハンドラがなければ SIGALRM で終わる
    pid_t pid = fork();
    if (pid == 0) {
        signal(SIGALRM, SIG_DFL);
        alarm(1);
        for (;;) pause();
    }
    int st;
    waitpid(pid, &st, 0);
    printf("child ended by signal: %d\n", WIFSIGNALED(st) ? WTERMSIG(st) : 0);
    return 0;
}
