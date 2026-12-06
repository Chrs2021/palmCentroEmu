#!/bin/sh
# Build uARM's C original with this project's Centro device and an instruction trace, for
# comparing the Rust port against it: CTRACE_N=n prints the CPU state before each of the first
# n instructions (the same line format as centro-emu --trace) and exits.
set -e
cd "$(dirname "$0")/.."
U=third_party/uARM
B=build/ctrace
rm -rf $B && mkdir -p $B
cp $U/*.c $U/*.h $B/
DEVICE=${DEVICE:-centro}
case $DEVICE in
	755p) DEVFILE=devicePalm755p ;;
	*) DEVFILE=devicePalmCentro ;;
esac
cp src/$DEVFILE.c $B/
cat >> $B/CPU.c <<'C'

void cpuTrace(struct ArmCpu *cpu)
{
	fprintf(stderr, "%08x %c %08x r0=%08x r1=%08x r2=%08x r3=%08x r4=%08x r5=%08x r6=%08x r7=%08x r8=%08x r9=%08x r10=%08x r11=%08x r12=%08x sp=%08x lr=%08x\n",
		cpu->regs[15], cpu->T ? 'T' : 'A', cpuPrvMaterializeCPSR(cpu),
		cpu->regs[0], cpu->regs[1], cpu->regs[2], cpu->regs[3], cpu->regs[4], cpu->regs[5], cpu->regs[6], cpu->regs[7],
		cpu->regs[8], cpu->regs[9], cpu->regs[10], cpu->regs[11], cpu->regs[12], cpu->regs[13], cpu->regs[14]);
}
C
python3 - "$B/socPXA.c" <<'PY'
import sys
p = sys.argv[1]
s = open(p).read()
s = s.replace("void socRun(struct SoC* soc)\n{\n\tuint32_t cycles = 0;",
  "void cpuTrace(struct ArmCpu *cpu);\nvoid socRun(struct SoC* soc)\n{\n\tuint32_t cycles = 0;\n\tunsigned long long cyc64 = 0;\n"
  "\tlong traceN = getenv(\"CTRACE_N\") ? atol(getenv(\"CTRACE_N\")) : 0;\n"
  "\tunsigned long long sample = getenv(\"CTRACE_SAMPLE\") ? strtoull(getenv(\"CTRACE_SAMPLE\"), 0, 0) : 0;\n"
  "\tunsigned long long from = getenv(\"CTRACE_FROM\") ? strtoull(getenv(\"CTRACE_FROM\"), 0, 0) : 0;\n"
  "\tunsigned long long to = getenv(\"CTRACE_TO\") ? strtoull(getenv(\"CTRACE_TO\"), 0, 0) : 0;\n"
  "\tunsigned long long stop = getenv(\"CTRACE_STOP\") ? strtoull(getenv(\"CTRACE_STOP\"), 0, 0) : 0;\n"
  "\tif (getenv(\"CPU_START\")) cpuReset(soc->cpu, strtoul(getenv(\"CPU_START\"), 0, 0));\n")
s = s.replace("\t\tcpuCycle(soc->cpu);\n\t}\n}",
  "\t\tcyc64++;\n"
  "\t\tif ((sample && !(cyc64 % sample)) || (to && cyc64 >= from && cyc64 <= to)) {\n\t\t\tfprintf(stderr, \"S %llu \", cyc64);\n\t\t\tcpuTrace(soc->cpu);\n\t\t}\n"
  "\t\tif (stop && cyc64 >= stop)\n\t\t\texit(0);\n"
  "\t\tif (traceN) {\n\t\t\tcpuTrace(soc->cpu);\n\t\t\tif (!--traceN)\n\t\t\t\texit(0);\n\t\t}\n\t\tcpuCycle(soc->cpu);\n\t}\n}")
# the 755p's OS writes interrupt-controller registers uARM does not have; accept them as palm-emu does
pic = sys.argv[1].replace("socPXA.c", "pxa_IC.c")
t = open(pic).read()
t = t.replace("\t\tdefault:\n\t\t\treturn false;\n\t}\n\t\n\tif (write)\n\t\tsocIcPrvHandleChanges(ic);", "\t\tdefault:\n\t\t\tif (!write) val = 0;\n\t\t\tbreak;\n\t}\n\t\n\tif (write)\n\t\tsocIcPrvHandleChanges(ic);", 1)
open(pic, "w").write(t)
# uARM's erase wants exactly two address bytes; a 64 MB small-page part sends three (as palm-emu has it)
pn = sys.argv[1].replace("socPXA.c", "nand.c")
t = open(pn).read()
t = t.replace("nand->addrBytesRxed != 2)", "nand->addrBytesRxed != nand->pageAddrBytes)", 1)
# and it sizes the row address as floor(log2(pages)) bits: 2 bytes for 131072 pages, which need 3
t = t.replace("nand->pageAddrBytes = (31 - __builtin_clz(nandPages - 1) + 7) / 8;", "nand->pageAddrBytes = (32 - __builtin_clz(nandPages - 1) + 7) / 8;", 1)
open(pn, "w").write(t)
open(p, "w").write(s)
PY
grep -q cpuTrace $B/socPXA.c
SDLC=$(sdl2-config --cflags | sed 's#/SDL2##g')
OBJS=""
for f in main_pc CPU MMU cp15 mem RAM ROM icache gdbstub vSD keys palmoscalls socPXA pxa_IC pxa_MMC pxa_TIMR pxa_RTC pxa_UART pxa_PwrClk pxa_I2S pxa_GPIO pxa_DMA pxa_LCD pxa_PWM pxa_AC97 pxa_MemCtrl pxa_I2C pxa_SSP pxa255_UDC pxa270_UDC pxa255_DSP pxa270_IMC pxa270_KPC pxa270_WMMX ac97dev_WM9712L nand $DEVFILE; do
	clang -O2 -w -D_FILE_OFFSET_BITS=64 -DGDB_STUB_ENABLED -DSDL_ENABLED $SDLC -I$B -c -o $B/$f.o $B/$f.c &
	OBJS="$OBJS $B/$f.o"
done
wait
clang -o $B/uarm-ctrace $OBJS $(sdl2-config --libs)
echo built $B/uarm-ctrace
