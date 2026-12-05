// MAP_SHARED:共有のマップは、fork した親子とファイルの中身で同じフレームを見る
// (MAP_PRIVATE なら fork 後の書き込みは相手に見えない)。Linux と出力を比べる
#define _GNU_SOURCE
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

#define PAGE 4096

int main(void) {
    // 1. 名前のない共有メモリ:子が書いた数が親に見える
    int *shared = mmap(NULL, PAGE, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    int *private = mmap(NULL, PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (shared == MAP_FAILED || private == MAP_FAILED) return 1;
    *shared = 1;
    *private = 1;
    pid_t pid = fork();
    if (pid == 0) {
        *shared = 42;
        *private = 42;
        shared[1000] = 7; // 親がまだ触っていないページ
        _exit(0);
    }
    waitpid(pid, NULL, 0);
    printf("anon: shared %d, private %d, untouched %d\n", *shared, *private, shared[1000]);

    // 2. memfd:マップに書くとファイルが変わり、ファイルに書くとマップに見える
    int fd = memfd_create("shm", 0);
    ftruncate(fd, 2 * PAGE);
    char *m = mmap(NULL, 2 * PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (m == MAP_FAILED) return 2;
    strcpy(m, "from the mapping");
    char buf[32] = {0};
    pread(fd, buf, 16, 0);
    printf("memfd: read() sees [%s]\n", buf);
    pwrite(fd, "FROM", 4, 0);
    printf("memfd: mapping sees [%.16s]\n", m);

    // 3. 2 つのマップ(ファイルの 2 ページ目から):同じページを見る
    char *second = mmap(NULL, PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, fd, PAGE);
    strcpy(m + PAGE, "page two");
    printf("memfd: second mapping sees [%s]\n", second);
    printf("msync: %d\n", msync(m, 2 * PAGE, MS_SYNC));

    // 4. 共有のマップを fork した子がファイルに書き、親のマップに見える
    pid = fork();
    if (pid == 0) {
        strcpy(second, "child wrote");
        _exit(0);
    }
    waitpid(pid, NULL, 0);
    printf("memfd after fork: [%s]\n", m + PAGE);
    return 0;
}
