#!/usr/bin/env python3
"""Palm OS 5 (ARM) ROM cards: read one, split it into PRC/PDB files, and build one from them.

A card (as in a Treo updater's .rom) is little-endian and linked at a base address (0x20000000
on the Treo 755p): the card header (0xFEEDBEEF, "PalmCard") at 0, the storage header
(0xFEEDFACE, "ROM Store") at 0x100, a heap list, then one heap of chunks. Each chunk has an
8-byte header: word 0 = size of the whole chunk (low 24 bits) with a size adjustment (bits
24-27: unused bytes at the end) and flags; word 1 = lock count, owner and handle offset. The
first chunk is the database directory (count, then a pointer per database); each database is a
chunk holding its header (Palm's DatabaseHdrType laid out for ARM: 0x50 bytes) and its record
list, and each record or resource is a chunk of its own.

  palmcard.py info CARD                 list the card's databases and what its headers point at
  palmcard.py split CARD DIR            write each database as a .prc/.pdb
  palmcard.py build TEMPLATE DIR OUT [--leave NAME]...
                                        lay DIR's .prc/.pdb files out as a card, taking the
                                        header fields from TEMPLATE (a card of the same family),
                                        leaving out the databases named (the DAL maps 32 MB)

Never commit a card or what comes out of one: they are the user's ROM.
"""

import os
import struct
import sys

BASE_DEFAULT = 0x20000000
PRC_HDR = 78  # a PDB/PRC header before its record list


def u16(d, o):
    return struct.unpack_from('<H', d, o)[0]


def u32(d, o):
    return struct.unpack_from('<I', d, o)[0]


class Db:
    """One database: header fields, and its records or resources as
    (type, id, attr, uid, data) entries (type/id for resources, attr/uid for records)."""

    def __init__(self):
        self.name = b''
        self.name_raw = None  # the 32-byte field as stored, junk after the NUL included
        self.attr = 0
        self.version = 0
        self.dates = (0, 0, 0)
        self.modnum = 0
        self.type = b''
        self.creator = b''
        self.seed = 0
        self.appinfo = None
        self.sortinfo = None
        self.entries = []
        self.lid = 0  # where it was, in a card we read

    @property
    def is_rsrc(self):
        return bool(self.attr & 1)


def chunk_len(d, o):
    """Data length of the chunk whose data starts at card offset o."""
    w0 = u32(d, o - 8)
    return (w0 & 0xFFFFFF) - 8 - ((w0 >> 24) & 0xF)


class Card:
    def __init__(self, data):
        self.d = data
        if u32(data, 8) != 0xFEEDBEEF or data[0x10:0x18] != b'PalmCard':
            raise ValueError('not a Palm OS card')
        self.base = u32(data, 0x68) or BASE_DEFAULT
        self.store = 0x100
        if u32(data, self.store) != 0xFEEDFACE:
            raise ValueError('no storage header at 0x100')
        self.dbs = []
        dirp = u32(data, self.store + 0x3C) - self.base
        for i in range(u32(data, dirp + 4)):
            self.dbs.append(self.read_db(u32(data, dirp + 8 + 4 * i)))

    def off(self, lid):
        return lid - self.base

    def read_db(self, lid):
        d, o = self.d, self.off(lid)
        db = Db()
        db.lid = lid
        db.name = d[o:o + 32].split(b'\0')[0]
        db.name_raw = d[o:o + 32]
        db.attr, db.version = u16(d, o + 0x20), u16(d, o + 0x22)
        db.dates = (u32(d, o + 0x24), u32(d, o + 0x28), u32(d, o + 0x2C))
        db.modnum = u32(d, o + 0x30)
        ai, si = u32(d, o + 0x34), u32(d, o + 0x38)
        db.type, db.creator = d[o + 0x3C:o + 0x40][::-1], d[o + 0x40:o + 0x44][::-1]
        db.seed = u32(d, o + 0x44)
        if u32(d, o + 0x48):
            raise ValueError('%s: chained record lists are not handled' % db.name)
        n = u16(d, o + 0x4C)
        if ai:
            db.appinfo = d[self.off(ai):self.off(ai) + chunk_len(d, self.off(ai))]
        if si:
            db.sortinfo = d[self.off(si):self.off(si) + chunk_len(d, self.off(si))]
        e = o + 0x50
        for _ in range(n):
            if db.is_rsrc:
                t, rid, dl = d[e:e + 4][::-1], u16(d, e + 4), u32(d, e + 8)
                e += 12
                data = d[self.off(dl):self.off(dl) + chunk_len(d, self.off(dl))] if dl else b''
                db.entries.append((t, rid, 0, 0, data, dl))
            else:
                dl, attr = u32(d, e), d[e + 4]
                uid = d[e + 5] << 16 | d[e + 6] << 8 | d[e + 7]
                e += 8
                data = d[self.off(dl):self.off(dl) + chunk_len(d, self.off(dl))] if dl else b''
                db.entries.append((b'', 0, attr, uid, data, dl))
        return db

    def where(self, ptr):
        """Name what a pointer into the card points at: (db, entry index or 'hdr', offset)."""
        best = None
        for db in self.dbs:
            if db.lid <= ptr < db.lid + chunk_len(self.d, self.off(db.lid)):
                return (db.name, 'hdr', ptr - db.lid)
            for i, en in enumerate(db.entries):
                dl = en[5]
                if dl and dl <= ptr <= dl + len(en[4]):
                    best = (db.name, i, ptr - dl)
        return best


