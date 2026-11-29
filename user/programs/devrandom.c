// /dev/urandom と /dev/random は乱数を、/dev/zero は 0 を、いくらでも読める文字デバイス。
// libwebsockets(txiki.js)や OpenSSL は、乱数を /dev/urandom から読む
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static void check(const char *path) {
    int fd = open(path, O_RDONLY);
    unsigned char a[64], b[64];
    int n1 = read(fd, a, sizeof a), n2 = read(fd, b, sizeof b);
    struct stat st;
    fstat(fd, &st);
    int zeros = 1;
    for (int i = 0; i < 64; i++) zeros &= a[i] == 0;
    printf("%s: char device %d, read %d %d, all zero %d, two reads differ %d\n", path,
           S_ISCHR(st.st_mode), n1, n2, zeros, memcmp(a, b, sizeof a) != 0);
    close(fd);
}

int main(void) {
    check("/dev/urandom");
    check("/dev/random");
    check("/dev/zero");
    int fd = open("/dev/urandom", O_WRONLY);
    printf("writing to /dev/urandom: %d\n", (int)write(fd, "seed", 4));
    close(fd);
    return 0;
}
