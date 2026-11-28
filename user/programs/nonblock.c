// 非ブロッキング(O_NONBLOCK)は「開いたファイル」の状態。pipe2 で最初から、fcntl(F_SETFL) や
// ioctl(FIONBIO) であとから変えられ、dup した fd とも共有する。読むものがなければ EAGAIN、
// いっぱいなら書けた分だけ(1 バイトも書けなければ EAGAIN)。
// Rust の std の Command::output() は、子の出力のパイプを ioctl(FIONBIO) で非ブロッキングにする。
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/eventfd.h>
#include <sys/ioctl.h>
#include <unistd.h>

static void show(const char *what, long r) {
    printf("%s: %ld %s\n", what, r, r >= 0 ? "ok" : strerror(errno));
}

static int nonblocking(int fd) { return (fcntl(fd, F_GETFL) & O_NONBLOCK) != 0; }

int main(void) {
    char buf[16];
    int p[2];

    pipe2(p, O_NONBLOCK);
    printf("pipe2 O_NONBLOCK: %d %d\n", nonblocking(p[0]), nonblocking(p[1]));
    show("read empty", read(p[0], buf, sizeof buf));
    close(p[0]);
    close(p[1]);

    pipe(p);
    printf("pipe: %d\n", nonblocking(p[0]));
    show("F_SETFL", fcntl(p[0], F_SETFL, fcntl(p[0], F_GETFL) | O_NONBLOCK));
    printf("after F_SETFL: %d\n", nonblocking(p[0]));
    show("read empty", read(p[0], buf, sizeof buf));
    // dup した fd は同じ開いたファイル:状態も同じ
    int d = dup(p[0]);
    printf("dup shares it: %d\n", nonblocking(d));
    fcntl(p[0], F_SETFL, fcntl(p[0], F_GETFL) & ~O_NONBLOCK);
    printf("cleared: %d, dup: %d\n", nonblocking(p[0]), nonblocking(d));
    close(d);

    // ioctl(FIONBIO)
    int on = 1, off = 0;
    show("FIONBIO on", ioctl(p[0], FIONBIO, &on));
    printf("after FIONBIO: %d\n", nonblocking(p[0]));
    show("read empty", read(p[0], buf, sizeof buf));
    write(p[1], "abc", 3);
    show("read some", read(p[0], buf, sizeof buf));
    show("FIONBIO off", ioctl(p[0], FIONBIO, &off));
    printf("after FIONBIO off: %d\n", nonblocking(p[0]));

    // 書く側:いっぱいになるまで書け、そこで EAGAIN
    static char big[100000];
    fcntl(p[1], F_SETFL, O_NONBLOCK);
    show("write big", write(p[1], big, sizeof big)); // 入る分だけ(64KiB)
    show("write full", write(p[1], "x", 1));
    close(p[0]);
    close(p[1]);

    // close-on-exec を ioctl で
    pipe(p);
    show("FIOCLEX", ioctl(p[0], FIOCLEX));
    printf("cloexec: %d\n", fcntl(p[0], F_GETFD) & FD_CLOEXEC);
    show("FIONCLEX", ioctl(p[0], FIONCLEX));
    printf("cloexec: %d\n", fcntl(p[0], F_GETFD) & FD_CLOEXEC);
    // 端末の ioctl は、パイプでは ENOTTY のまま
    int rows[4];
    show("TIOCGWINSZ on a pipe", ioctl(p[0], TIOCGWINSZ, rows));
    close(p[0]);
    close(p[1]);

    // eventfd も、あとから非ブロッキングにできる
    int e = eventfd(0, 0);
    fcntl(e, F_SETFL, O_NONBLOCK);
    unsigned long long v;
    show("eventfd read empty", read(e, &v, sizeof v));
    close(e);
    return 0;
}
