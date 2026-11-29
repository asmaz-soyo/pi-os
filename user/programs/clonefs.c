// スレッド(pthread_create は CLONE_FS を付ける)は、今のディレクトリと umask をプロセスで共有する。
// あるスレッドが chdir や umask をすると、ほかのスレッドにも見える。fork した子は写しを持つ
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

static void *worker(void *arg) {
    (void)arg;
    chdir("/tmp");
    umask(0077);
    return NULL;
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    chdir("/");
    umask(0022);
    pthread_t t;
    pthread_create(&t, NULL, worker, NULL);
    pthread_join(t, NULL);
    char buf[64];
    printf("main sees the thread's cwd: %s\n", getcwd(buf, sizeof buf));
    mode_t old = umask(0022);
    printf("main sees the thread's umask: %o\n", old);
    pid_t pid = fork();
    if (pid == 0) {
        chdir("/");
        return 0;
    }
    waitpid(pid, NULL, 0);
    printf("a forked child's chdir stays in the child: %s\n", getcwd(buf, sizeof buf));
    return 0;
}
