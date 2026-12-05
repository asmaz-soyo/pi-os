// CPU 時間:回っている間は増え、眠っている間は増えない(getrusage と CLOCK_*_CPUTIME_ID)
#include <stdio.h>
#include <sys/resource.h>
#include <time.h>

static double now(clockid_t c) {
    struct timespec t;
    clock_gettime(c, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

static double user_time(int who) {
    struct rusage r;
    getrusage(who, &r);
    return r.ru_utime.tv_sec + r.ru_utime.tv_usec / 1e6;
}

int main(void) {
    // 0.3 秒(壁の時計で)回る
    double start = now(CLOCK_MONOTONIC), cpu0 = now(CLOCK_PROCESS_CPUTIME_ID);
    double u0 = user_time(RUSAGE_SELF), t0 = now(CLOCK_THREAD_CPUTIME_ID);
    volatile unsigned long x = 0;
    while (now(CLOCK_MONOTONIC) - start < 0.3) {
        for (int i = 0; i < 100000; i++) x += i;
    }
    double spun = now(CLOCK_PROCESS_CPUTIME_ID) - cpu0;
    printf("spinning counts as cpu time: %s\n", spun > 0.15 ? "yes" : "no");
    printf("most of it in user space: %s\n", user_time(RUSAGE_SELF) - u0 > 0.1 ? "yes" : "no");
    printf("thread clock moves too: %s\n", now(CLOCK_THREAD_CPUTIME_ID) - t0 > 0.15 ? "yes" : "no");
    printf("rusage_thread works: %s\n", user_time(RUSAGE_THREAD) > 0.1 ? "yes" : "no");
    // 0.3 秒眠る
    double cpu1 = now(CLOCK_PROCESS_CPUTIME_ID);
    struct timespec s = {0, 300000000};
    nanosleep(&s, 0);
    printf("sleeping does not: %s\n", now(CLOCK_PROCESS_CPUTIME_ID) - cpu1 < 0.05 ? "yes" : "no");
    return 0;
}
