// copy_file_range と sendfile:カーネルの中でファイルからファイル(sendfile は何にでも)へ写す。
// Rust の std::fs::copy は copy_file_range、sendfile、read/write の順に試す。
// 位置のポインタを渡せば、その位置から読んでポインタを進め、ファイルの位置は変えない。
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/sendfile.h>
#include <sys/syscall.h>
#include <unistd.h>

#define SRC "/tmp/pios-copy-src"
#define DST "/tmp/pios-copy-dst"

static void show(const char *what, long r) {
    printf("%s: %ld %s\n", what, r, r >= 0 ? "ok" : strerror(errno));
}

static long cfr(int in, loff_t *oi, int out, loff_t *oo, size_t n, unsigned flags) {
    return syscall(SYS_copy_file_range, in, oi, out, oo, n, flags);
}

static void dump(const char *what) {
    char b[64] = {0};
    int fd = open(DST, O_RDONLY);
    int n = read(fd, b, sizeof b - 1);
    close(fd);
    for (int i = 0; i < n; i++)
        if (b[i] == 0) b[i] = '.'; // 穴(書いていない所)は 0
    printf("%s: [%.*s] (%d bytes)\n", what, n, b, n);
}

int main(void) {
    int src = open(SRC, O_RDWR | O_CREAT | O_TRUNC, 0644);
    write(src, "0123456789abcdefghij", 20);
    int dst = open(DST, O_RDWR | O_CREAT | O_TRUNC, 0644);

    // ファイルの位置から:両方の位置が進む
    lseek(src, 5, SEEK_SET);
    show("copy_file_range 4 from the file position", cfr(src, NULL, dst, NULL, 4, 0));
    printf("positions: src %ld, dst %ld\n", (long)lseek(src, 0, SEEK_CUR),
           (long)lseek(dst, 0, SEEK_CUR));
    // 位置のポインタ:ポインタだけが進む
    loff_t in = 10, out = 8;
    show("copy_file_range 6 with offsets", cfr(src, &in, dst, &out, 6, 0));
    printf("offsets now %ld %ld, positions: src %ld, dst %ld\n", (long)in, (long)out,
           (long)lseek(src, 0, SEEK_CUR), (long)lseek(dst, 0, SEEK_CUR));
    dump("dst");
    // 終わりの先からは 0
    in = 100;
    show("copy_file_range past the end", cfr(src, &in, dst, NULL, 5, 0));
    // 誤り
    show("copy_file_range with flags", cfr(src, NULL, dst, NULL, 1, 1));
    int ro = open(DST, O_RDONLY);
    show("copy_file_range to a read-only fd", cfr(src, NULL, ro, NULL, 1, 0));
    close(ro);
    int app = open(DST, O_WRONLY | O_APPEND);
    show("copy_file_range to an O_APPEND fd", cfr(src, NULL, app, NULL, 1, 0));
    close(app);
    int p[2];
    pipe(p);
    show("copy_file_range to a pipe", cfr(src, NULL, p[1], NULL, 1, 0));

    // sendfile:パイプにも送れる
    loff_t off = 0;
    show("sendfile 7 to a pipe with an offset", sendfile(p[1], src, &off, 7));
    char b[16] = {0};
    int n = read(p[0], b, sizeof b);
    printf("pipe got [%.*s], offset now %ld, src position %ld\n", n, b, (long)off,
           (long)lseek(src, 0, SEEK_CUR));
    lseek(src, 16, SEEK_SET);
    show("sendfile from the file position", sendfile(p[1], src, NULL, 100));
    n = read(p[0], b, sizeof b);
    printf("pipe got [%.*s], src position %ld\n", n, b, (long)lseek(src, 0, SEEK_CUR));
    show("sendfile at the end", sendfile(p[1], src, NULL, 10));
    show("sendfile from a pipe", sendfile(dst, p[0], NULL, 1));
    close(p[0]);
    close(p[1]);
    close(src);
    close(dst);
    unlink(SRC);
    unlink(DST);
    return 0;
}
