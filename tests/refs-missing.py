"""Why was a deleted file not found? Lists what is left of its record.

usage: refs-missing.py <volume.vhdx> <name>...
Prints one line per copy of the record. Exit code 3: no record of at least one
of the files is left anywhere, so nothing could have found it."""
import mmap, struct, sys

f = open(sys.argv[1], "rb")
m = mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ)
u = lambda f, o: struct.unpack_from("<" + f, m, o)[0]
lost = False
for name in sys.argv[2:]:
    key, at, whole = b"\x30\0\1\0" + name.encode("utf-16le"), -1, 0
    n = 0
    while n < 40 and (at := m.find(key, at + 1)) >= 0:
        n += 1
        row = at - 16
        size, ko, kl, fl, vo, vl = struct.unpack_from("<IHHHHH", m, row)
        good = ko == 16 and kl == len(key) and vl >= 0xA8 and size >= vo + vl
        page = next((p for p in range(at & ~4095, (at & ~4095) - 65536, -4096) if m[p:p + 4] == b"MSB+"), None)
        text = "no page header before it"
        if page is not None:
            h = page + 0x50 + u("I", page + 0x50)
            rows = {h + (u("I", h + u("I", h + 0x10) + 4 * i) & 0xFFFF) for i in range(min(u("I", h + 0x14), 4000))}
            text = f"page at -{at - page:#x}, folder {u('Q', page + 0x48):#x}, clock {u('Q', page + 16)}, level {m[h + 12]}, listed {row in rows}"
        v = row + vo
        info = f"file size {u('Q', v + 0x58)}, created {u('Q', v + 0x28):x}" if good else f"not a whole record {(size, ko, kl, fl, vo, vl)}"
        whole += good
        print(f"  {name}: at {at:#x}: {text}; {info}")
    print(f"  {name}: {n} copies, {whole} whole")
    lost |= whole == 0
sys.exit(3 if lost else 0)
