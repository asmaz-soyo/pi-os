// プロセスグループとセッション:setpgid、getpgid、setsid、getsid と、グループあての kill。
// pid の値は Linux と Pi-OS で違うので、関係(同じか、自分の番号か)と errno だけを出す。
// kill(0) が、このテストを動かしている側に届かないように、子の中で新しいグループを作ってから試す。
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static void show(const char *what, long r) {
    printf("%s: %s\n", what, r >= 0 ? "ok" : strerror(errno));
}

static void nap_ms(long ms) {
    struct timespec t = {0, ms * 1000000};
    nanosleep(&t, NULL);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0); // fork の前の出力が、子にも写って二度出ないように
    pid_t me = getpid(), pgid = getpgid(0), sid = getsid(0);
    printf("getpgrp is getpgid(0): %d\n", getpgrp() == pgid);
    printf("getsid(0) is getsid(me): %d\n", getsid(me) == sid);

    // 子は親のグループとセッションを受け継ぐ。setpgid(0, 0) で自分のグループを作り、
    // その中に孫を 2 つ作って、kill(0, SIGTERM) でグループ全体に送る(自分は無視する)
    pid_t a = fork();
    if (a == 0) {
        printf("child inherits the group and session: %d %d\n", getpgid(0) == pgid,
               getsid(0) == sid);
        show("setpgid(0, 0)", setpgid(0, 0));
        printf("child leads its group: %d\n", getpgid(0) == getpid());
        for (int i = 0; i < 2; i++)
            if (fork() == 0) {
                for (;;) pause();
            }
        signal(SIGTERM, SIG_IGN);
        nap_ms(50);
        show("kill(0, SIGTERM)", kill(0, SIGTERM));
        int killed = 0, st;
        while (wait(&st) > 0) killed += WIFSIGNALED(st) && WTERMSIG(st) == SIGTERM;
        printf("grandchildren killed by the group signal: %d\n", killed);
        return 3;
    }
    int st;
    waitpid(a, &st, 0);
    printf("child exited with %d\n", WEXITSTATUS(st));

    // setsid:新しいセッションとグループの長になる。長はもう一度 setsid できない
    pid_t b = fork();
    if (b == 0) {
        pid_t s = setsid();
        printf("setsid returns my pid: %d\n", s == getpid());
        printf("new session and group: %d %d\n", getsid(0) == getpid(), getpgid(0) == getpid());
        show("setsid again", setsid());
        show("join a group of another session", setpgid(0, pgid));
        return 0;
    }
    waitpid(b, NULL, 0);

    // 親が子をグループの長にして、kill(-pgid) でそのグループに送る
    pid_t c = fork();
    if (c == 0) {
        for (;;) pause();
    }
    show("setpgid(child, child)", setpgid(c, c));
    printf("child's group is its pid: %d\n", getpgid(c) == c);
    show("kill(-child group, SIGKILL)", kill(-c, SIGKILL));
    waitpid(c, &st, 0);
    printf("child killed: %d\n", WIFSIGNALED(st) && WTERMSIG(st) == SIGKILL);

    // 誤り
    show("setpgid of a process that is not my child", setpgid(1, 0));
    show("getpgid of no process", getpgid(999999));
    show("getsid of no process", getsid(999999));
    show("setpgid with a negative group", setpgid(0, -1));
    show("kill a group that does not exist", kill(-999999, 0));
    printf("still in my group: %d\n", getpgid(0) == pgid);
    (void)me;
    return 0;
}
