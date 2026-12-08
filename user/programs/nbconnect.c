// ノンブロッキングの connect:EINPROGRESS ですぐ返り、つながると書けるようになる。
// 結果は getsockopt(SO_ERROR) で分かる。断られたときも同じ(ECONNREFUSED)
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

static int so_error(int fd) {
    int e = -1;
    socklen_t len = sizeof e;
    getsockopt(fd, SOL_SOCKET, SO_ERROR, &e, &len);
    return e;
}

int main(void) {
    int l = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in addr = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    socklen_t len = sizeof addr;
    bind(l, (struct sockaddr *)&addr, sizeof addr);
    listen(l, 1);
    getsockname(l, (struct sockaddr *)&addr, &len);

    int c = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
    int r = connect(c, (struct sockaddr *)&addr, sizeof addr);
    printf("connect: %s\n", r == -1 && errno == EINPROGRESS ? "EINPROGRESS" : r == 0 ? "0" : strerror(errno));
    struct pollfd pfd = {c, POLLOUT, 0};
    int n = poll(&pfd, 1, 1000);
    printf("poll: %d, POLLOUT %s, SO_ERROR %d\n", n, pfd.revents & POLLOUT ? "yes" : "no", so_error(c));
    // つながったあと最初の connect は 0、その次は EISCONN
    r = connect(c, (struct sockaddr *)&addr, sizeof addr);
    printf("connect again: %d\n", r);
    errno = 0;
    r = connect(c, (struct sockaddr *)&addr, sizeof addr);
    printf("and again: %s\n", errno == EISCONN ? "EISCONN" : strerror(errno));
    int s = accept(l, 0, 0);
    write(c, "ok", 2);
    char buf[4] = {0};
    read(s, buf, sizeof buf);
    printf("data: %s\n", buf);
    close(s);
    close(c);

    // 閉じたポート:断られる(すぐ ECONNREFUSED か、EINPROGRESS のあとで SO_ERROR に)
    close(l);
    c = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
    r = connect(c, (struct sockaddr *)&addr, sizeof addr);
    int refused;
    if (r == -1 && errno == ECONNREFUSED) {
        refused = 1;
    } else if (r == -1 && errno == EINPROGRESS) {
        poll(&pfd, 1, 1000);
        pfd.fd = c;
        poll(&pfd, 1, 1000);
        refused = so_error(c) == ECONNREFUSED;
    } else {
        refused = 0;
    }
    printf("closed port: refused %s, SO_ERROR afterwards %d\n", refused ? "yes" : "no", so_error(c));
    return 0;
}
