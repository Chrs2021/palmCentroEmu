#!/usr/bin/env python3
"""Unpack a Treo updater (the user's own) into its boot stages and OS image.

The updater's data databases (type 'data', creator 'hROM') hold their content in records of an
8-byte header ('DBLK' and a big-endian length) and a payload. A file split across databases
(torino-rom.zip.a ... .h) starts with a 32-byte 'HACKSPLIT:<parts>:<size>' header. Each file has
an .md5 database to check it against.

    tools/palm-updater.py UPDATER_DIR OUT_DIR

Writes OUT_DIR/<name> for each stage (torino-ipl-pvt, torino-spl, torino-bl, ...) and the
joined zip, checked against its MD5. Nothing leaves this machine; OUT_DIR should be under
build/ (git-ignored).
"""

import hashlib
import os
import re
import struct
import sys


def records(path):
    b = open(path, "rb").read()
    n = struct.unpack(">H", b[76:78])[0]
    offs = [struct.unpack(">I", b[78 + 8 * i:82 + 8 * i])[0] for i in range(n)] + [len(b)]
    out = []
    for i in range(n):
        r = b[offs[i]:offs[i + 1]]
        if r[:4] != b"DBLK" or struct.unpack(">I", r[4:8])[0] != len(r) - 8:
            raise ValueError(f"{path}: record {i} is not a DBLK block")
        out.append(r[8:])
    return out


def db_name(path):
    return open(path, "rb").read(32).split(b"\0")[0].decode("latin1")


def main():
    if len(sys.argv) != 3:
        print(__doc__)
        return 2
    src, out = sys.argv[1], sys.argv[2]
    os.makedirs(out, exist_ok=True)
    files = {}
    md5s = {}
    for f in sorted(os.listdir(src)):
        p = os.path.join(src, f)
        if not f.endswith(".pdb") or not f.startswith("torino-"):
            continue
        name = db_name(p)
        data = b"".join(records(p))
        if name.endswith(".md5"):
            m = re.match(rb"([0-9a-f]{32}) \*(\S+)", data)
            if m:
                md5s[m.group(2).decode()] = m.group(1).decode()
            continue
        sp = re.match(r"(.*)\.([a-z])$", name)
        if sp and sp.group(1).endswith(".zip"):
            files.setdefault(sp.group(1), []).append((sp.group(2), data))
        else:
            files[name] = data
    ok = True
    for name, data in sorted(files.items()):
        if isinstance(data, list):
            data = b"".join(d for _, d in sorted(data))
            m = re.match(rb"HACKSPLIT:(\d+):(\d+)\0", data)
            if not m:
                print(f"{name}: no split header")
                ok = False
                continue
            size = int(m.group(2))
            data = data[32:32 + size]
        digest = hashlib.md5(data).hexdigest()
        want = md5s.get(name)
        status = "md5 ok" if want == digest else ("no md5" if want is None else "MD5 MISMATCH")
        ok &= status != "MD5 MISMATCH"
        with open(os.path.join(out, name), "wb") as f:
            f.write(data)
        print(f"{name:24s} {len(data):9d} bytes  {status}")
    # the NOR image: chip select 0 as the 755p's loaders and DAL address it (SPL layout
    # table "TORI": SPL at 0x80000, boot loader at 0x100000, OS card at 0x200000)
    roms = [n for n in os.listdir(out) if n.endswith(".rom")]
    if "torino-rom.zip" in files:
        import zipfile
        with zipfile.ZipFile(os.path.join(out, "torino-rom.zip")) as z:
            names = [n for n in z.namelist() if n.endswith(".rom")]
            z.extract(names[0], out)
            roms = names
    if roms and all(k in files for k in ("torino-ipl-pvt", "torino-spl", "torino-bl")):
        card = open(os.path.join(out, roms[0]), "rb").read()
        nor = bytearray(b"\xff" * (0x200000 + len(card)))
        for name, at in (("torino-ipl-pvt", 0), ("torino-spl", 0x80000), ("torino-bl", 0x100000), ("torino-bl2", 0x140000)):
            d = open(os.path.join(out, name), "rb").read()
            nor[at:at + len(d)] = d
        nor[0x200000:] = card
        with open(os.path.join(out, "nor.img"), "wb") as f:
            f.write(nor)
        print(f"{'nor.img':24s} {len(nor):9d} bytes  IPL 0, SPL 0x80000, BL 0x100000, BL2 0x140000, OS 0x200000")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
