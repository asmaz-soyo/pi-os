// mprotect(PROT_NONE):触ると SIGSEGV になるが、読み書きできるように戻すと中身はそのまま
#include <setjmp.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>

#define PAGE 4096
static sigjmp_buf back;

static void on_segv(int sig) {
    (void)sig;
    siglongjmp(back, 1);
}

int main(void) {
    char *p = mmap(NULL, 2 * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (p == MAP_FAILED) return 1;
    strcpy(p, "first page");
    strcpy(p + PAGE, "second page");
    printf("mprotect none: %d\n", mprotect(p, 2 * PAGE, PROT_NONE));
    signal(SIGSEGV, on_segv);
    if (sigsetjmp(back, 1) == 0) {
        volatile char c = p[0];
        (void)c;
        printf("read: no fault\n");
    } else {
        printf("read: SIGSEGV\n");
    }
    printf("mprotect read: %d\n", mprotect(p, PAGE, PROT_READ));
    printf("first: [%s]\n", p);
    printf("mprotect rw: %d\n", mprotect(p + PAGE, PAGE, PROT_READ | PROT_WRITE));
    printf("second: [%s]\n", p + PAGE);
    return 0;
}
