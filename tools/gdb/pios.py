# Pi-OS の GDB のコマンド(gdb-multiarch が読む Python)。pios.gdb から読み込む。
#
#   pios-regs           いまの例外レベル、pc、sp、MMU のレジスタ
#   pios-boot [N]       1 命令ずつ進め、higher half(0xffff...)に跳ぶまでの命令を出す(N 命令まで。
#                       ループは 1 回だけ出して飛ばす)
#   pios-syscalls [N]   システムコールの入口(kernel::syscall::dispatch)で止まり、番号・名前・引数を
#                       出して続ける(N 個まで)
import os
import re
import struct

import gdb

# カーネルは仮想アドレス 0xffff_0000_0000_0000 + 物理アドレス にリンクしている(higher half)
KERNEL_BASE = 0xFFFF_0000_0000_0000
ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))


def add_physical_symbols():
    """MMU を入れる前は物理アドレスで動くので、同じ ELF をずらして読み、物理アドレスにも名前を付ける"""
    elf = gdb.current_progspace().filename
    if elf:
        gdb.execute("add-symbol-file %s -o -0x%x" % (elf, KERNEL_BASE), to_string=True)


def syscall_names():
    """番号 → 名前。自動生成の表(docs/generated/syscalls.md)から読む"""
    names = {}
    path = os.path.join(ROOT, "docs/generated/syscalls.md")
    try:
        with open(path, encoding="utf-8") as f:
            for line in f:
                m = re.match(r"\| (\d+) \| `(\w+)` \|", line)
                if m:
                    names[int(m.group(1))] = m.group(2)
    except OSError:
        pass
    return names


def reg(name):
    """レジスタの値(QEMU が見せないものは None)"""
    try:
        return int(gdb.parse_and_eval("$" + name)) & 0xFFFF_FFFF_FFFF_FFFF
    except gdb.error:
        return None


def where(pc):
    """pc の命令を「アドレス <関数+ずれ>: 命令」の形で"""
    return gdb.execute("x/i 0x%x" % pc, to_string=True).strip().lstrip("=> ").strip()


class Regs(gdb.Command):
    """いまの例外レベル、pc、sp と、MMU まわりのシステムレジスタを出す"""

    def __init__(self):
        super().__init__("pios-regs", gdb.COMMAND_USER)

    def invoke(self, arg, from_tty):
        cpsr = reg("cpsr")
        el = (cpsr >> 2) & 3 if cpsr is not None else "?"
        print("EL%s  pc %s" % (el, where(reg("pc"))))
        print("     sp 0x%016x" % reg("sp"))
        # QEMU の gdbstub はシステムレジスタも見せる(版によっては見せない)
        sctlr = reg("SCTLR_EL1") if reg("SCTLR") is None else reg("SCTLR")
        if sctlr is not None:
            print("     SCTLR_EL1 0x%x (MMU %s)" % (sctlr, "on" if sctlr & 1 else "off"))
        for name in ["TTBR0_EL1", "TTBR1_EL1", "VBAR_EL1", "ESR_EL1", "FAR_EL1"]:
            v = reg(name)
            if v is not None:
                print("     %-9s 0x%016x" % (name, v))


class Boot(gdb.Command):
    """1 命令ずつ進め、higher half に跳ぶまでの命令を出す。引数は進める命令の上限(既定 2000)。
    一度見た命令に戻ってきたらループとみなし、それまでに見た一番後ろの命令の次まで一気に進める
    (BSS を 0 で埋めるループなどを、何千回も 1 命令ずつ回らないため)"""

    def __init__(self):
        super().__init__("pios-boot", gdb.COMMAND_USER)

    def invoke(self, arg, from_tty):
        limit = int(arg) if arg.strip() else 2000
        seen = set()
        el = None
        # stepi のたびに出る「0x... in _start ()」を出さない
        gdb.execute("set suppress-cli-notifications on")
        try:
            for _ in range(limit):
                pc = reg("pc")
                if pc >= KERNEL_BASE:
                    print("--- higher half:0x%x に跳んだ(ここからは仮想アドレス) ---" % pc)
                    print(where(pc))
                    return
                cur = (reg("cpsr") >> 2) & 3
                if cur != el:
                    print("--- EL%d ---" % cur)
                    el = cur
                if pc in seen and pc < max(seen):
                    end = max(seen) + 4
                    print("    (ループ:0x%x まで一気に進める)" % end)
                    self.run_to(end)
                    continue
                seen.add(pc)
                print(where(pc))
                gdb.execute("stepi", to_string=True)
            print("--- %d 命令進めたが、まだ higher half に跳んでいない ---" % limit)
        finally:
            gdb.execute("set suppress-cli-notifications off")

    @staticmethod
    def run_to(addr):
        """addr まで進める。ループの出口がそこでなかったときのため、kernel_main にも止まる場所を置く"""
        stops = [
            gdb.Breakpoint("*0x%x" % addr, internal=True, temporary=True),
            gdb.Breakpoint("*0x%x" % (int(gdb.parse_and_eval("&kernel_main")) | KERNEL_BASE),
                           internal=True, temporary=True),
        ]
        gdb.execute("continue", to_string=True)
        for bp in stops:
            if bp.is_valid():
                bp.delete()


class Syscalls(gdb.Command):
    """システムコールの入口で止まり、番号・名前・引数を出して続ける。引数は数の上限(既定 20)"""

    def __init__(self):
        super().__init__("pios-syscalls", gdb.COMMAND_USER)

    def invoke(self, arg, from_tty):
        limit = int(arg) if arg.strip() else 20
        names = syscall_names()
        # 入口の 1 命令目に置く(関数名に置くと、前置き(prologue)のあとで止まり、x1 が変わっている)
        bp = gdb.Breakpoint("*'kernel::syscall::dispatch'", internal=True)
        bp.silent = True
        entry = int(gdb.parse_and_eval("&'kernel::syscall::dispatch'")) & 0xFFFF_FFFF_FFFF_FFFF
        try:
            shown = 0
            while shown < limit:
                gdb.execute("continue", to_string=True)
                # ブレークポイント以外の理由で止まることがある(別のコアの知らせなど):数えない
                if reg("pc") != entry:
                    continue
                shown += 1
                # dispatch(p, nr, a):x0 = プロセス、x1 = 番号、x2 = 引数 6 つの配列のアドレス
                nr = reg("x1")
                raw = gdb.selected_inferior().read_memory(reg("x2"), 24)
                args = struct.unpack("<3Q", bytes(raw))
                print(
                    "syscall %3d %-16s (0x%x, 0x%x, 0x%x)"
                    % (nr, names.get(nr, "?"), args[0], args[1], args[2])
                )
        finally:
            bp.delete()


add_physical_symbols()
Regs()
Boot()
Syscalls()