def to_prc(db):
    """A database as a .prc/.pdb file (big-endian, as on a desktop)."""
    n = len(db.entries)
    hdr = struct.pack('>32sHHIIIIII4s4sII', db.name_raw or db.name.ljust(32, b'\0')[:32], db.attr, db.version,
                      db.dates[0], db.dates[1], db.dates[2], db.modnum, 0, 0,
                      db.type, db.creator, db.seed, 0)
    hdr += struct.pack('>H', n)
    esz = 10 if db.is_rsrc else 8
    pos = len(hdr) + esz * n + 2
    ai_off = si_off = 0
    blobs = []
    if db.appinfo is not None:
        ai_off = pos
        blobs.append(db.appinfo)
        pos += len(db.appinfo)
    if db.sortinfo is not None:
        si_off = pos
        blobs.append(db.sortinfo)
        pos += len(db.sortinfo)
    hdr = hdr[:0x34] + struct.pack('>II', ai_off, si_off) + hdr[0x3C:]
    ents = b''
    for t, rid, attr, uid, data, _ in db.entries:
        if db.is_rsrc:
            ents += struct.pack('>4sHI', t, rid, pos)
        else:
            ents += struct.pack('>IB', pos, attr) + bytes([(uid >> 16) & 255, (uid >> 8) & 255, uid & 255])
        blobs.append(data)
        pos += len(data)
    return hdr + ents + b'\0\0' + b''.join(blobs)


def from_prc(raw):
    """A .prc/.pdb file as a Db."""
    db = Db()
    (name, db.attr, db.version, c, m, b, db.modnum, ai, si, db.type, db.creator, db.seed,
     _next, n) = struct.unpack_from('>32sHHIIIIII4s4sIIH', raw, 0)
    db.name = name.split(b'\0')[0]
    db.name_raw = name
    db.dates = (c, m, b)
    esz = 10 if db.is_rsrc else 8
    offs = []
    for i in range(n):
        e = PRC_HDR + esz * i
        if db.is_rsrc:
            t, rid, off = struct.unpack_from('>4sHI', raw, e)
            offs.append((off, t, rid, 0, 0))
        else:
            off, attr = struct.unpack_from('>IB', raw, e)
            uid = raw[e + 5] << 16 | raw[e + 6] << 8 | raw[e + 7]
            offs.append((off, b'', 0, attr, uid))
    # each piece runs to where the next one in the file starts (app info, sort info, then the
    # entries in order; an empty entry shares its offset with the next)
    seq = [x for x in (ai, si) if x] + [o for o, *_ in offs]
    ends = {}
    for k, o in enumerate(seq):
        nxt = [x for x in seq[k + 1:] if x >= o]
        ends.setdefault(k, nxt[0] if nxt else len(raw))
    def span_k(k):
        o = seq[k]
        return raw[o:ends[k]]
    k = 0
    if ai:
        db.appinfo = span_k(k)
        k += 1
    if si:
        db.sortinfo = span_k(k)
        k += 1
    for off, t, rid, attr, uid in offs:
        db.entries.append((t, rid, attr, uid, span_k(k), 0))
        k += 1
    return db


