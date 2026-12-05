// 4 つのスレッドが同時に回れるか:4 つが壁の時計で 0.5 秒ずつ回り、プロセスの CPU 時間を測る。
// コアが 1 つなら CPU 時間は壁の時計とほぼ同じ(1 倍)、4 つなら 4 倍近くになる
#include <pthread.h>
#include <stdio.h>
#include <time.h>

static double now(clockid_t c) {
    struct timespec t;
    clock_gettime(c, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

static void *spin(void *arg) {
    double until = *(double *)arg;
    volatile unsigned long x = 0;
    while (now(CLOCK_MONOTONIC) < until)
        for (int i = 0; i < 10000; i++) x += i;
    return 0;
}

int main(void) {
    double wall0 = now(CLOCK_MONOTONIC), cpu0 = now(CLOCK_PROCESS_CPUTIME_ID);
    double until = wall0 + 0.5;
    pthread_t t[3];
    for (int i = 0; i < 3; i++) pthread_create(&t[i], 0, spin, &until);
    spin(&until);
    for (int i = 0; i < 3; i++) pthread_join(t[i], 0);
    double wall = now(CLOCK_MONOTONIC) - wall0, cpu = now(CLOCK_PROCESS_CPUTIME_ID) - cpu0;
    printf("wall %.2fs, cpu %.2fs, %.1f cores busy\n", wall, cpu, cpu / wall);
    return cpu / wall > 2.5 ? 0 : 1;
}
