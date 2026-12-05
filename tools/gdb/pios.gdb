# Pi-OS の GDB の共通設定。`cargo xtask gdb` が QEMU(`cargo xtask run --gdb`)につないでから読む。
# コマンド(pios-regs、pios-boot、pios-syscalls)の中身は pios.py
set pagination off
set confirm off
set print pretty on
source tools/gdb/pios.py
