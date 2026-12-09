// ほかのコアに「選び直して」と頼む(コア間割り込み)が要る場面の遅れを測る。
// H(SCHED_FIFO 50)が、パイプで L(SCHED_FIFO 10)を起こす。H のコアでは H の方が上なので、
// L はそこでは動けない。ほかの 3 つのコアは、普通の優先度のスレッドが回っている。
// L がすぐ動くには、そのどれかのコアに選び直してもらう必要がある
#include <pthread.h>
#include <sched.h>
#include <stdio.h>
#include <time.h>
#include <sys/syscall.h>
#include <unistd.h>

#define ROUNDS 20
static int fds[2];
static volatile int done;
static double woke[ROUNDS], sent[ROUNDS];

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

static void fifo(int prio) {
    // musl の sched_setscheduler は ENOSYS を返すだけなので、システムコールを直接呼ぶ
    struct sched_param sp = {.sched_priority = prio};
    syscall(SYS_sched_setscheduler, 0, SCHED_FIFO, &sp);
}

static void *spinner(void *arg) {
    (void)arg;
    while (!done) {}
    return 0;
}

static void *low(void *arg) {
    (void)arg;
    fifo(10);
    char c;
    for (int i = 0; i < ROUNDS; i++) {
        read(fds[0], &c, 1);
        woke[i] = now();
    }
    return 0;
}

int main(void) {
    pipe(fds);
    pthread_t s[3], l;
    pthread_create(&l, 0, low, 0);
    for (int i = 0; i < 3; i++) pthread_create(&s[i], 0, spinner, 0);
    fifo(50);
    usleep(50000);
    for (int i = 0; i < ROUNDS; i++) {
        sent[i] = now();
        write(fds[1], "x", 1);
        // 起こしたあとも 30ms このコアで回る(L にこのコアを渡さない)
        while (now() - sent[i] < 0.03) {}
        usleep(1000);
    }
    done = 1;
    pthread_join(l, 0);
    for (int i = 0; i < 3; i++) pthread_join(s[i], 0);
    double max = 0, sum = 0;
    for (int i = 0; i < ROUNDS; i++) {
        double d = woke[i] - sent[i];
        sum += d;
        if (d > max) max = d;
    }
    printf("wake on another core: avg %.0f us, max %.0f us\n", sum / ROUNDS * 1e6, max * 1e6);
    // tick(10ms)を待つと、遅れは平均 5ms、最大 10ms になる。コア間割り込みで起こせていれば
    // 平均はずっと短い。最大は QEMU のスレッドがホストで待たされると延びるので、1 tick 未満だけを見る
    // (前は「最大 4ms 未満」で、ホストが忙しいと落ちた)
    return sum / ROUNDS < 0.0025 && max < 0.010 ? 0 : 1;
}
