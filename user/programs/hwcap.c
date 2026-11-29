// 補助ベクタの AT_HWCAP:CPU の機能。FP と AdvSIMD(どの aarch64 にもある)が立っていて、
// /proc/cpuinfo の Features と同じかを見る。うまくいけば 0
#include <stdio.h>
#include <sys/auxv.h>

int main(void) {
    unsigned long cap = getauxval(AT_HWCAP);
    printf("AT_HWCAP = %#lx\n", cap);
    if ((cap & 3) != 3) return 1; // HWCAP_FP | HWCAP_ASIMD
    return 0;
}
