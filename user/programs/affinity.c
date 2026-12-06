// sched_setaffinity でコアを 1 つずつ指定し、そのコアで動いているか(sched_getcpu = getcpu)を見る。
// fork した子が指定を受け継ぐことも確かめる
#define _GNU_SOURCE
#include <sched.h>
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

int main(void) {
    cpu_set_t all, one;
    if (sched_getaffinity(0, sizeof all, &all) != 0) return 1;
    int n = CPU_COUNT(&all), last = -1;
    printf("affinity: %d cpus\n", n);
    for (int cpu = 0; cpu < CPU_SETSIZE; cpu++) {
        if (!CPU_ISSET(cpu, &all)) continue;
        CPU_ZERO(&one);
        CPU_SET(cpu, &one);
        if (sched_setaffinity(0, sizeof one, &one) != 0) return 2;
        // 移ったあと、何度譲っても同じコアにいる
        for (int i = 0; i < 20; i++) {
            if (sched_getcpu() != cpu) {
                printf("on cpu %d, want %d\n", sched_getcpu(), cpu);
                return 3;
            }
            sched_yield();
        }
        printf("pinned to cpu %d\n", cpu);
        last = cpu;
    }
    pid_t pid = fork();
    if (pid == 0) {
        cpu_set_t got;
        sched_getaffinity(0, sizeof got, &got);
        _exit(CPU_COUNT(&got) == 1 && CPU_ISSET(last, &got) && sched_getcpu() == last ? 0 : 4);
    }
    int status;
    waitpid(pid, &status, 0);
    if (status != 0) return 5;
    printf("child inherits cpu %d\n", last);
    if (sched_setaffinity(0, sizeof all, &all) != 0) return 6;
    return 0;
}
