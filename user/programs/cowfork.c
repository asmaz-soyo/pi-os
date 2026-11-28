// コピーオンライトの fork:60MB を使っているプロセスでも fork できる(ページは写さず、書いたものだけ
// あとで写す)。子が書き換えても親の中身は変わらず、親が書き換えても子には見えない。
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#define BIG (60u << 20)
#define PAGE 4096

int main(void) {
    unsigned char *mem = malloc(BIG);
    for (size_t i = 0; i < BIG; i += PAGE) mem[i] = (unsigned char)(i / PAGE);
    int fds[2];
    pipe(fds);
    pid_t pid = fork();
    if (pid < 0) {
        printf("fork: %s\n", strerror(errno));
        return 1;
    }
    if (pid == 0) {
        close(fds[1]);
        // 親が書き換えるのを待ってから、子の見え方を確かめる
        char go;
        read(fds[0], &go, 1);
        int same = 1;
        for (size_t i = 0; i < BIG; i += PAGE) same &= mem[i] == (unsigned char)(i / PAGE);
        // 子が書き換える(親には見えない)
        for (size_t i = 0; i < BIG; i += 16 * PAGE) mem[i] = 0xee;
        printf("child sees the memory as it was at fork: %d\n", same);
        return 7;
    }
    close(fds[0]);
    // 親が書き換える(子には見えない)
    for (size_t i = 0; i < BIG; i += 8 * PAGE) mem[i] = 0x55;
    write(fds[1], "g", 1);
    int st;
    waitpid(pid, &st, 0);
    int kept = 1;
    for (size_t i = 0; i < BIG; i += PAGE)
        kept &= mem[i] == (i % (8 * PAGE) == 0 ? 0x55 : (unsigned char)(i / PAGE));
    printf("child exited with %d\n", WEXITSTATUS(st));
    printf("parent kept its own writes and missed the child's: %d\n", kept);
    return 0;
}
