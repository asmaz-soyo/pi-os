// IPv6:::1 の上の TCP と UDP、デュアルスタック(::で待つ AF_INET6 のソケットに IPv4 でつなぐと、
// 相手は ::ffff:127.0.0.1 に見える)、getaddrinfo の数値のアドレス。Linux と出力を比べる
// (ポートはカーネルが振るので、出さない)
#include <arpa/inet.h>
#include <netdb.h>
#include <netinet/in.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

static void show(const char *what, struct sockaddr_in6 *a) {
    char buf[64];
    inet_ntop(AF_INET6, &a->sin6_addr, buf, sizeof buf);
    printf("%s: family %d, [%s]\n", what, a->sin6_family, buf);
}

// [addr]:0 で待ち、振られたポートを返す
static int listener(const char *addr, int *port) {
    int s = socket(AF_INET6, SOCK_STREAM, 0);
    int off = 0;
    setsockopt(s, IPPROTO_IPV6, IPV6_V6ONLY, &off, sizeof off);
    struct sockaddr_in6 a = {.sin6_family = AF_INET6};
    inet_pton(AF_INET6, addr, &a.sin6_addr);
    if (bind(s, (void *)&a, sizeof a) || listen(s, 4)) perror("listen");
    socklen_t len = sizeof a;
    getsockname(s, (void *)&a, &len);
    *port = ntohs(a.sin6_port);
    return s;
}

int main(void) {
    // TCP over ::1
    int port;
    int s = listener("::1", &port);
    int c = socket(AF_INET6, SOCK_STREAM, 0);
    struct sockaddr_in6 to = {.sin6_family = AF_INET6, .sin6_port = htons(port)};
    inet_pton(AF_INET6, "::1", &to.sin6_addr);
    if (connect(c, (void *)&to, sizeof to)) perror("connect");
    struct sockaddr_in6 peer;
    socklen_t len = sizeof peer;
    int a = accept(s, (void *)&peer, &len);
    show("accepted from", &peer);
    printf("address length %u\n", len);
    write(c, "over ipv6", 9);
    char buf[32] = {0};
    read(a, buf, sizeof buf - 1);
    printf("got: %s\n", buf);
    close(a), close(c), close(s);

    // デュアルスタック:[::] で待ち、IPv4 の 127.0.0.1 でつなぐ
    s = listener("::", &port);
    c = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in to4 = {.sin_family = AF_INET, .sin_port = htons(port)};
    to4.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    if (connect(c, (void *)&to4, sizeof to4)) perror("connect v4");
    len = sizeof peer;
    a = accept(s, (void *)&peer, &len);
    show("ipv4 client seen as", &peer);
    close(a), close(c), close(s);

    // UDP over ::1
    int u1 = socket(AF_INET6, SOCK_DGRAM, 0), u2 = socket(AF_INET6, SOCK_DGRAM, 0);
    struct sockaddr_in6 b = {.sin6_family = AF_INET6};
    inet_pton(AF_INET6, "::1", &b.sin6_addr);
    bind(u1, (void *)&b, sizeof b);
    len = sizeof b;
    getsockname(u1, (void *)&b, &len);
    sendto(u2, "dgram6", 6, 0, (void *)&b, sizeof b);
    struct sockaddr_in6 from;
    len = sizeof from;
    int n = recvfrom(u1, buf, sizeof buf, 0, (void *)&from, &len);
    printf("udp: %.*s ", n, buf);
    show("from", &from);

    // getaddrinfo(数値のアドレスは DNS を使わない)
    struct addrinfo hints = {.ai_family = AF_INET6, .ai_flags = AI_NUMERICHOST}, *res;
    int r = getaddrinfo("::1", "80", &hints, &res);
    printf("getaddrinfo: %d, family %d, len %u\n", r, res->ai_family, res->ai_addrlen);
    return 0;
}
