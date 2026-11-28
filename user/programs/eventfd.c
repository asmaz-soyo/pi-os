// eventfd:数えの出し入れ、セマフォ、非ブロッキング、別のスレッドからの書き込みで
// read と epoll の待ちが終わること(tokio が epoll で待つスレッドを起こすのと同じ使い方)。
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <time.h>
#include <unistd.h>

static int efd;

static void *poke(void *arg) {
    struct timespec t = {0, 50 * 1000000};
    nanosleep(&t, NULL);
    uint64_t n = (uint64_t)(uintptr_t)arg;
    write(efd, &n, 8);
    return NULL;
}

static void show_read(const char *what, int fd) {
    uint64_t v = 0;
    ssize_t r = read(fd, &v, 8);
    if (r < 0)
        printf("%s: -1 %s\n", what, strerror(errno));
    else
        printf("%s: %zd bytes, %llu\n", what, r, (unsigned long long)v);
}

int main(void) {
    // 足していき、read で全部を受け取る
    efd = eventfd(3, 0);
    uint64_t five = 5, two = 2;
    show_read("initial", efd);
    write(efd, &five, 8);
    write(efd, &two, 8);
    show_read("after 5 + 2", efd);

    // 別のスレッドが書くまで、read は待つ
    pthread_t t;
    pthread_create(&t, NULL, poke, (void *)(uintptr_t)42);
    show_read("blocking read", efd);
    pthread_join(t, NULL);

    // epoll でも待てる
    int ep = epoll_create1(0);
    struct epoll_event ev = {.events = EPOLLIN, .data.u64 = 7};
    epoll_ctl(ep, EPOLL_CTL_ADD, efd, &ev);
    pthread_create(&t, NULL, poke, (void *)(uintptr_t)1);
    struct epoll_event got;
    int n = epoll_wait(ep, &got, 1, 5000);
    printf("epoll: %d event(s), data %llu, EPOLLIN %d\n", n, (unsigned long long)got.data.u64,
           (got.events & EPOLLIN) != 0);
    pthread_join(t, NULL);
    show_read("after epoll", efd);
    printf("epoll again (nothing left): %d\n", epoll_wait(ep, &got, 1, 0));

    // セマフォは 1 ずつ。非ブロッキングなら、空のとき EAGAIN
    int sem = eventfd(2, EFD_SEMAPHORE | EFD_NONBLOCK | EFD_CLOEXEC);
    show_read("semaphore 1", sem);
    show_read("semaphore 2", sem);
    show_read("semaphore empty", sem);
    printf("cloexec: %d\n", (fcntl(sem, F_GETFD) & FD_CLOEXEC) != 0);

    // 短いバッファと、書けない値
    char small[4];
    printf("short read: %zd %s\n", read(sem, small, 4), strerror(errno));
    uint64_t max = UINT64_MAX;
    printf("write max: %zd %s\n", write(sem, &max, 8), strerror(errno));
    return 0;
}
