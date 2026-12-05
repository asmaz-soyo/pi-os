// ユーザーを変える(ADR-0005)。root として動かす:
//   1. login と同じ順番(setgroups → setgid → setuid)で uid 1000 に下がると、root だけが
//      読めるファイルは開けず、root に戻ることも、root のプロセスにシグナルを送ることもできない
//   2. setuid ビット(04755)を立てた root のファイルを uid 1000 が実行すると、実効 ID が 0 になり、
//      AT_SECURE が 1。保存 ID のおかげで、実効 ID を 1000 と 0 の間で行き来できる
// 引数 "child" のときは、2 の setuid のプログラムとして動く
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <grp.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/auxv.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(cond)                                                     \
    do {                                                                \
        if (!(cond)) {                                                  \
            printf("FAIL line %d: %s (errno %d)\n", __LINE__, #cond, errno); \
            return 1;                                                   \
        }                                                               \
    } while (0)

static int as_setuid_program(void) {
    uid_t r, e, s;
    getresuid(&r, &e, &s);
    printf("setuid program: uid %u euid %u suid %u secure %lu\n", r, e, s, getauxval(AT_SECURE));
    CHECK(r == 1000 && e == 0 && s == 0 && getauxval(AT_SECURE) == 1);
    // 一時的に権限を手放し、また取り戻す
    CHECK(seteuid(1000) == 0 && geteuid() == 1000);
    CHECK(open("/tmp/secret", O_RDONLY) < 0 && errno == EACCES);
    CHECK(seteuid(0) == 0 && geteuid() == 0);
    CHECK(open("/tmp/secret", O_RDONLY) >= 0);
    return 0;
}

static int copy(const char *from, const char *to) {
    int in = open(from, O_RDONLY), out = open(to, O_WRONLY | O_CREAT | O_TRUNC, 0755);
    if (in < 0 || out < 0) return -1;
    char buf[4096];
    ssize_t n;
    while ((n = read(in, buf, sizeof buf)) > 0) write(out, buf, n);
    close(in);
    close(out);
    return 0;
}

int main(int argc, char **argv) {
    if (argc > 1 && strcmp(argv[1], "child") == 0) return as_setuid_program();
    CHECK(getuid() == 0);
    int fd = open("/tmp/secret", O_WRONLY | O_CREAT | O_TRUNC, 0600);
    CHECK(fd >= 0);
    close(fd);
    CHECK(copy("/bin/setuid", "/tmp/setuid-root") == 0);
    CHECK(chmod("/tmp/setuid-root", 04755) == 0);

    pid_t pid = fork();
    if (pid == 0) {
        gid_t groups[] = {10, 20};
        CHECK(setgroups(2, groups) == 0);
        CHECK(setgid(100) == 0);
        CHECK(setuid(1000) == 0);
        printf("dropped: uid %u euid %u gid %u groups %d\n", getuid(), geteuid(), getgid(),
               getgroups(0, NULL));
        CHECK(open("/tmp/secret", O_RDONLY) < 0 && errno == EACCES);
        CHECK(setuid(0) < 0 && errno == EPERM);
        // root のプロセス(親)にはシグナルを送れない。自分には送れる
        CHECK(kill(getppid(), 0) < 0 && errno == EPERM);
        CHECK(kill(getpid(), 0) == 0);
        execl("/tmp/setuid-root", "setuid-root", "child", (char *)NULL);
        printf("exec failed: %d\n", errno);
        _exit(1);
    }
    int status;
    waitpid(pid, &status, 0);
    unlink("/tmp/secret");
    unlink("/tmp/setuid-root");
    CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    printf("setuid: ok\n");
    return 0;
}
