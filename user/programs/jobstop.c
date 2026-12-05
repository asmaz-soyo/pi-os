// ジョブ制御の止める・続ける:SIGSTOP / SIGTSTP で止まった子は wait4(WUNTRACED) に、
// SIGCONT で続いた子は WCONTINUED に報告される。止まっている子にも SIGKILL は届く
#include <signal.h>
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

static void show(const char *what, pid_t pid, int st) {
    if (pid <= 0)
        printf("%s: nothing (%d)\n", what, pid);
    else if (WIFSTOPPED(st))
        printf("%s: stopped by %d\n", what, WSTOPSIG(st));
    else if (WIFCONTINUED(st))
        printf("%s: continued\n", what);
    else if (WIFSIGNALED(st))
        printf("%s: killed by %d\n", what, WTERMSIG(st));
    else
        printf("%s: exited %d\n", what, WEXITSTATUS(st));
}

int main(void) {
    int st;
    int pipefd[2];
    pipe(pipefd);
    pid_t pid = fork();
    if (pid == 0) {
        close(pipefd[1]);
        // 親が書くまで待つ。止まって続いたあと、読めたら 7 で終わる
        char c;
        read(pipefd[0], &c, 1);
        _exit(7);
    }
    close(pipefd[0]);
    kill(pid, SIGSTOP);
    show("SIGSTOP", waitpid(pid, &st, WUNTRACED), st);
    // 止まっている子は、WUNTRACED なしの WNOHANG には見えない
    show("WNOHANG", waitpid(pid, &st, WNOHANG), st);
    kill(pid, SIGCONT);
    show("SIGCONT", waitpid(pid, &st, WCONTINUED), st);
    kill(pid, SIGTSTP);
    show("SIGTSTP", waitpid(pid, &st, WUNTRACED), st);
    // 止まったまま、SIGCONT の前に書く:続いてから読む
    write(pipefd[1], "x", 1);
    kill(pid, SIGCONT);
    show("exit", waitpid(pid, &st, 0), st);

    // 止まっている子を SIGKILL で終わらせる
    pid = fork();
    if (pid == 0) {
        for (;;) pause();
    }
    kill(pid, SIGSTOP);
    show("second SIGSTOP", waitpid(pid, &st, WUNTRACED), st);
    kill(pid, SIGKILL);
    show("SIGKILL", waitpid(pid, &st, 0), st);

    // 自分で SIGTSTP を受けて止まる(Ctrl-Z と同じ)。親が続ける
    pid = fork();
    if (pid == 0) {
        raise(SIGTSTP);
        _exit(3);
    }
    show("raise", waitpid(pid, &st, WUNTRACED), st);
    kill(pid, SIGCONT);
    show("after raise", waitpid(pid, &st, 0), st);
    return 0;
}