def header_refs(card):
    """The card and storage header words that name something in the card, as
    {offset: (kind, db name, ('hdr' | (type, id) | record index), delta)}; kind 'abs' for a
    pointer, 'rel' for an offset from the base. Words that only look like pointers (text,
    version fields) are those that land inside an entry rather than at its start."""
    d, B = card.d, card.base
    starts = {}
    for db in card.dbs:
        starts[db.lid] = (db.name, 'hdr')
        for i, en in enumerate(db.entries):
            if en[5]:
                starts.setdefault(en[5], (db.name, (en[0], en[1]) if db.is_rsrc else i))
    refs = {}
    for o in range(0, 0x200, 4):
        if 0x10 <= o < 0x50 or 0x108 <= o < 0x128:  # names
            continue
        v = u32(d, o)
        if v in starts:
            refs[o] = ('abs',) + starts[v] + (0,)
        elif v + B in starts and v >= 0x200:
            refs[o] = ('rel',) + starts[v + B] + (0,)
    br = u32(d, 0)
    if br >> 24 == 0xEA:
        tgt = B + 8 + ((br & 0xFFFFFF) << 2)
        if tgt in starts:
            refs[0] = ('branch',) + starts[tgt] + (0,)
    return refs


def align(x, a):
    return (x + a - 1) // a * a


