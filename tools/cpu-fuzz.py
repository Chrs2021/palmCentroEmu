#!/usr/bin/env python3
"""Compare the Rust CPU against uARM's C original on random programs.

Generates a random ARMv5TE program (ARM and Thumb: data processing, multiplies, DSP ops,
loads/stores including misaligned ones that abort, block transfers, swaps, conditional
branches, undefined instructions and SWIs), assembles it with clang, runs it in both
emulators with an instruction trace, and reports the first line where the traces differ.

Left out on purpose, where the port follows the architecture and uARM does not: ADCS (uARM
computes V wrongly), QSUB/QDSUB (uARM checks addition overflow), MSR to the SPSR (uARM
ignores the field mask). Exceptions start with F clear, because uARM clears F on every
exception and the port keeps it.

    tools/cpu-fuzz.py [--seed N] [--count N] [--mmu] [--keep]
"""

import argparse
import os
import random
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = os.path.join(ROOT, "build", "fuzz")
RUST = os.path.join(ROOT, "emu", "target", "release", "palm-emu")
CTRACE = os.path.join(ROOT, "build", "ctrace", "uarm-ctrace")
LLVM = subprocess.run(["brew", "--prefix", "llvm"], capture_output=True, text=True).stdout.strip()

CONDS = ["eq", "ne", "cs", "cc", "mi", "pl", "vs", "vc", "hi", "ls", "ge", "lt", "gt", "le"]
DST = [f"r{i}" for i in range(11)]          # r11 is scratch, r12 the data base, r13 the stack
SRC = [f"r{i}" for i in range(13)]


def imm_operand(r):
    v = r.getrandbits(8)
    rot = r.randrange(16) * 2
    val = ((v >> rot) | (v << (32 - rot))) & 0xFFFFFFFF if rot else v
    return f"#{val}"


def operand2(r):
    k = r.randrange(5)
    rm = r.choice(SRC)
    if k == 0:
        return imm_operand(r)
    if k == 1:
        return rm
    if k == 2:
        sh = r.choice(["lsl", "lsr", "asr", "ror"])
        n = r.randrange(1, 32)
        return f"{rm}, {sh} #{n}"
    if k == 3:
        return f"{rm}, rrx"
    sh = r.choice(["lsl", "lsr", "asr", "ror"])
    return f"{rm}, {sh} {r.choice(DST)}"


def cond(r, p=0.3):
    return r.choice(CONDS) if r.random() < p else ""


def arm_dp(r):
    op = r.choice(["and", "eor", "sub", "rsb", "add", "adc", "sbc", "rsc", "orr", "mov", "bic", "mvn", "tst", "teq", "cmp", "cmn"])
    c = cond(r)
    if op in ("tst", "teq", "cmp", "cmn"):
        return f"{op}{c} {r.choice(SRC)}, {operand2(r)}"
    s = "s" if (r.random() < 0.5 and op != "adc") else ""
    if op in ("mov", "mvn"):
        return f"{op}{s}{c} {r.choice(DST)}, {operand2(r)}"
    return f"{op}{s}{c} {r.choice(DST)}, {r.choice(SRC)}, {operand2(r)}"


def distinct(r, n):
    return r.sample(DST, n)


def arm_mul(r):
    c = cond(r)
    s = "s" if r.random() < 0.5 else ""
    k = r.randrange(6)
    a, b, d, e = distinct(r, 4)
    if k == 0:
        return f"mul{s}{c} {a}, {b}, {d}"
    if k == 1:
        return f"mla{s}{c} {a}, {b}, {d}, {e}"
    op = ["umull", "umlal", "smull", "smlal"][k - 2]
    return f"{op}{s}{c} {a}, {b}, {d}, {e}"


def arm_dsp(r):
    a, b, d, e = distinct(r, 4)
    k = r.randrange(7)
    xy = r.choice(["bb", "bt", "tb", "tt"])
    if k == 0:
        return f"smla{xy} {a}, {b}, {d}, {e}"
    if k == 1:
        return f"smul{xy} {a}, {b}, {d}"
    if k == 2:
        return f"smlaw{xy[1]} {a}, {b}, {d}, {e}"
    if k == 3:
        return f"smulw{xy[1]} {a}, {b}, {d}"
    if k == 4:
        return f"smlal{xy} {a}, {b}, {d}, {e}"
    if k == 5:
        return f"{r.choice(['qadd', 'qdadd'])} {a}, {b}, {d}"
    return f"clz {a}, {b}"


