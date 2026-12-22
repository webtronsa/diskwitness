"""Why was a deleted file not found? Lists what is left of its record.

usage: refs-missing.py <volume.vhdx> <original file> <what came back or ->
Prints one line per copy of the record. Exit code 3: part of the contents is no
longer anywhere on the volume. Exit code 4: the contents are still there, but no
whole record of the file is, only traces in the log, which is not read."""
import mmap, struct, sys

f = open(sys.argv[1], "rb")
m = mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ)
u = lambda f, o: struct.unpack_from("<" + f, m, o)[0]
orig = open(sys.argv[2], "rb").read()
name = sys.argv[2].replace("\\", "/").split("/")[-1]
pieces = [orig[i:i + 4096] for i in range(0, len(orig), 4096)]
left = [m.find(p) for p in pieces]
print(f"  contents: {sum(a >= 0 for a in left)} of {len(left)} pieces still on the volume, first at {left[0]:#x}")
lost = min(left) < 0
unlisted = False
if sys.argv[3] != "-":
    back = open(sys.argv[3], "rb").read()
    print(f"  came back: {back[:48].hex()}, on the volume at {m.find(back[:4096]):#x}")
for name in [name]:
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
    unlisted |= whole == 0
sys.exit(3 if lost else 4 if unlisted else 0)
