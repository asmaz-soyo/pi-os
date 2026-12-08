// inotify:ディレクトリとファイルを見張り、作る・書く・閉じる・名前を変える・属性・消すの
// 出来事を読む。互換テストで Linux と出力を比べる
#define _GNU_SOURCE
#include <fcntl.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/inotify.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <unistd.h>

static const struct {
    unsigned bit;
    const char *name;
} names[] = {
    {IN_ACCESS, "ACCESS"}, {IN_MODIFY, "MODIFY"}, {IN_ATTRIB, "ATTRIB"},
    {IN_CLOSE_WRITE, "CLOSE_WRITE"}, {IN_CLOSE_NOWRITE, "CLOSE_NOWRITE"}, {IN_OPEN, "OPEN"},
    {IN_MOVED_FROM, "MOVED_FROM"}, {IN_MOVED_TO, "MOVED_TO"}, {IN_CREATE, "CREATE"},
    {IN_DELETE, "DELETE"}, {IN_DELETE_SELF, "DELETE_SELF"}, {IN_MOVE_SELF, "MOVE_SELF"},
    {IN_IGNORED, "IGNORED"}, {IN_ISDIR, "ISDIR"},
};

static unsigned last_cookie;

// 読める出来事を全部表示する
static void dump(const char *who, int fd) {
    char buf[4096] __attribute__((aligned(8)));
    ssize_t n;
    while ((n = read(fd, buf, sizeof buf)) > 0) {
        for (char *p = buf; p < buf + n;) {
            struct inotify_event *e = (struct inotify_event *)p;
            printf("%s wd %d:", who, e->wd);
            for (unsigned i = 0; i < sizeof names / sizeof names[0]; i++)
                if (e->mask & names[i].bit) printf(" %s", names[i].name);
            if (e->len) printf(" \"%s\"", e->name);
            if (e->mask & IN_MOVED_FROM) last_cookie = e->cookie;
            if (e->mask & IN_MOVED_TO)
                printf(" (cookie %s)", e->cookie == last_cookie && e->cookie ? "paired" : "?");
            printf("\n");
            p += sizeof *e + e->len;
        }
    }
}

int main(void) {
    char dir[64], a[80], b[80], d[80], f[80];
    snprintf(dir, sizeof dir, "/tmp/inotify-%d", getpid());
    snprintf(a, sizeof a, "%s/a", dir);
    snprintf(b, sizeof b, "%s/b", dir);
    snprintf(d, sizeof d, "%s/d", dir);
    snprintf(f, sizeof f, "%s/f", dir);
    if (mkdir(dir, 0755) != 0) return 1;

    int in = inotify_init1(IN_NONBLOCK | IN_CLOEXEC);
    int wd = inotify_add_watch(in, dir, IN_ALL_EVENTS);
    printf("watch dir: wd %d\n", wd);
    struct pollfd pfd = {in, POLLIN, 0};
    printf("poll before: %d\n", poll(&pfd, 1, 0));

    int fd = open(a, O_WRONLY | O_CREAT, 0644);
    write(fd, "hello", 5);
    close(fd);
    int pending = 0;
    ioctl(in, FIONREAD, &pending);
    printf("poll after: %d, FIONREAD %s\n", poll(&pfd, 1, 0), pending > 0 ? "> 0" : "0");
    rename(a, b);
    chmod(b, 0600);
    mkdir(d, 0755);
    rmdir(d);
    unlink(b);
    dump("dir", in);

    // ファイル自身の見張り(別の inotify で):開く・読む・閉じる・消す
    fd = open(f, O_WRONLY | O_CREAT, 0644);
    write(fd, "x", 1);
    close(fd);
    int in2 = inotify_init1(IN_NONBLOCK);
    int wd2 = inotify_add_watch(in2, f, IN_ALL_EVENTS);
    fd = open(f, O_RDONLY);
    char c;
    read(fd, &c, 1);
    close(fd);
    unlink(f);
    dump("file", in2);
    printf("rm_watch after delete: %d\n", inotify_rm_watch(in2, wd2));

    // 1 回だけの見張りと、見張りを外す
    int wd3 = inotify_add_watch(in, dir, IN_CREATE | IN_ONESHOT);
    printf("same dir again: wd %s\n", wd3 == wd ? "same" : "new");
    close(open(a, O_WRONLY | O_CREAT, 0644));
    close(open(b, O_WRONLY | O_CREAT, 0644));
    dump("oneshot", in);
    unlink(a);
    unlink(b);
    rmdir(dir);
    dump("dir", in);
    return 0;
}
