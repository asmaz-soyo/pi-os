// 子の CPU 時間:wait4 の rusage と getrusage(RUSAGE_CHILDREN)に、回収した子の分が入る
#include <stdio.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static double secs(struct timeval t) { return t.tv_sec + t.tv_usec / 1e6; }

static double mono(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

int main(void) {
    struct rusage r;
    getrusage(RUSAGE_CHILDREN, &r);
    printf("no children yet: %s\n", secs(r.ru_utime) == 0 ? "yes" : "no");
    pid_t c = fork();
    if (c == 0) {
        double start = mono();
        volatile unsigned long x = 0;
        while (mono() - start < 0.3)
            for (int i = 0; i < 100000; i++) x += i;
        _exit(0);
    }
    int st;
    struct rusage w;
    wait4(c, &st, 0, &w);
    printf("wait4 reports the child's cpu time: %s\n", secs(w.ru_utime) > 0.15 ? "yes" : "no");
    getrusage(RUSAGE_CHILDREN, &r);
    printf("rusage_children includes it: %s\n", secs(r.ru_utime) > 0.15 ? "yes" : "no");
    getrusage(RUSAGE_SELF, &r);
    printf("the parent itself stayed idle: %s\n", secs(r.ru_utime) < 0.1 ? "yes" : "no");
    return 0;
}
