// /proc/self は、呼んだプロセス(スレッドのグループ)の番号を指すシンボリックリンク。
// スレッドから見ても、プロセスの番号(getpid)を指す
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static void check(const char *who) {
    char buf[32] = {0};
    ssize_t n = readlink("/proc/self", buf, sizeof buf - 1);
    printf("%s: /proc/self is a link to my pid: %d\n", who, n > 0 && atoi(buf) == getpid());
    struct stat st;
    printf("%s: /proc/self/exe exists: %d\n", who, stat("/proc/self/exe", &st) == 0);
    struct stat l;
    lstat("/proc/self", &l);
    printf("%s: lstat says link: %d\n", who, S_ISLNK(l.st_mode));
}

static void *worker(void *arg) {
    (void)arg;
    check("thread");
    return NULL;
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    check("main");
    pthread_t t;
    pthread_create(&t, NULL, worker, NULL);
    pthread_join(t, NULL);
    return 0;
}
