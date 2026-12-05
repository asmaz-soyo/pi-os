/* QEMU -M virt:RAM は 0x4000_0000 から。2MiB ずらして置く。QEMU は ELF のカーネルのとき、
   RAM の先頭からカーネルの手前までに収まれば DTB(1MiB)を置く */
KERNEL_BASE = 0x40200000;
/* カーネルのある 1GiB(0x4000_0000〜)はすべて RAM */
BOOT_DEVICE_START = 0x100000000;
INCLUDE kernel.ld
