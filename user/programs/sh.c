// Pi-OS の小さなシェル。1 行読んで空白で区切り、組み込みコマンドか外部のプログラムを動かす。
//
// 組み込み:cd、pwd、exit、fg
// 外部:名前に / がなければ /bin/<名前> を、あればそのパスを fork + execve で動かし、wait する。
//
// ジョブ制御(最小):コマンドは自分のプロセスグループで動かし、端末の前面にする(tcsetpgrp)。
// ^C はコマンドだけを止め、シェルは止まらない(シェルは SIGINT などを無視する)。^Z で止まった
// コマンドは覚えておき、fg で前面に戻して続ける
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#define MAX_ARGS 32

extern char **environ;

static int split(char *line, char **argv) {
    int argc = 0;
    for (char *tok = strtok(line, " \t\n"); tok && argc < MAX_ARGS - 1; tok = strtok(NULL, " \t\n")) {
        argv[argc++] = tok;
    }
    argv[argc] = NULL;
    return argc;
}

// 止まっているジョブ(プロセスグループの番号)。0 ならなし
static pid_t stopped_job;
static int interactive;

// ジョブ `pid` を前面にして、終わるか止まるまで待つ。終わったらシェルを前面に戻す
static int wait_foreground(pid_t pid) {
    if (interactive) tcsetpgrp(0, pid);
    int status;
    while (waitpid(pid, &status, WUNTRACED) < 0) {
        if (errno != EINTR) {
            perror("waitpid");
            return 1;
        }
    }
    if (interactive) tcsetpgrp(0, getpgrp());
    if (WIFSTOPPED(status)) {
        stopped_job = pid;
        printf("\n[%d] stopped (fg to continue)\n", pid);
        return 128 + WSTOPSIG(status);
    }
    if (stopped_job == pid) stopped_job = 0;
    // 端末は ^C とだけエコーするので、行を改める(bash などと同じ)
    if (WIFSIGNALED(status) && WTERMSIG(status) == SIGINT) putchar('\n');
    if (WIFSIGNALED(status)) return 128 + WTERMSIG(status);
    return WEXITSTATUS(status);
}

// シェルが無視し、コマンドには既定に戻すシグナル
static const int job_signals[] = {SIGINT, SIGQUIT, SIGTSTP, SIGTTIN, SIGTTOU};

static void set_job_signals(void (*handler)(int)) {
    for (unsigned i = 0; i < sizeof job_signals / sizeof job_signals[0]; i++) signal(job_signals[i], handler);
}

static int run(char **argv) {
    char path[256];
    if (strchr(argv[0], '/')) {
        snprintf(path, sizeof path, "%s", argv[0]);
    } else {
        snprintf(path, sizeof path, "/bin/%s", argv[0]);
    }
    pid_t pid = fork();
    if (pid < 0) {
        perror("fork");
        return 1;
    }
    if (pid == 0) {
        // 自分のグループを作って前面になる(親も同じことをする。どちらが先に動いてもよいように)
        setpgid(0, 0);
        if (interactive) tcsetpgrp(0, getpid());
        set_job_signals(SIG_DFL);
        execve(path, argv, environ);
        fprintf(stderr, "sh: %s: %s\n", argv[0], strerror(errno));
        _exit(127);
    }
    setpgid(pid, pid);
    return wait_foreground(pid);
}

int main(void) {
    char line[512];
    char *argv[MAX_ARGS];
    int last = 0;
    interactive = isatty(0) && tcgetpgrp(0) == getpgrp();
    if (interactive) set_job_signals(SIG_IGN);
    for (;;) {
        char cwd[256];
        if (!getcwd(cwd, sizeof cwd)) strcpy(cwd, "?");
        printf("pi-os:%s$ ", cwd);
        fflush(stdout);
        if (!fgets(line, sizeof line, stdin)) {
            putchar('\n');
            return last;  // ^D
        }
        if (split(line, argv) == 0) continue;
        if (strcmp(argv[0], "exit") == 0) {
            return argv[1] ? atoi(argv[1]) : last;
        } else if (strcmp(argv[0], "cd") == 0) {
            last = chdir(argv[1] ? argv[1] : "/") == 0 ? 0 : 1;
            if (last) perror("cd");
        } else if (strcmp(argv[0], "pwd") == 0) {
            puts(cwd);
            last = 0;
        } else if (strcmp(argv[0], "fg") == 0) {
            if (!stopped_job) {
                fprintf(stderr, "sh: fg: no stopped job\n");
                last = 1;
                continue;
            }
            // 前面に戻してから続ける(止まっている間に打った入力を、ジョブが読めるように)
            pid_t job = stopped_job;
            if (interactive) tcsetpgrp(0, job);
            kill(-job, SIGCONT);
            last = wait_foreground(job);
            if (last) printf("[exit %d]\n", last);
        } else {
            last = run(argv);
            if (last) printf("[exit %d]\n", last);
        }
    }
}
