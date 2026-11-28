// rlimit:資源の上限。上限の値そのものは環境で変わるので、自分で設定した値と、
// RLIMIT_NOFILE を下げたときにちょうどそこで fd が作れなくなることを確かめる。
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/resource.h>
#include <unistd.h>

static void show(const char *what, int r) {
    printf("%s: %d %s\n", what, r, r == 0 ? "ok" : strerror(errno));
}

int main(void) {
    struct rlimit nofile;
    getrlimit(RLIMIT_NOFILE, &nofile);
    printf("nofile soft <= hard: %d\n", nofile.rlim_cur <= nofile.rlim_max);

    // soft を 64 に下げると、64 から先の番号は使えない
    struct rlimit low = {64, nofile.rlim_max};
    show("lower nofile", setrlimit(RLIMIT_NOFILE, &low));
    int top = -1, n;
    while ((n = dup(0)) >= 0) top = n;
    printf("dup until full: highest %d, then %s\n", top, strerror(errno));
    printf("dup2 to 64: %d %s\n", dup2(0, 64), strerror(errno));
    printf("F_DUPFD from 64: %d %s\n", fcntl(0, F_DUPFD, 64), strerror(errno));
    for (int fd = 3; fd <= top; fd++) close(fd);

    // prlimit64 で、古い値を読みながら変える
    struct rlimit old, again = {32, nofile.rlim_max};
    show("prlimit", prlimit(0, RLIMIT_NOFILE, &again, &old));
    printf("old soft: %llu\n", (unsigned long long)old.rlim_cur);
    getrlimit(RLIMIT_NOFILE, &old);
    printf("now soft: %llu\n", (unsigned long long)old.rlim_cur);
    setrlimit(RLIMIT_NOFILE, &nofile);

    // 確かめ方
    struct rlimit bad = {200, 100};
    show("soft above hard", setrlimit(RLIMIT_CORE, &bad));
    show("unknown resource", setrlimit(99, &low));
    struct rlimit core = {0, 0};
    show("lower core hard", setrlimit(RLIMIT_CORE, &core));
    getrlimit(RLIMIT_CORE, &core);
    printf("core: %llu %llu\n", (unsigned long long)core.rlim_cur, (unsigned long long)core.rlim_max);
    return 0;
}
