// pidfd_open:プロセスを指す fd。プロセスが終わると「読める」(POLLIN)になり、poll や epoll で
// 待てる。tokio は子が終わるのを待つのに、これを先に試す。
#define _GNU_SOURCE
#include <errno.h>
#include <poll.h>
#include <stdio.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static void show(const char *what, long r) {
    printf("%s: %s\n", what, r >= 0 ? "ok" : strerror(errno));
}

static int pidfd_open(pid_t pid, unsigned flags) { return syscall(SYS_pidfd_open, pid, flags); }

int main(void) {
    pid_t pid = fork();
    if (pid == 0) {
        struct timespec t = {0, 100 * 1000000};
        nanosleep(&t, NULL);
        return 5;
    }
    int fd = pidfd_open(pid, 0);
    show("pidfd_open(child)", fd);
    struct pollfd p = {.fd = fd, .events = POLLIN};
    printf("ready while running: %d\n", poll(&p, 1, 0));
    printf("ready after exit: %d, POLLIN: %d\n", poll(&p, 1, 5000), (p.revents & POLLIN) != 0);
    char b[8];
    show("read a pidfd", read(fd, b, sizeof b));
    int st;
    printf("waitpid still works: %d, exit %d\n", waitpid(pid, &st, 0) == pid, WEXITSTATUS(st));
    close(fd);

    int me = pidfd_open(getpid(), 0);
    show("pidfd_open(self)", me);
    p.fd = me;
    printf("self not ready: %d\n", poll(&p, 1, 0));
    close(me);
    show("pidfd_open(no such process)", pidfd_open(999999, 0));
    show("pidfd_open with bad flags", pidfd_open(getpid(), 1));
    show("pidfd_open(0)", pidfd_open(0, 0));
    return 0;
}
