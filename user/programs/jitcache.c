// JIT のまね:メモリに機械語を書き、キャッシュを掃除して(DC CVAU、IC IVAU。そのために CTR_EL0 を読む)、
// 実行する。V8(Node.js)は、作った機械語を動かす前にこれをする。DC ZVA(0 で埋める)も EL0 から使える
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>

int main(void) {
    uint64_t ctr;
    __asm__ volatile("mrs %0, ctr_el0" : "=r"(ctr));
    printf("CTR_EL0 readable: %d\n", ctr != 0);
    uint64_t dczid;
    __asm__ volatile("mrs %0, dczid_el0" : "=r"(dczid));
    printf("DC ZVA allowed: %d\n", (dczid & 0x10) == 0);

    uint32_t *code = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    // mov w0, #42; ret
    code[0] = 0x52800540;
    code[1] = 0xd65f03c0;
    __builtin___clear_cache((char *)code, (char *)(code + 2));
    mprotect(code, 4096, PROT_READ | PROT_EXEC);
    int (*f)(void) = (int (*)(void))code;
    printf("generated code returns: %d\n", f());
    // 書き換えて、もう一度
    mprotect(code, 4096, PROT_READ | PROT_WRITE);
    code[0] = 0x52800ce0; // mov w0, #103
    __builtin___clear_cache((char *)code, (char *)(code + 2));
    mprotect(code, 4096, PROT_READ | PROT_EXEC);
    printf("rewritten code returns: %d\n", f());

    // DC ZVA で 0 にする(ブロックの大きさは DCZID_EL0 から)
    size_t block = 4u << (dczid & 0xf);
    static char buf[4096] __attribute__((aligned(4096)));
    memset(buf, 7, sizeof buf);
    __asm__ volatile("dc zva, %0" ::"r"(buf) : "memory");
    printf("dc zva cleared a block: %d\n", buf[0] == 0 && buf[block - 1] == 0 && buf[block] == 7);
    return 0;
}
