// mremap:マップの大きさを変える。縮める、後ろが空いていればその場で伸ばす、MREMAP_MAYMOVE なら
// 動かして伸ばす(中身はそのまま)。マップされていない場所は EFAULT(musl はこれで main のスレッドの
// スタックの終わりを探す:pthread_getattr_np)
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

#define PG 4096

static void show(const char *what, void *r) {
    printf("%s: %s\n", what, r == MAP_FAILED ? strerror(errno) : "ok");
}

int main(void) {
    // 4 ページ取って、後ろの 2 ページを外しておく(その場で伸ばせる隙間)
    char *a = mmap(NULL, 4 * PG, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    munmap(a + 2 * PG, 2 * PG);
    strcpy(a, "keep me");
    void *r = mremap(a, 2 * PG, 3 * PG, 0);
    show("grow in place", r);
    printf("same address: %d, contents kept: %d\n", r == a, strcmp(a, "keep me") == 0);
    a[3 * PG - 1] = 1; // 伸ばした所も書ける
    r = mremap(a, 3 * PG, PG, 0);
    printf("shrink: same address %d\n", r == a);

    // 後ろがふさがっている:動かさなければ ENOMEM、MAYMOVE なら動かす
    char *b = mmap(NULL, 2 * PG, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    char *wall = mmap(b + 2 * PG, PG, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0);
    (void)wall;
    strcpy(b + PG, "moved");
    show("grow without room", mremap(b, 2 * PG, 4 * PG, 0));
    char *c = mremap(b, 2 * PG, 4 * PG, MREMAP_MAYMOVE);
    show("grow with MREMAP_MAYMOVE", c);
    printf("contents moved: %d\n", c != MAP_FAILED && strcmp(c + PG, "moved") == 0);

    // 誤り
    char *hole = mmap(NULL, PG, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    munmap(hole, PG);
    show("not mapped", mremap(hole, PG, 2 * PG, 0));
    show("unaligned", mremap(a + 1, PG, 2 * PG, 0));
    show("bad flags", mremap(a, PG, 2 * PG, 0x80));

    // musl の pthread_getattr_np(main のスレッド):スタックの大きさが分かって、すぐ戻る
    pthread_attr_t at;
    size_t size = 0;
    void *base;
    pthread_getattr_np(pthread_self(), &at);
    pthread_attr_getstack(&at, &base, &size);
    printf("main stack size found: %d\n", size > 0);
    return 0;
}
