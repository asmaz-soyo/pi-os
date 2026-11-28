// flock:ロックは開いたファイルに付く。別に開いたものとはぶつかり、fork した子とは共有する。
// ほかが持っていれば待ち、持ち主が終わる(最後の fd が閉じられる)と取れる。
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/file.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define PATH "/tmp/pios-flock-test"

static void show(const char *what, int r) {
    printf("%s: %d %s\n", what, r, r == 0 ? "ok" : strerror(errno));
}

static void nap_ms(long ms) {
    struct timespec t = {0, ms * 1000000};
    nanosleep(&t, NULL);
}

static long now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

int main(void) {
    int a = open(PATH, O_RDWR | O_CREAT, 0600);
    int b = open(PATH, O_RDWR);
    show("a exclusive", flock(a, LOCK_EX));
    show("b shared, no wait", flock(b, LOCK_SH | LOCK_NB));
    show("a unlock", flock(a, LOCK_UN));
    show("b shared", flock(b, LOCK_SH | LOCK_NB));
    show("a shared too", flock(a, LOCK_SH | LOCK_NB));
    show("a to exclusive, no wait", flock(a, LOCK_EX | LOCK_NB));
    flock(a, LOCK_UN);
    flock(b, LOCK_UN);
    show("bad operation", flock(a, 0));
    show("bad fd", flock(99, LOCK_EX));

    // 子が別に開いて排他で持ち、50ms 後に終わる。親は待てば取れる
    int ready[2];
    pipe(ready);
    pid_t child = fork();
    if (child == 0) {
        int c = open(PATH, O_RDWR);
        flock(c, LOCK_EX);
        write(ready[1], "x", 1);
        nap_ms(50);
        _exit(0); // 閉じるとロックが外れる
    }
    char x;
    read(ready[0], &x, 1);
    show("parent, no wait", flock(a, LOCK_EX | LOCK_NB));
    long t0 = now_ms();
    show("parent waits", flock(a, LOCK_EX));
    printf("waited for the child: %d\n", now_ms() - t0 >= 20);
    int st;
    waitpid(child, &st, 0);

    // fork した子は同じ開いたファイルを持つので、子が外すと親のロックも外れる
    child = fork();
    if (child == 0) {
        flock(a, LOCK_UN);
        _exit(0);
    }
    waitpid(child, &st, 0);
    show("b after the child unlocked a", flock(b, LOCK_EX | LOCK_NB));
    unlink(PATH);
    return 0;
}