def arm_mem(r):
    k = r.randrange(9)
    c = cond(r, 0.2)
    rd = r.choice(DST)
    sign = r.choice(["", "-"])
    if k in (0, 1):
        off = r.randrange(0, 256, 4) if r.random() < 0.9 else r.randrange(256)
        return f"{r.choice(['ldr', 'str'])}{c} {rd}, [r12, #{sign}{off}]"
    if k == 2:
        return f"{r.choice(['ldrb', 'strb'])}{c} {rd}, [r12, #{sign}{r.randrange(256)}]"
    if k in (3, 4):
        off = r.randrange(0, 256, 2) if r.random() < 0.9 else r.randrange(256)
        return f"{r.choice(['ldrh', 'strh', 'ldrsh'])}{c} {rd}, [r12, #{sign}{off}]"
    if k == 5:
        return f"ldrsb{c} {rd}, [r12, #{sign}{r.randrange(256)}]"
    if k == 6:
        base = r.choice([0, 2, 4, 6, 8])
        off = r.randrange(0, 256, 8) if r.random() < 0.85 else r.randrange(0, 256, 4)
        return f"{r.choice(['ldrd', 'strd'])}{c} r{base}, r{base + 1}, [r12, #{sign}{off}]"
    if k == 7:
        regs = sorted(r.sample(range(11), r.randrange(1, 6)))
        lst = ", ".join(f"r{x}" for x in regs)
        return f"{r.choice(['ldm', 'stm'])}{r.choice(['ia', 'ib', 'da', 'db'])}{c} r12, {{{lst}}}"
    a, b = distinct(r, 2)
    return f"{r.choice(['swp', 'swpb'])}{c} {a}, {b}, [r12]"


THUMB_LO = [f"r{i}" for i in range(7)]       # r7 is the thumb data base


def thumb_instr(r):
    k = r.randrange(12)
    a, b = r.choice(THUMB_LO), r.choice(THUMB_LO + ["r7"])
    if k == 0:
        return f"{r.choice(['lsls', 'lsrs', 'asrs'])} {a}, {b}, #{r.randrange(1, 32)}"
    if k == 1:
        return f"{r.choice(['adds', 'subs'])} {a}, {b}, {r.choice(THUMB_LO)}"
    if k == 2:
        return f"{r.choice(['adds', 'subs'])} {a}, {b}, #{r.randrange(8)}"
    if k == 3:
        return f"{r.choice(['movs', 'cmp', 'adds', 'subs'])} {a}, #{r.randrange(256)}"
    if k in (4, 5):
        op = r.choice(["ands", "eors", "lsls", "lsrs", "asrs", "sbcs", "rors", "tst", "rsbs", "cmp", "cmn", "orrs", "muls", "bics", "mvns"])
        if op == "rsbs":
            return f"rsbs {a}, {b}, #0"
        if op == "muls":
            return f"muls {a}, {b}, {a}"
        return f"{op} {a}, {b}"
    if k == 6:
        hi = r.choice(["r8", "r9", "r10"])
        return r.choice([f"mov {hi}, {a}", f"mov {a}, {hi}", f"add {a}, {hi}", f"add {hi}, {a}", f"cmp {a}, {hi}", f"cmp {hi}, {a}"])
    if k in (7, 8):
        op, al = r.choice([("ldr", 4), ("str", 4), ("ldrh", 2), ("strh", 2), ("ldrb", 1), ("strb", 1)])
        return f"{op} {a}, [r7, #{r.randrange(32) * al}]"
    if k == 9:
        return f"add {a}, sp, #{r.randrange(0, 1024, 4)}"
    if k == 10:
        return f"{r.choice(['ldr', 'str'])} {a}, [sp, #{r.randrange(0, 1024, 4)}]"
    return f"lsls {a}, {b}"


def thumb_block(r, n):
    lines = ["mov r7, r12", "add r11, pc, #1", "bx r11", ".thumb"]
    i = 0
    label = 0
    while i < n:
        if r.random() < 0.12:
            lab = f".Lt{r.getrandbits(40):x}"
            lines.append(f"b{r.choice(CONDS)} {lab}")
            for _ in range(r.randrange(0, 3)):
                lines.append(thumb_instr(r))
                i += 1
            lines.append(f"{lab}:")
        elif r.random() < 0.05:
            lines += ["push {r0, r1, r2, lr}", thumb_instr(r), "pop {r0, r1, r2}", "pop {r3}"]
            i += 4
        else:
            lines.append(thumb_instr(r))
            i += 1
        label += 1
    lines += [".balign 4", "bx pc", "nop", ".arm"]
    return lines


