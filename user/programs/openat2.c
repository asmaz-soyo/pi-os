// openat2:resolve でパスのたどり方を制限して開く。qemu-user(8.2)は openat2 を持たないので、
// Linux とは比べず、Pi-OS の結合テストで動かす。うまくいけば 0、だめなら食い違った場所の番号で終わる。
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/openat2.h>
#include <stdio.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

static int o2(int dirfd, const char *path, unsigned long long flags, unsigned long long resolve) {
    struct open_how how = {.flags = flags, .mode = 0, .resolve = resolve};
    return syscall(SYS_openat2, dirfd, path, &how, sizeof how);
}

#define EXPECT(n, cond)                                                     \
    errno = 0;                                                              \
    if (!(cond)) {                                                          \
        printf("openat2 check %d failed (errno %d)\n", n, errno);          \
        return n;                                                           \
    }

int main(void) {
    // /proc/self/exe はマジックリンク:普通には開けて、NO_MAGICLINKS では ELOOP
    int fd = o2(AT_FDCWD, "/proc/self/exe", O_RDONLY, 0);
    EXPECT(1, fd >= 0);
    close(fd);
    EXPECT(2, o2(AT_FDCWD, "/proc/self/exe", O_RDONLY, RESOLVE_NO_MAGICLINKS) < 0 && errno == ELOOP);
    // 範囲を決めると、マジックリンクは EXDEV
    int proc = open("/proc/self", O_RDONLY | O_DIRECTORY);
    EXPECT(3, proc >= 0);
    EXPECT(4, o2(proc, "exe", O_RDONLY, RESOLVE_BENEATH) < 0 && errno == EXDEV);
    // 普通のリンク(/etc/resolv.conf → /proc/pios/resolv.conf)は通れるが、NO_SYMLINKS では ELOOP
    fd = o2(AT_FDCWD, "/etc/resolv.conf", O_RDONLY, 0);
    EXPECT(5, fd >= 0);
    close(fd);
    EXPECT(6, o2(AT_FDCWD, "/etc/resolv.conf", O_RDONLY, RESOLVE_NO_SYMLINKS) < 0 && errno == ELOOP);
    // /tmp(tmpfs)から外へ:BENEATH は EXDEV、NO_XDEV も EXDEV
    int tmp = open("/tmp", O_RDONLY | O_DIRECTORY);
    EXPECT(7, o2(tmp, "../bin/busybox", O_RDONLY, RESOLVE_BENEATH) < 0 && errno == EXDEV);
    EXPECT(8, o2(tmp, "/bin/busybox", O_RDONLY, RESOLVE_NO_XDEV) < 0 && errno == EXDEV);
    // 中に作れる
    fd = o2(tmp, "openat2-made", O_CREAT | O_WRONLY, RESOLVE_BENEATH);
    EXPECT(9, fd >= 0);
    close(fd);
    unlink("/tmp/openat2-made");
    printf("openat2 ok\n");
    return 0;
}