def build(template, dbs, order=None, size=None):
    """Lay out `dbs` as a card with `template`'s header words, the named ones re-resolved."""
    t = template
    B = t.base
    refs = header_refs(t)
    tdirp = u32(t.d, t.store + 0x3C) - B
    heap = u32(t.d, u32(t.d, t.store + 0x30) - B + 4) - B  # heap list: count, then pointers
    hhdr = t.d[heap:heap + 0x14]
    if order is None:
        order = sorted(dbs, key=lambda db: (db.type, db.creator, db.name))
    # the directory: by type, then creator, then the one laid out last first
    phys = {id(db): i for i, db in enumerate(order)}
    dbs = sorted(dbs, key=lambda db: (db.type, db.creator, -phys[id(db)]))
    out = bytearray(t.d[:heap + 0x14])
    chunks = []  # (offset of chunk header, w0, w1)
    pos = heap + 0x14

    def put_chunk(data, owner, align32):
        nonlocal pos
        if align32:
            want = align(pos + 8, 32) - 8
            if want != pos:
                if want - pos < 8:
                    want += 32
                chunks.append((pos, 0x80000000 | (want - pos), None))  # free, linked later
                out.extend(b'\0' * (want - pos))
                pos = want
        adj = (-len(data)) % 4
        sz = 8 + len(data) + adj
        chunks.append((pos, (adj << 24) | sz, owner))
        out.extend(struct.pack('<II', (adj << 24) | sz, owner) + data + b'\0' * adj)
        pos += sz
        return B + pos - sz + 8

    # the directory first (its pointers are filled in below), then each database
    dir_lid = put_chunk(b'\0' * (8 + 4 * len(dbs)), 0xF1000000, False)
    where = {}
    for db in order:
        n = len(db.entries)
        esz = 12 if db.is_rsrc else 8
        hdr_lid = put_chunk(b'\0' * (0x50 + esz * n + 2), 0xF1000000, False)
        ai = put_chunk(db.appinfo, 0xF2000000, True) if db.appinfo is not None else 0
        si = put_chunk(db.sortinfo, 0xF2000000, True) if db.sortinfo is not None else 0
        ent = b''
        names = {('hdr',): hdr_lid}
        for i, (ty, rid, attr, uid, data, _) in enumerate(db.entries):
            lid = put_chunk(data, 0xF2000000, True)  # empty entries still get a chunk
            names[(ty, rid) if db.is_rsrc else i] = lid
            if db.is_rsrc:
                ent += ty[::-1] + struct.pack('<HHI', rid, 0, lid)
            else:
                ent += struct.pack('<IB', lid, attr) + bytes([(uid >> 16) & 255, (uid >> 8) & 255, uid & 255])
        h = struct.pack('<32sHHIIIIII', db.name_raw or db.name.ljust(32, b'\0')[:32], db.attr, db.version,
                        db.dates[0], db.dates[1], db.dates[2], db.modnum, ai, si)
        h += db.type[::-1] + db.creator[::-1] + struct.pack('<IIHH', db.seed, 0, n, 0xD2CE) + ent + b'\0\0'
        o = hdr_lid - B
        out[o:o + len(h)] = h
        where[db.name] = names
    o = dir_lid - B
    out[o:o + 8] = struct.pack('<II', 0, len(dbs))
    for i, db in enumerate(dbs):
        struct.pack_into('<I', out, o + 8 + 4 * i, [lid for lid in [where[db.name][('hdr',)]]][0])
    # the rest of the heap is one free chunk, then the 4-byte terminator
    total = size or align(pos + 8 + 4, 0x10000)
    end = total - 4
    chunks.append((pos, 0x80000000 | (end - pos), None))
    out.extend(b'\0' * (end - pos) + b'\0\0\0\0')
    # free chunks: word 0 = 0x80 << 24 | size, word 1 = halfwords to the next free chunk (the last
    # one to the terminator); the heap header holds halfwords from itself to the first
    free = [c for c in chunks if c[2] is None]
    for i, (fo, w0, _) in enumerate(free):
        nxt = free[i + 1][0] if i + 1 < len(free) else end
        struct.pack_into('<II', out, fo, w0, (nxt - fo) // 2)
    out[heap:heap + 0x14] = hhdr
    struct.pack_into('<I', out, heap + 4, total - heap)
    struct.pack_into('<I', out, heap + 8, (free[0][0] - heap) // 2)
    # header words that name databases or resources
    struct.pack_into('<I', out, 0x6C, total)
    for off, (kind, name, what, delta) in refs.items():
        key = ('hdr',) if what == 'hdr' else what
        lid = where.get(name, {}).get(key)
        if lid is None:
            print('warning: header +0x%x names %s %s, not in this set' % (off, name, what), file=sys.stderr)
            continue
        if kind == 'abs':
            struct.pack_into('<I', out, off, lid + delta)
        elif kind == 'rel':
            struct.pack_into('<I', out, off, lid + delta - B)
        else:
            struct.pack_into('<I', out, 0, 0xEA000000 | (((lid - B - 8) >> 2) & 0xFFFFFF))
    struct.pack_into('<I', out, t.store + 0x3C, dir_lid)
    return bytes(out)


def load_dir(path):
    dbs = []
    for fn in sorted(os.listdir(path)):
        if fn.lower().endswith(('.prc', '.pdb', '.pqa')):
            dbs.append(from_prc(open(os.path.join(path, fn), 'rb').read()))
    return dbs


def cmd_build(tpath, dpath, out, leave=()):
    t = Card(open(tpath, 'rb').read())
    dbs = [db for db in load_dir(dpath) if db.name.decode('latin-1') not in leave]
    first = [b'Boot', b'DAL', b'Palm OS Data', b'Boot_enUS']  # where the 755p's card has them
    rank = {db.name: i for i, db in enumerate(sorted(t.dbs, key=lambda db: db.lid))}
    order = sorted(dbs, key=lambda db: (db.name not in first, first.index(db.name) if db.name in first else 0,
                                        rank.get(db.name, 1 << 30), db.name))
    card = build(t, dbs, order)
    open(out, 'wb').write(card)
    print('%d databases, %d bytes, to %s' % (len(dbs), len(card), out))


def cmd_info(path):
    c = Card(open(path, 'rb').read())
    d = c.d
    print("base 0x%08x, size 0x%x, %d databases" % (c.base, u32(d, 0x6C), len(c.dbs)))
    for o in list(range(0x00, 0x100, 4)) + list(range(0x100, 0x200, 4)):
        v = u32(d, o)
        if c.base <= v < c.base + len(d):
            print('  hdr+0x%03x = 0x%08x -> %s' % (o, v, c.where(v)))
    br = u32(d, 0)
    if br >> 24 == 0xEA:
        tgt = c.base + 8 + ((br & 0xFFFFFF) << 2)
        print('  reset branch -> 0x%08x -> %s' % (tgt, c.where(tgt)))
    for db in c.dbs:
        print('%-32s %s/%s attr %04x %3d %s' % (db.name.decode('latin-1'), db.type.decode('latin-1'),
              db.creator.decode('latin-1'), db.attr, len(db.entries), 'rsrc' if db.is_rsrc else 'rec'))


def cmd_split(path, out):
    c = Card(open(path, 'rb').read())
    os.makedirs(out, exist_ok=True)
    for db in c.dbs:
        fn = db.name.decode('latin-1').replace('/', '_') + ('.prc' if db.is_rsrc else '.pdb')
        open(os.path.join(out, fn), 'wb').write(to_prc(db))
    print('%d databases to %s' % (len(c.dbs), out))


if __name__ == '__main__':
    a = sys.argv[1:]
    if a[:1] == ['info'] and len(a) == 2:
        cmd_info(a[1])
    elif a[:1] == ['split'] and len(a) == 3:
        cmd_split(a[1], a[2])
    elif a[:1] == ['build'] and len(a) >= 4 and len(a) % 2 == 0 and all(x == '--leave' for x in a[4::2]):
        cmd_build(a[1], a[2], a[3], a[5::2])
    else:
        print(__doc__)
        sys.exit(1)
