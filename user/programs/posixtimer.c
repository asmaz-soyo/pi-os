// POSIX タイマ(timer_create):シグナル(SA_SIGINFO で si_code と si_value)、取りこぼし
// (sigwaitinfo の si_overrun と timer_getoverrun)、SIGEV_THREAD(musl がスレッドを立てる)、
// SIGEV_NONE、TIMER_ABSTIME、timer_gettime と timer_delete
#define _GNU_SOURCE
#include <errno.h>
#include <semaphore.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

static volatile int ticks, last_code, last_value;

static void on_tick(int sig, siginfo_t *si, void *uc) {
    (void)sig;
    (void)uc;
    ticks++;
    last_code = si->si_code;
    last_value = si->si_value.sival_int;
}

static sem_t called;
static volatile int calls, call_value;

static void on_thread(union sigval v) {
    call_value = v.sival_int;
    calls++;
    sem_post(&called);
}

static void arm(timer_t t, long first_ns, long every_ns, int flags) {
    struct itimerspec its = {{every_ns / 1000000000, every_ns % 1000000000},
                             {first_ns / 1000000000, first_ns % 1000000000}};
    if (timer_settime(t, flags, &its, 0) != 0) perror("timer_settime");
}

static void nap_ms(long ms) {
    struct timespec t = {0, ms * 1000000};
    while (nanosleep(&t, &t) != 0 && errno == EINTR) {}
}

int main(void) {
    // 1. SIGEV_SIGNAL:10ms ごとに SIGUSR1、値 42
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = on_tick;
    sa.sa_flags = SA_SIGINFO;
    sigaction(SIGUSR1, &sa, 0);
    struct sigevent sev;
    memset(&sev, 0, sizeof sev);
    sev.sigev_notify = SIGEV_SIGNAL;
    sev.sigev_signo = SIGUSR1;
    sev.sigev_value.sival_int = 42;
    timer_t t1;
    if (timer_create(CLOCK_MONOTONIC, &sev, &t1) != 0) return 1;
    sigset_t usr1, old;
    sigemptyset(&usr1);
    sigaddset(&usr1, SIGUSR1);
    sigprocmask(SIG_BLOCK, &usr1, &old);
    arm(t1, 10000000, 10000000, 0);
    while (ticks < 3) sigsuspend(&old);
    arm(t1, 0, 0, 0);
    sigprocmask(SIG_SETMASK, &old, 0);
    printf("signal: %d ticks, code %s, value %d\n", ticks,
           last_code == SI_TIMER ? "SI_TIMER" : "?", last_value);

    // 2. ブロックしたまま 1ms ごと:保留は 1 つだけで、残りは取りこぼしに数える
    sigset_t usr2;
    sigemptyset(&usr2);
    sigaddset(&usr2, SIGUSR2);
    sigprocmask(SIG_BLOCK, &usr2, 0);
    sev.sigev_signo = SIGUSR2;
    sev.sigev_value.sival_int = 5;
    timer_t t2;
    if (timer_create(CLOCK_MONOTONIC, &sev, &t2) != 0) return 2;
    arm(t2, 1000000, 1000000, 0);
    nap_ms(30);
    siginfo_t si;
    int sig = sigwaitinfo(&usr2, &si);
    // timer_getoverrun は、最後に受け取ったシグナルの取りこぼし。設定し直すと 0 に戻る
    int got = timer_getoverrun(t2);
    arm(t2, 0, 0, 0);
    printf("sigwaitinfo: %s, code %s, value %d, overrun %s, getoverrun %s, after settime %d\n",
           sig == SIGUSR2 ? "SIGUSR2" : "?", si.si_code == SI_TIMER ? "SI_TIMER" : "?",
           si.si_value.sival_int, si.si_overrun > 0 ? "yes" : "no",
           got == si.si_overrun ? "same" : "differs", timer_getoverrun(t2));
    timer_delete(t2);

    // 3. SIGEV_THREAD:期限ごとに、別のスレッドで関数が呼ばれる
    sem_init(&called, 0, 0);
    struct sigevent tev;
    memset(&tev, 0, sizeof tev);
    tev.sigev_notify = SIGEV_THREAD;
    tev.sigev_notify_function = on_thread;
    tev.sigev_value.sival_int = 7;
    timer_t t3;
    if (timer_create(CLOCK_MONOTONIC, &tev, &t3) != 0) return 3;
    arm(t3, 5000000, 5000000, 0);
    sem_wait(&called);
    sem_wait(&called);
    timer_delete(t3);
    printf("thread: called at least twice, value %d\n", call_value);

    // 4. SIGEV_NONE:知らせずに止まる。timer_gettime で残りを見る
    struct sigevent nev;
    memset(&nev, 0, sizeof nev);
    nev.sigev_notify = SIGEV_NONE;
    timer_t t4;
    if (timer_create(CLOCK_MONOTONIC, &nev, &t4) != 0) return 4;
    arm(t4, 1000000000, 0, 0);
    struct itimerspec cur;
    timer_gettime(t4, &cur);
    int armed = cur.it_value.tv_sec == 0 ? cur.it_value.tv_nsec > 0 : cur.it_value.tv_sec == 1;
    arm(t4, 20000000, 0, 0);
    nap_ms(40);
    timer_gettime(t4, &cur);
    printf("none: armed %s, expired %s\n", armed ? "yes" : "no",
           cur.it_value.tv_sec == 0 && cur.it_value.tv_nsec == 0 ? "quietly" : "?");

    // 5. TIMER_ABSTIME:実時間の時計の 20ms 先
    timer_t t5;
    sev.sigev_signo = SIGUSR2;
    if (timer_create(CLOCK_REALTIME, &sev, &t5) != 0) return 5;
    struct timespec now;
    clock_gettime(CLOCK_REALTIME, &now);
    long at = now.tv_nsec + 20000000;
    struct itimerspec abs = {{0, 0}, {now.tv_sec + at / 1000000000, at % 1000000000}};
    timer_settime(t5, TIMER_ABSTIME, &abs, 0);
    sig = sigwaitinfo(&usr2, &si);
    struct timespec after;
    clock_gettime(CLOCK_REALTIME, &after);
    int late = after.tv_sec > abs.it_value.tv_sec ||
               (after.tv_sec == abs.it_value.tv_sec && after.tv_nsec >= abs.it_value.tv_nsec);
    printf("abstime: %s, not early %s\n", sig == SIGUSR2 ? "SIGUSR2" : "?", late ? "yes" : "no");

    // 6. 消したタイマは使えない
    timer_delete(t5);
    timer_delete(t4);
    timer_delete(t1);
    errno = 0;
    printf("deleted: %s\n", timer_gettime(t1, &cur) == -1 && errno == EINVAL ? "EINVAL" : "?");
    return 0;
}
