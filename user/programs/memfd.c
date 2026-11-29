// memfd_create:名前のない、メモリの上のファイル。ファイルシステムのどこにも名前がなく、
// 最後の fd を閉じると消える。普通のファイルと同じく読み書き、ftruncate、mmap、fstat ができる。
// /proc/self/fd/N で開き直せる名前は "memfd:<名前>"
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

static void show(const char *what, long r) {
    printf("%s: %s\n", what, r >= 0 ? "ok" : strerror(errno));
}

int main(void) {
    int fd = memfd_create("pios-test", MFD_CLOEXEC);
    show("memfd_create", fd);
    printf("close-on-exec: %d\n", (fcntl(fd, F_GETFD) & FD_CLOEXEC) != 0);
    printf("read-write: %d\n", (fcntl(fd, F_GETFL) & O_ACCMODE) == O_RDWR);
    struct stat st;
    fstat(fd, &st);
    printf("regular, empty: %d %ld\n", S_ISREG(st.st_mode), (long)st.st_size);
    write(fd, "hello memfd", 11);
    show("ftruncate", ftruncate(fd, 4096));
    fstat(fd, &st);
    printf("size %ld\n", (long)st.st_size);
    char *m = mmap(NULL, 4096, PROT_READ, MAP_PRIVATE, fd, 0);
    printf("mmap sees: %.11s\n", m == MAP_FAILED ? "(failed)" : m);
    char b[16] = {0};
    pread(fd, b, 5, 6);
    printf("pread: %s\n", b);
    int fd2 = memfd_create("other", 0);
    printf("without MFD_CLOEXEC: %d\n", (fcntl(fd2, F_GETFD) & FD_CLOEXEC) != 0);
    show("bad flags", memfd_create("x", 0x100));
    char longname[300];
    memset(longname, 'a', sizeof longname - 1);
    longname[sizeof longname - 1] = 0;
    show("name too long", memfd_create(longname, 0));
    return 0;
}
