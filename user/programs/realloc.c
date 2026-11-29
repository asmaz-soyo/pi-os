// 大きな realloc:musl の mallocng は、大きな領域を mremap(MREMAP_MAYMOVE)で伸ばし縮めする。
// 何度伸ばし縮めしても、中身が残ること(ほかの割り当てと混ぜて)
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int main(void) {
    size_t size = 100 * 1024;
    unsigned char *p = malloc(size);
    for (size_t i = 0; i < size; i++) p[i] = (unsigned char)(i * 7);
    void *other[16];
    int ok = 1;
    for (int round = 0; round < 40; round++) {
        size_t next = round % 3 == 2 ? size / 2 : size * 2;
        if (next > 16u << 20) next = 300 * 1024;
        other[round % 16] = malloc(4096 + round * 1000);
        memset(other[round % 16], round, 4096);
        p = realloc(p, next);
        size_t keep = next < size ? next : size;
        for (size_t i = 0; i < keep; i++) ok &= p[i] == (unsigned char)(i * 7);
        for (size_t i = keep; i < next; i++) p[i] = (unsigned char)(i * 7);
        size = next;
        if (round >= 15) free(other[(round + 1) % 16]);
    }
    printf("realloc kept the contents: %d\n", ok);
    return 0;
}
