// ユーザー空間から仮想カウンタ(CNTVCT_EL0)と周波数(CNTFRQ_EL0)を直接読む。
// Linux は CNTKCTL_EL1.EL0VCTEN を立てて、これを許している(vDSO の clock_gettime も使う)。
// uv(の中のライブラリ)も、時間を測るのにこれを読む。
#include <stdint.h>
#include <stdio.h>
#include <time.h>

static uint64_t cntvct(void) {
    uint64_t v;
    __asm__ volatile("isb; mrs %0, cntvct_el0" : "=r"(v));
    return v;
}

static uint64_t cntfrq(void) {
    uint64_t f;
    __asm__ volatile("mrs %0, cntfrq_el0" : "=r"(f));
    return f;
}

static uint64_t now_ns(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (uint64_t)t.tv_sec * 1000000000u + t.tv_nsec;
}

int main(void) {
    uint64_t freq = cntfrq();
    uint64_t c0 = cntvct(), t0 = now_ns();
    struct timespec nap = {0, 20 * 1000000};
    nanosleep(&nap, NULL);
    uint64_t c1 = cntvct(), t1 = now_ns();
    uint64_t counted_ns = (c1 - c0) * 1000000000u / freq;
    uint64_t clock_ns = t1 - t0;
    printf("frequency known: %d\n", freq > 0);
    printf("counter moves forward: %d\n", c1 > c0);
    // カウンタで測った時間と clock_gettime の時間は、ほぼ同じ(2 割以内)
    printf("agrees with clock_gettime: %d\n",
           counted_ns * 10 >= clock_ns * 8 && counted_ns * 10 <= clock_ns * 12);
    return 0;
}
