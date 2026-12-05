// 複数のコアで動くスレッドが、互いを壊さないか:
// 1. それぞれが自分の TLS(__thread と pthread_self)を確かめ続け、ミューテックスで数を足す
// 2. それぞれが mmap・mprotect・madvise・munmap を繰り返し、中身が正しいかを確かめる
//    (同じアドレス空間のページテーブルを、4 つのコアから同時に変える)
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <sched.h>
#include <sys/mman.h>

#define THREADS 4
#define ROUNDS 200000
#define MM_ROUNDS 300
#define LEN (64 * 1024)

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static long total;
static __thread long mine;
static int bad;
static unsigned long shared[THREADS * 16];

static void fail(long id, const char *what, int round) {
    __atomic_store_n(&bad, 1, __ATOMIC_SEQ_CST);
    printf("thread %ld: %s at round %d\n", id, what, round);
}

static void *work(void *arg) {
    long id = (long)arg;
    pthread_t self = pthread_self();
    mine = id;
    for (int i = 0; i < ROUNDS; i++) {
        if (mine != id || !pthread_equal(pthread_self(), self)) {
            fail(id, "tls changed", i);
            return 0;
        }
        pthread_mutex_lock(&lock);
        total++;
        pthread_mutex_unlock(&lock);
        if (i % 1000 == 0) sched_yield();
    }
    for (int i = 0; i < MM_ROUNDS; i++) {
        unsigned char *p = mmap(0, LEN, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (p == MAP_FAILED) { fail(id, "mmap", i); return 0; }
        for (int j = 0; j < LEN; j++) if (p[j]) { fail(id, "fresh page not zero", i); return 0; }
        memset(p, (int)(id * 16 + i % 16 + 1), LEN);
        mprotect(p, LEN, PROT_READ);
        for (int j = 0; j < LEN; j += 512)
            if (p[j] != (unsigned char)(id * 16 + i % 16 + 1)) { fail(id, "lost data after mprotect", i); return 0; }
        mprotect(p, LEN, PROT_READ | PROT_WRITE);
        madvise(p, LEN / 2, MADV_DONTNEED);
        for (int j = 0; j < LEN / 2; j += 512) if (p[j]) { fail(id, "not zero after DONTNEED", i); return 0; }
        for (int j = LEN / 2; j < LEN; j += 512)
            if (p[j] != (unsigned char)(id * 16 + i % 16 + 1)) { fail(id, "DONTNEED took too much", i); return 0; }
        munmap(p, LEN);
        shared[id * 16]++;
        if (shared[id * 16] != (unsigned long)i + 1) { fail(id, "lost write to shared array", i); return 0; }
    }
    return 0;
}

int main(void) {
    pthread_t t[THREADS];
    for (long i = 1; i < THREADS; i++) pthread_create(&t[i], 0, work, (void *)i);
    work(0);
    for (int i = 1; i < THREADS; i++) pthread_join(t[i], 0);
    printf("total %ld (want %ld)%s\n", total, (long)THREADS * ROUNDS, bad ? ", broken" : "");
    return total == (long)THREADS * ROUNDS && !bad ? 0 : 1;
}
