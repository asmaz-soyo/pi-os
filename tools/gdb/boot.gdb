# 起動処理を 1 命令ずつ追う。QEMU は _start(物理アドレス、MMU は off)で止まっている。
# MMU を入れて higher half(0xffff...)に跳ぶまでの命令を出し、kernel_main まで進める
pios-regs
pios-boot
pios-regs
break kernel_main
continue
