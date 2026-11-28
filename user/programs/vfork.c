// vfork:大きなメモリを使っているプログラムでも、posix_spawn(内側は clone の CLONE_VM | CLONE_VFORK)で
// 子を作れる(メモリを写さないので)。子の書き込みが親に見えることは、qemu-user が vfork を fork として
// まねるので比べられない(カーネルのホストのテストで確かめる)。
#define _GNU_SOURCE
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

int main(int argc, char **argv) {
    if (argc > 1 && strcmp(argv[1], "child") == 0) {
        printf("spawned child says %s\n", argc > 2 ? argv[2] : "?");
        return 3;
    }

    // 48MB を使っていても、posix_spawn で子を作れる(メモリを写さないので)
    size_t big = 48u << 20;
    char *mem = malloc(big);
    memset(mem, 7, big);
    int fds[2], st;
    pid_t pid;
    pipe(fds);
    posix_spawn_file_actions_t fa;
    posix_spawn_file_actions_init(&fa);
    posix_spawn_file_actions_adddup2(&fa, fds[1], 1);
    posix_spawn_file_actions_addclose(&fa, fds[0]);
    char *args[] = {"vfork", "child", "hello", NULL};
    int r = posix_spawn(&pid, "/proc/self/exe", &fa, NULL, args, environ);
    close(fds[1]);
    char buf[100] = {0};
    int n = 0, k;
    while ((k = read(fds[0], buf + n, sizeof buf - 1 - n)) > 0) n += k;
    waitpid(pid, &st, 0);
    printf("posix_spawn: %d, read [%s], exit %d, memory kept = %d\n", r, strtok(buf, "\n"),
           WEXITSTATUS(st), mem[big - 1] == 7);
    return 0;
}
