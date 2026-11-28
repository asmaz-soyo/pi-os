// statx:stat の新しい版。欲しい項目(mask)を伝え、返ってきた項目を stx_mask で知る。
// Rust の std は statx を先に使う(最初に NULL を渡して EFAULT が返るかで、あるかどうかを見る)。
// musl の statx() は ENOSYS のとき fstatat でまねるので、syscall() で直接呼ぶ。
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/sysmacros.h>
#include <unistd.h>

#define PATH "/tmp/pios-statx-test"
#define LINK "/tmp/pios-statx-link"

static int sx(int dirfd, const char *path, int flags, unsigned mask, struct statx *b) {
    return syscall(SYS_statx, dirfd, path, flags, mask, b);
}

static void show(const char *what, int r) {
    printf("%s: %d %s\n", what, r, r == 0 ? "ok" : strerror(errno));
}

int main(void) {
    unlink(PATH);
    unlink(LINK);
    int fd = open(PATH, O_RDWR | O_CREAT, 0640);
    write(fd, "hello", 5);
    symlink(PATH, LINK);

    // あるかどうかの確かめ(Rust の std と同じ呼び方)
    show("probe with NULL", sx(AT_FDCWD, NULL, 0, 0, NULL));

    struct statx x;
    struct stat st;
    memset(&x, 0xff, sizeof x);
    show("statx", sx(AT_FDCWD, PATH, 0, STATX_BASIC_STATS, &x));
    stat(PATH, &st);
    printf("basic stats returned: %d\n", (x.stx_mask & STATX_BASIC_STATS) == STATX_BASIC_STATS);
    printf("regular: %d, mode %o\n", S_ISREG(x.stx_mode), x.stx_mode & 07777);
    printf("size %llu, nlink %u\n", (unsigned long long)x.stx_size, x.stx_nlink);
    printf("same as stat: ino %d, uid %d, gid %d, blocks %d, blksize %d\n",
           x.stx_ino == st.st_ino, x.stx_uid == st.st_uid, x.stx_gid == st.st_gid,
           x.stx_blocks == (unsigned long long)st.st_blocks, x.stx_blksize == st.st_blksize);
    printf("same device: %d\n",
           makedev(x.stx_dev_major, x.stx_dev_minor) == st.st_dev);
    printf("same mtime: %d, ctime: %d\n",
           x.stx_mtime.tv_sec == st.st_mtim.tv_sec && x.stx_mtime.tv_nsec == st.st_mtim.tv_nsec,
           x.stx_ctime.tv_sec == st.st_ctim.tv_sec && x.stx_ctime.tv_nsec == st.st_ctim.tv_nsec);

    // fd で(AT_EMPTY_PATH)
    memset(&x, 0, sizeof x);
    show("statx fd", sx(fd, "", AT_EMPTY_PATH, STATX_SIZE, &x));
    printf("size by fd %llu\n", (unsigned long long)x.stx_size);

    // シンボリックリンク:追う/追わない
    sx(AT_FDCWD, LINK, 0, STATX_BASIC_STATS, &x);
    printf("follow: regular %d\n", S_ISREG(x.stx_mode));
    sx(AT_FDCWD, LINK, AT_SYMLINK_NOFOLLOW, STATX_BASIC_STATS, &x);
    printf("nofollow: link %d, size %llu\n", S_ISLNK(x.stx_mode), (unsigned long long)x.stx_size);

    // ディレクトリ
    sx(AT_FDCWD, "/tmp", 0, STATX_TYPE, &x);
    printf("dir: %d\n", S_ISDIR(x.stx_mode));

    // 誤り
    show("missing", sx(AT_FDCWD, "/tmp/pios-statx-none", 0, STATX_BASIC_STATS, &x));
    show("bad flags", sx(AT_FDCWD, PATH, 0x80000000, STATX_BASIC_STATS, &x));
    show("reserved mask", sx(AT_FDCWD, PATH, 0, 0x80000000u, &x));
    show("bad sync type", sx(AT_FDCWD, PATH, AT_STATX_FORCE_SYNC | AT_STATX_DONT_SYNC,
                             STATX_BASIC_STATS, &x));
    show("bad buffer", sx(AT_FDCWD, PATH, 0, STATX_BASIC_STATS, (struct statx *)8));
    show("empty path", sx(AT_FDCWD, "", 0, STATX_BASIC_STATS, &x));

    close(fd);
    unlink(LINK);
    unlink(PATH);
    return 0;
}