def program(seed, count, mmu):
    r = random.Random(seed)
    L = [
        ".syntax unified",
        ".text",
        ".arm",
        ".global _start",
        "_start:",
        "b reset", "b und_h", "b swi_h", "b pabt_h", "b dabt_h", "b .", "b .", "b .",
        "und_h: movs pc, lr",
        "swi_h: movs pc, lr",
        "pabt_h: b pabt_h",
        "dabt_h: subs pc, lr, #4",
        "reset:",
        "msr cpsr_c, #0x13",
        "ldr r12, =0xA0010000",
        "ldr sp, =0xA0020000",
    ]
    for i in range(12):
        L.append(f"ldr r{i}, =0x{r.getrandbits(32):08x}")
    # random data around the data base and the stack
    L += ["mov r11, #0", "ldr r10, =0xA000F000", "ldr r9, =0xA0021000", "ldr r8, =0x9E3779B9"]
    L += ["1: str r8, [r10], #4", "add r8, r8, r8, ror #7", "eor r8, r8, r10", "cmp r10, r9", "blo 1b"]
    if mmu:
        L += [
            "ldr r0, =0xA0004000", "mov r1, #0", "add r2, r0, #0x4000",
            "2: str r1, [r0], #4", "cmp r0, r2", "blo 2b",
            "ldr r0, =0xA0004000",
            "ldr r1, =0x00000C0E", "str r1, [r0]",                     # VA 0 -> ROM, AP=3, C/B
            "ldr r1, =0xA0000C0E", "ldr r2, =(0xA0004000 + 0xA00 * 4)", "str r1, [r2]",
            "ldr r1, =0xA0100C0E", "str r1, [r2, #4]",
            "mov r1, #1", "mcr p15, 0, r1, c3, c0, 0",                  # domain 0: client
            "mcr p15, 0, r0, c2, c0, 0",
            "mrc p15, 0, r1, c1, c0, 0", "orr r1, r1, #1", "orr r1, r1, #0x1000",
            "mcr p15, 0, r1, c1, c0, 0", "nop", "nop", "nop",
        ]
    for i in range(11):
        L.append(f"ldr r{i}, =0x{r.getrandbits(32):08x}")
    L += ["b body", ".ltorg", "body:"]
    i = 0
    while i < count:
        x = r.random()
        if x < 0.40:
            L.append(arm_dp(r))
        elif x < 0.48:
            L.append(arm_mul(r))
        elif x < 0.53:
            L.append(arm_dsp(r))
        elif x < 0.54:
            L.append(f"mrs {r.choice(DST)}, cpsr")
        elif x < 0.74:
            L.append(arm_mem(r))
        elif x < 0.80:
            lab = f".La{r.getrandbits(40):x}"
            L.append(f"b{r.choice(CONDS)} {lab}")
            for _ in range(r.randrange(0, 3)):
                L.append(arm_dp(r))
                i += 1
            L.append(f"{lab}:")
        elif x < 0.81:
            L.append(r.choice(["swi #1", ".word 0xe7f000f0", "swi #0x55"]))
        elif x < 0.89:
            n = r.randrange(3, 30)
            L += thumb_block(r, n)
            i += n
            continue
        else:
            L.append(arm_dp(r))
        i += 1
    L += ["end: b end", ".ltorg"]
    return "\n".join(L) + "\n"


def run(cmd, env=None):
    p = subprocess.run(cmd, capture_output=True, text=True, env=env, timeout=600)
    return p.stdout + p.stderr


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--count", type=int, default=3000)
    ap.add_argument("--mmu", action="store_true")
    ap.add_argument("--steps", type=int, default=0)
    ap.add_argument("--keep", action="store_true")
    a = ap.parse_args()
    os.makedirs(OUT, exist_ok=True)
    base = os.path.join(OUT, f"fuzz-{a.seed}{'-mmu' if a.mmu else ''}")
    with open(base + ".S", "w") as f:
        f.write(program(a.seed, a.count, a.mmu))
    out = run(["clang", "--target=armv5te-none-eabi", "-c", "-o", base + ".o", base + ".S"])
    if out.strip():
        print(out)
        return 2
    run([os.path.join(LLVM, "bin", "llvm-objcopy"), "-O", "binary", "-j", ".text", base + ".o", base + ".bin"])
    relocs = run([os.path.join(LLVM, "bin", "llvm-objdump"), "-r", base + ".o"])
    if "R_ARM" in relocs:
        print("relocations left in the object:\n" + relocs)
        return 2
    steps = a.steps or a.count * 3 + 100000
    env = dict(os.environ, CTRACE_N=str(steps))
    c = [l for l in run([CTRACE, "-r", base + ".bin"], env).splitlines() if l[:8].strip() and l[8:11] in (" A ", " T ")]
    rs = [l for l in run([RUST, base + ".bin", "--trace", str(steps), "--headless", "0"]).splitlines() if l[8:11] in (" A ", " T ")]
    n = min(len(c), len(rs))
    for i in range(n):
        if c[i] != rs[i]:
            print(f"seed {a.seed}: traces differ at step {i} of {n}")
            for j in range(max(0, i - 3), min(n, i + 2)):
                print(f"  C    {c[j]}")
                print(f"  Rust {rs[j]}")
            return 1
    pcs = [l[:8] for l in c[:n]]
    last = max((i for i in range(1, n) if pcs[i] != pcs[i - 1]), default=0)
    thumb = sum(1 for l in c[:last] if l[9] == "T")
    print(f"seed {a.seed}{' mmu' if a.mmu else ''}: {n} steps identical; program ran {last} steps ({thumb} Thumb, {len(set(pcs))} distinct PCs), ended at {pcs[last]}")
    if not a.keep:
        for ext in (".o",):
            os.remove(base + ext)
    return 0


if __name__ == "__main__":
    sys.exit(main())
