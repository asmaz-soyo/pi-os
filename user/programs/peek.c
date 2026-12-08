// recv の MSG_PEEK:読んでもデータを消さない。TCP、UDP(127.0.0.1)、AF_UNIX のストリームと SEQPACKET
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

static void show(const char *what, int fd) {
    char buf[16];
    ssize_t a = recv(fd, buf, 3, MSG_PEEK);
    printf("%s: peek 3 -> %zd \"%.*s\"", what, a, (int)(a > 0 ? a : 0), buf);
    ssize_t b = recv(fd, buf, sizeof buf, MSG_PEEK);
    printf(", peek all -> %zd", b);
    ssize_t c = recv(fd, buf, sizeof buf, 0);
    printf(", read -> %zd \"%.*s\"", c, (int)(c > 0 ? c : 0), buf);
    errno = 0;
    ssize_t d = recv(fd, buf, sizeof buf, MSG_PEEK | MSG_DONTWAIT);
    printf(", then peek -> %zd %s\n", d, errno == EAGAIN ? "EAGAIN" : "?");
}

int main(void) {
    // TCP:つないで送り、相手側で覗く
    int l = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in addr = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    socklen_t len = sizeof addr;
    bind(l, (struct sockaddr *)&addr, sizeof addr);
    listen(l, 1);
    getsockname(l, (struct sockaddr *)&addr, &len);
    int c = socket(AF_INET, SOCK_STREAM, 0);
    if (connect(c, (struct sockaddr *)&addr, sizeof addr) != 0) return 1;
    int s = accept(l, 0, 0);
    send(c, "hello", 5, 0);
    usleep(50000);
    show("tcp", s);
    close(c);
    close(s);
    close(l);

    // UDP:覗いたときも送り元が分かる
    int u1 = socket(AF_INET, SOCK_DGRAM, 0), u2 = socket(AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_in a1 = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    len = sizeof a1;
    bind(u1, (struct sockaddr *)&a1, sizeof a1);
    getsockname(u1, (struct sockaddr *)&a1, &len);
    sendto(u2, "datagram", 8, 0, (struct sockaddr *)&a1, sizeof a1);
    usleep(50000);
    struct sockaddr_in from, me;
    len = sizeof from;
    char buf[16];
    ssize_t n = recvfrom(u1, buf, sizeof buf, MSG_PEEK, (struct sockaddr *)&from, &len);
    socklen_t mlen = sizeof me;
    getsockname(u2, (struct sockaddr *)&me, &mlen);
    printf("udp: peek -> %zd from the sender %s\n", n, from.sin_port == me.sin_port ? "yes" : "no");
    show("udp", u1);

    // AF_UNIX
    int sv[2];
    socketpair(AF_UNIX, SOCK_STREAM, 0, sv);
    write(sv[0], "stream", 6);
    show("unix stream", sv[1]);
    socketpair(AF_UNIX, SOCK_SEQPACKET, 0, sv);
    write(sv[0], "first", 5);
    write(sv[0], "second", 6);
    show("seqpacket", sv[1]);
    show("seqpacket", sv[1]);
    return 0;
}
