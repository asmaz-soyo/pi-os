// 疑似端末:posix_openpt / unlockpt / ptsname でマスターとスレーブを作り、子をスレーブの
// セッションの長にして動かす。マスターに書いた行が子の入力になり(エコーつき)、子の出力は
// \n が \r\n になってマスターに届く。マスターに ^C を書くと子に SIGINT が届く。
// 子がいなくなると、マスターの read は EIO。Linux と出力を比べる
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/wait.h>
#include <termios.h>
#include <unistd.h>

static char buf[4096];
static size_t len;

// マスターから、`want` が出てくるまで読みためる
static void read_until(int m, const char *want) {
    while (!memmem(buf, len, want, strlen(want))) {
        ssize_t n = read(m, buf + len, sizeof buf - len - 1);
        if (n <= 0) {
            printf("read: %zd\n", n);
            exit(1);
        }
        len += n;
    }
}

// 読みためたものを、\r と \n を見えるようにして出す
static void show(const char *what) {
    printf("%s: [", what);
    for (size_t i = 0; i < len; i++) {
        if (buf[i] == '\r') fputs("\\r", stdout);
        else if (buf[i] == '\n') fputs("\\n", stdout);
        else putchar(buf[i]);
    }
    puts("]");
    len = 0;
}

int main(void) {
    int m = posix_openpt(O_RDWR | O_NOCTTY);
    if (m < 0 || grantpt(m) || unlockpt(m)) {
        perror("pty");
        return 1;
    }
    char *name = ptsname(m);
    printf("ptsname: %s\n", strncmp(name, "/dev/pts/", 9) == 0 ? "/dev/pts/N" : name);
    struct winsize ws = {.ws_row = 33, .ws_col = 99};
    ioctl(m, TIOCSWINSZ, &ws);
    fflush(stdout);
    pid_t pid = fork();
    if (pid == 0) {
        // 新しいセッションを作り、スレーブを制御端末にする(login_tty と同じ)
        setsid();
        int s = open(name, O_RDWR);
        ioctl(s, TIOCSCTTY, 0);
        dup2(s, 0);
        dup2(s, 1);
        dup2(s, 2);
        close(s);
        struct winsize got;
        ioctl(0, TIOCGWINSZ, &got);
        printf("child: isatty %d, size %dx%d, foreground is me %d\n", isatty(0), got.ws_row,
               got.ws_col, tcgetpgrp(0) == getpid());
        fflush(stdout);
        char line[64];
        if (fgets(line, sizeof line, stdin)) printf("child got: %s", line);
        fflush(stdout);
        for (;;) pause();
    }
    read_until(m, "me 1\r\n");
    show("child says");
    write(m, "hello\r", 6);
    read_until(m, "child got: hello\r\n");
    show("after typing");
    write(m, "\x03", 1);
    int st;
    waitpid(pid, &st, 0);
    printf("child: %s %d\n", WIFSIGNALED(st) ? "killed by" : "exited",
           WIFSIGNALED(st) ? WTERMSIG(st) : WEXITSTATUS(st));
    read_until(m, "^C");
    show("echo of ^C");
    ssize_t n = read(m, buf, sizeof buf);
    printf("read after the child is gone: %zd %s\n", n, n < 0 ? strerror(errno) : "");
    return 0;
}
