#!/usr/bin/env bash
# Tapes written by other programs, read back and compared byte for byte.
#   tape-roundtrip.sh images <go-mtf> <openconnect> <sql.bak>
#       GNU tar, bsdtar, LTFS (its reference program), and Microsoft Tape
#       Format from the go-mtf project's writer and from SQL Server
#   tape-roundtrip.sh drive
#       the same through a tape drive simulated by mhvtl
set -Eeuo pipefail; export LC_ALL=C.UTF-8
trap 'echo "failed at line $LINENO: $BASH_COMMAND"' ERR
BIN=$(realpath "${BIN:-./target/debug/diskwitness}")
MODE=${1:-images}; GOMTF=$(realpath "${2:-.}"); OPENCONNECT=$(realpath "${3:-.}"); SQL=$(realpath "${4:-.}")
W=$(mktemp -d); cd "$W"; fail=0
trap 'sudo umount "$W/mnt" 2>/dev/null || true; sudo rm -rf "$W"' EXIT
ok()  { echo "PASS $1"; }
bad() { echo "FAIL $1"; fail=1; tail -15 "$W/log" 2>/dev/null || true; }

# --- files to back up
mkdir -p src/docs/deep "src/a folder/$(printf 'd%.0s' {1..90})"
head -c 3000000 /dev/urandom > src/docs/big.bin; echo hello > src/hello.txt; : > src/empty
head -c 512 /dev/urandom > src/docs/exactly512; head -c 70001 /dev/urandom > "src/docs/deep/odd size.dat"
yes "the same line again" | head -c 200000 > src/docs/text.txt || true
head -c 5000 /dev/urandom > "src/a folder/$(printf 'd%.0s' {1..90})/$(printf 'n%.0s' {1..120}).txt"
cp -r src plain; rm -r "plain/a folder"
echo grüße > "src/docs/Übung – été.txt"; ln src/docs/exactly512 src/docs/linked; ln -s /etc/passwd src/way-out

same() { # folder of originals, recovered folder, label
  local n=0 f
  while IFS= read -r -d '' f; do
    cmp -s "$1/$f" "$2/$f" || { bad "$3: $f differs"; return 0; }
    n=$((n + 1))
  done < <(cd "$1" && find . -type f -print0)
  if [ "$n" -gt 0 ] && [ -z "$(find "$2" -type l)" ]; then ok "$3 ($n files)"; else bad "$3: nothing compared, or a link was made"; fi
}
get() { rm -rf out; "$BIN" tape extract "$@" --out out > log 2>&1; }

cat > tap.py <<'P'
"""tap.py make OUT BLOCK FILE...   each file becomes a tape file
   tap.py ltfs DIR OUT              the LTFS file backend's folder, one image per partition
   tap.py lose IN OUT N...          make these blocks unreadable
   tap.py index IN OUT              spoil the last LTFS index
   tap.py noise IN OUT SEED         damage the image file at random"""
import os, random, re, struct, sys
def rec(d, bad=0):
    n = struct.pack('<I', len(d) | bad); return n + d + b'\0' * (len(d) % 2) + n
def load(p):
    b = open(p, 'rb').read(); at = 0; out = []
    while at + 4 <= len(b):
        n = struct.unpack_from('<I', b, at)[0]; at += 4
        if n == 0xffffffff: break
        if n == 0: out.append(None); continue
        n &= 0xfffffff; out.append(b[at:at + n]); at += n + n % 2 + 4
    return out
def save(p, blocks):
    with open(p, 'wb') as f:
        for b in blocks: f.write(b'\0' * 4 if b is None else b if isinstance(b, bytearray) else rec(b))
a = sys.argv
if a[1] == 'make':
    out = []
    for p in a[4:]:
        d = open(p, 'rb').read(); n = int(a[3]); out += [d[i:i + n] for i in range(0, len(d), n)] + [None]
    save(a[2], out + [None])
elif a[1] == 'ltfs':
    for part in '01':
        files = {}
        for n in os.listdir(a[2]):
            m = re.fullmatch(part + r'_(\d+)_([RF])', n)
            if m: files[int(m[1])] = None if m[2] == 'F' else open(os.path.join(a[2], n), 'rb').read()
        assert sorted(files) == list(range(len(files))), 'gap in the tape'
        save(a[3] + ('.tap' if part == '0' else '.p1.tap'), [files[i] for i in range(len(files))])
elif a[1] == 'lose':
    b = load(a[2])
    for n in a[4:]: b[int(n)] = bytearray(struct.pack('<II', 1 << 31, 1 << 31))
    save(a[3], b)
elif a[1] == 'index':
    b = load(a[2]); i = max(i for i, d in enumerate(b) if d and b'<ltfsindex' in d[:4096])
    b[i] = b[i][:len(b[i]) // 2] + b'\0' * (len(b[i]) - len(b[i]) // 2); save(a[3], b)
elif a[1] == 'noise':
    b = bytearray(open(a[2], 'rb').read()); r = random.Random(int(a[4]))
    for _ in range(r.randint(1, 40)):
        i = r.randrange(len(b)); n = r.choice([1, 4, 600]); b[i:i + n] = r.randbytes(len(b[i:i + n]))
    if r.random() < .3: del b[r.randrange(len(b)):]
    open(a[3], 'wb').write(b)
P

noise() { # image, label: whatever the damage, no crash and no endless run
  local i r
  for i in $(seq 1 40); do
    python3 tap.py noise "$1" noisy.tap "$i"; rm -rf out; r=0
    timeout 60 "$BIN" tape extract noisy.tap --older --out out > log 2>&1 || r=$?
    [ "$r" -le 1 ] || { bad "$2: random damage $i ended with $r"; return 0; }
  done
  ok "$2: 40 kinds of random damage"
}

test_tar() {
  local f v
  for f in ustar gnu oldgnu pax v7; do
    v=src; [ $f = v7 ] && v=plain
    [ $f = ustar ] && { rm -rf short; cp -r src short; rm "short/a folder"/*/*; v=short; }
    tar --format=$f -b 20 -C $v -cf a.tar . 2>/dev/null; python3 tap.py make a.tap 10240 a.tar
    get a.tap && same $v out "GNU tar $f, .tap" || bad "GNU tar $f, .tap"
    get a.tar && same $v out "GNU tar $f, plain file" || bad "GNU tar $f, plain file"
  done
  for f in ustar pax gnutar; do
    v=src; [ $f = ustar ] && v=short
    bsdtar --format $f -C $v -cf b.tar .; python3 tap.py make b.tap 65536 b.tar
    get b.tap && same $v out "bsdtar $f" || bad "bsdtar $f"
  done
  "$BIN" tape list b.tap > log; grep -q 'way-out -> /etc/passwd' log && ok "links are listed" || bad "links are listed"
  mtime=$(stat -c %Y src/hello.txt); [ "$(stat -c %Y out/hello.txt)" = "$mtime" ] && ok "dates kept" || bad "dates kept"

  # Sparse files, every way GNU tar has of storing them.
  mkdir sp; truncate -s 30M sp/holes; for i in 0 7 19; do head -c 9000 /dev/urandom | dd of=sp/holes bs=1M seek=$i conv=notrunc status=none; done
  truncate -s 5M sp/all-hole; cp sp/holes sp/ends; head -c 100 /dev/urandom >> sp/ends
  for f in gnu "pax --sparse-version=0.0" "pax --sparse-version=0.1" "pax --sparse-version=1.0"; do
    tar --sparse --format=$f -C sp -cf s.tar .
    [ "$(stat -c %s s.tar)" -lt 9000000 ] || bad "sparse test file is not sparse"
    get s.tar && same sp out "sparse $f" || bad "sparse $f"
  done

  # An archive over several tapes.
  for f in gnu pax; do
    rm -f v?; tar --format=$f -M -L 900 -C src -cf "$W/v1" -f "$W/v2" -f "$W/v3" -f "$W/v4" -f "$W/v5" -f "$W/v6" . </dev/null
    set --; for v in v?; do python3 tap.py make $v.tap 10240 $v; set -- "$@" $v.tap; done
    echo "$# tapes"; [ $# -ge 4 ] || bad "$f: too few tapes for this test"
    get "$@" && same src out "$f archive over $# tapes" || bad "$f archive over $# tapes"
    get v1.tap; grep -q "the end is missing" log && ok "$f: the cut file is reported" || bad "$f: the cut file is reported"
  done

  # Two backups on one tape, then an unreadable block.
  tar -b 20 -C src -cf one.tar .; tar -b 20 -C plain -cf two.tar .; python3 tap.py make two.tap 10240 one.tar two.tar
  get two.tap && same src out "first of two archives" && same plain "out/archive 2" "second of two archives" || bad "two archives"
  at=$(python3 - <<'P'
import tarfile
b = [m for m in tarfile.open('one.tar') if m.name.endswith('big.bin')][0]
print(b.offset_data // 10240 + 5)
P
  )
  python3 tap.py lose two.tap lost.tap "$at"; get lost.tap || true
  grep -q "docs/big.bin.*damaged" log && ok "damaged file is reported" || bad "damaged file is reported"
  cmp -l src/docs/big.bin out/docs/big.bin > diffs || true
  python3 - <<'P' && ok "only the lost block is missing" || bad "only the lost block is missing"
at = [int(l.split()[0]) for l in open('diffs')]
assert at and at[-1] - at[0] < 10240, 'more than one block differs'
P
  rm src/docs/big.bin; same src out "all other files around a lost block"; cp plain/docs/big.bin src/docs/

  # Names that try to leave the folder.
  python3 - <<'P'
import io, tarfile
t = tarfile.open('evil.tar', 'w')
def add(name, kind=tarfile.REGTYPE, link=''):
    i = tarfile.TarInfo(name); i.type = kind; i.linkname = link; d = b'evil'
    i.size = len(d) if kind == tarfile.REGTYPE else 0; t.addfile(i, io.BytesIO(d))
add('../../../evil-up'); add('/tmp/evil-absolute'); add('x', tarfile.SYMTYPE, '/tmp'); add('x/evil-link')
add('h', tarfile.LNKTYPE, '/etc/passwd'); add('a/../../evil-in'); add('..')
P
  mkdir -p in/side/out; ln -s /tmp in/side/out/tmp
  around() { find . -path ./in/side/out -prune -o -type f ! -name log -exec sha256sum {} +; find . -path ./in/side/out -prune -o -print; }
  : > log; around | sort > "$W.before"
  "$BIN" tape extract evil.tar --out in/side/out > log 2>&1 || true
  around | sort > "$W.after"
  diff "$W.before" "$W.after" && ok "nothing around the folder changed" || bad "nothing around the folder changed"
  rm -f "$W.before" "$W.after"
  outside=$(sudo find / -xdev -name 'evil-*' -not -path '*/in/side/out/*' 2>/dev/null | wc -l)
  [ "$outside" = 0 ] && [ "$(grep -rlx evil in/side/out | wc -l)" = 5 ] && ok "nothing outside the folder" || bad "nothing outside the folder"

  # Copy of an image, with what could not be read.
  "$BIN" tape image lost.tap copy.tap > log; cmp <(head -c -4 copy.tap) lost.tap && grep -q "unreadable: block $at" log && ok "image keeps unreadable blocks" || bad "image keeps unreadable blocks"
  tar -b 20 -C "src/docs/deep" -cf n.tar . ; python3 tap.py make n.tap 10240 n.tar; noise n.tap tar
  # Something else on the tape is kept as it is.
  tar -C plain -czf z.tgz .; python3 tap.py make z.tap 32768 z.tgz; get z.tap; cmp "out/tape file 1.bin" z.tgz && ok "unknown contents kept" || bad "unknown contents kept"
}

test_mtf() {
  # LZS as other programs write it.
  mkdir lzs; cp "$OPENCONNECT/lzs.c" lzs/; : > lzs/config.h
  echo 'struct oc_packed_uint16_t { unsigned short d; } __attribute__((packed));' > lzs/openconnect-internal.h
  cat > lzs/main.c <<'C'
#include <stdio.h>
#include <stdlib.h>
int lzs_compress(unsigned char *, int, const unsigned char *, int);
int main(void) { /* frames: size, packed size, data */
  static unsigned char in[32768], out[80000]; int n, k;
  while ((n = fread(in, 1, sizeof in, stdin)) > 0) {
    k = lzs_compress(out, sizeof out, in, n); if (k < 0) return 1;
    if (k >= n) { k = n; fwrite(&n, 4, 1, stdout); fwrite(&k, 4, 1, stdout); fwrite(in, 1, n, stdout); }
    else { fwrite(&n, 4, 1, stdout); fwrite(&k, 4, 1, stdout); fwrite(out, 1, k, stdout); }
  }
  return 0; }
C
  gcc -O1 -fno-strict-aliasing -Ilzs -o pack lzs/lzs.c lzs/main.c
  cp -r "$GOMTF" gomtf; rm -rf packed; cp -r plain packed
  (cd packed && find . -type f > ../names && while read -r f; do ../pack < "$f" > ../t && mv ../t "$f"; done < ../names)
  cat > gomtf/diskwitness_test.go <<'G'
package mtf

import (
	"bytes"
	"encoding/binary"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// Backs up a folder with the block writers of this package's own tests.
func write(t *testing.T, src, dest string, packed bool) {
	var out bytes.Buffer
	out.Write(buildTape())
	out.Write(buildSSET())
	out.Write(buildVOLB("C:"))
	dir, file := uint32(0), uint32(0)
	filepath.Walk(src, func(p string, i os.FileInfo, err error) error {
		if err != nil {
			t.Fatal(err)
		}
		if !i.IsDir() {
			return nil
		}
		dir++
		rel, _ := filepath.Rel(src, p)
		if rel == "." {
			rel = ""
		}
		out.Write(buildDIRB(dir, strings.ReplaceAll(rel, "/", "\x00"), i.ModTime()))
		all, _ := os.ReadDir(p)
		for _, e := range all {
			if e.IsDir() {
				continue
			}
			file++
			d, err := os.ReadFile(filepath.Join(p, e.Name()))
			if err != nil {
				t.Fatal(err)
			}
			if packed {
				d = frames(d)
			}
			b := buildFILE(file, dir, e.Name(), i.ModTime(), d)
			if packed {
				at := int(binary.LittleEndian.Uint16(b[8:]))
				b[at+stMediaAttrOff] |= byte(StreamMediaCompressed)
				putU16(b, at+stCompressOff, int(AlgLZS221))
				setStreamChecksum(b[at:])
			}
			out.Write(b)
		}
		return nil
	})
	out.Write(buildESET())
	if err := os.WriteFile(dest, out.Bytes(), 0o644); err != nil {
		t.Fatal(err)
	}
}

func frames(d []byte) []byte {
	var out bytes.Buffer
	for n := byte(1); len(d) > 0; n++ {
		size := binary.LittleEndian.Uint32(d[4:])
		h := make([]byte, 24)
		copy(h, "FH")
		copy(h[12:20], d[:8])
		h[20] = n
		binary.LittleEndian.PutUint16(h[22:], wordXORChecksum(h[:22]))
		out.Write(h)
		out.Write(d[8 : 8+size])
		d = d[8+size:]
	}
	return out.Bytes()
}

func TestWrite(t *testing.T) {
	w := os.Getenv("DW")
	write(t, w+"/plain", w+"/plain.bkf", false)
	write(t, w+"/packed", w+"/packed.bkf", true)
}
G
  (cd gomtf && DW="$W" go test -count=1 -run '^TestWrite$' .)
  for f in plain packed; do
    get $f.bkf && same plain "out/set 1/C" "MTF $f" || bad "MTF $f"
    ! grep -q damage log || bad "MTF $f: damage reported"
  done
  [ "$(stat -c %s packed.bkf)" -lt "$(stat -c %s plain.bkf)" ] || bad "the packed backup is not smaller"
  python3 tap.py make m.tap 16384 plain.bkf; get m.tap && same plain "out/set 1/C" "MTF, .tap" || bad "MTF, .tap"

  # Spoil the block of one file: the others must still be there.
  python3 - <<'P'
b = bytearray(open('plain.bkf', 'rb').read()); i = b.index(b'exactly512\0'); i = b.rindex(b'FILE', 0, i); b[i:i + 40] = b'\xee' * 40
open('hurt.bkf', 'wb').write(b)
P
  get hurt.bkf || true; rm -rf rest; cp -r plain rest; rm rest/docs/exactly512
  same rest "out/set 1/C" "MTF: files around a spoiled one"; grep -q "MTF: damage" log && ok "MTF damage is reported" || bad "MTF damage is reported"
  head -c 400000 packed.bkf > small.bkf; noise small.bkf MTF

  # Written by Microsoft SQL Server: every block and stream must be followed to the end.
  "$BIN" tape list "$SQL" > log; cat log
  grep -q "written by Microsoft SQL Server" log && grep -q "backup set 1" log && grep -q "this is an SQL Server backup" log && ! grep -q -i "damage" log && ok "SQL Server backup" || bad "SQL Server backup"
}

ltfs_fill() { # what mounts it: three sessions, so that three indexes are left
  local mount=$1
  mkdir -p mnt
  $mount; sudo cp -r src/. mnt/; sudo rm mnt/way-out mnt/docs/linked; ltfs_out
  $mount; sudo rm mnt/docs/text.txt; echo "second version" | sudo tee mnt/hello.txt >/dev/null; ltfs_out
  $mount; echo "last" | sudo tee "mnt/a & b <c>.txt" >/dev/null; ltfs_out
  rm -rf now; cp -r src now; rm now/way-out now/docs/linked now/docs/text.txt; echo "second version" > now/hello.txt; echo last > "now/a & b <c>.txt"
}
ltfs_out() { sudo umount mnt; for _ in $(seq 60); do pgrep -x ltfs >/dev/null || return 0; sleep 1; done; echo "ltfs is still running"; return 1; }
ltfs_check() { # label, tape…
  local l=$1; shift
  get "$@" && same now out "$l" || bad "$l"; tail -8 log
  get "$@" --older && cmp "out/deleted and older/docs/text.txt" src/docs/text.txt && cmp "out/deleted and older/hello.txt" src/hello.txt && ok "$l: deleted file and older version" || bad "$l: deleted file and older version"
}
mount_file() { sudo ltfs -o tape_backend=file -o devname="$W/cart" mnt > mount.log 2>&1 || { tail -30 mount.log; return 1; }; }

test_ltfs() {
  mkdir cart; sudo mkltfs -e file -d "$W/cart" -s DWTAPE -n "Test tape" > mk.log 2>&1 || { tail -30 mk.log; bad "making an LTFS tape"; return 0; }
  ltfs_fill mount_file; sudo chown -R "$(id -u)" cart; chmod -R u+rwX cart; python3 tap.py ltfs cart l; ls -l l.*
  ltfs_check "LTFS" l.tap
  mv l.p1.tap other.tap; get other.tap l.tap && same now out "LTFS, partitions in the other order" || bad "LTFS, partitions in the other order"
  get l.tap || true; grep -q "partition that is missing\|LTFS" log && ok "LTFS with one partition ends well" || bad "LTFS with one partition"
  # The newest index is spoiled on both partitions: the one before is used.
  python3 tap.py index l.tap h.tap; python3 tap.py index other.tap h.p1.tap; get h.tap || true
  rm -rf prev; cp -r now prev; rm "prev/a & b <c>.txt"
  same prev out "LTFS with a spoiled index"; grep -q "damaged" log && ok "spoiled index is reported" || bad "spoiled index is reported"
  noise other.tap LTFS
}

test_drive() {
  local d=$1 sg=$2
  sudo chmod a+rw "$d"
  mt -f "$d" rewind; tar -b 128 -C src -cf "$d" .; tar -b 20 -C plain -cf "$d" .; mt -f "$d" rewind
  get "$d" && same src out "drive: first archive" && same plain "out/archive 2" "drive: second archive" || bad "drive: archives"
  rm -f t.tap*; "$BIN" tape image "$d" t.tap > log && get t.tap && same src out "drive: image" || bad "drive: image"
  tar -b 128 -C src -cf x.tar .; tar -b 20 -C plain -cf y.tar .
  python3 - "$d" <<'P' && ok "drive: every block and mark is in the image" || bad "drive: every block and mark is in the image"
import struct
b = open('t.tap', 'rb').read(); at = 0; files = [[]]
while True:
    n = struct.unpack_from('<I', b, at)[0]; at += 4
    if n == 0xffffffff: break
    if n == 0: files.append([]); continue
    files[-1].append(b[at:at + n]); at += n + 4
print([(len(f), {len(r) for r in f}) for f in files])
assert {len(r) for r in files[0]} == {65536} and {len(r) for r in files[1]} == {10240}
assert b''.join(files[0]) == open('x.tar', 'rb').read() and b''.join(files[1]) == open('y.tar', 'rb').read()
P
  if ! command -v mkltfs >/dev/null; then echo "::warning::LTFS on the simulated drive was NOT tested"; return 0; fi
  mt -f "$d" rewind
  if ! sudo mkltfs -e sg -d "$sg" -s DWTAPE -f > mk.log 2>&1; then
    tail -30 mk.log; echo "::warning::LTFS on the simulated drive was NOT tested: mkltfs does not accept it"; return 0
  fi
  mount_sg() { sudo ltfs -o tape_backend=sg -o devname="$sg" mnt > mount.log 2>&1 || { tail -30 mount.log; return 1; }; }
  ltfs_fill mount_sg
  # Using partitions needs a driver option that only the administrator may set.
  BINS=$BIN; printf '#!/bin/sh\nexec sudo %s "$@"\n' "$BINS" > asroot; chmod +x asroot; BIN=$W/asroot
  get() { sudo rm -rf out; "$BIN" tape extract "$@" --out out > log 2>&1 || return 1; sudo chown -R "$(id -u)" out; }
  ltfs_check "LTFS on the drive" "$d"
  "$BIN" tape image "$d" lt.tap > log && ls -l lt.* && ltfs_check "LTFS, image of the drive" lt.tap || bad "LTFS, image of the drive"
}

if [ "$MODE" = images ]; then
  test_tar; test_mtf; test_ltfs
else
  # The first drive of the simulated library, with a tape in it.
  sudo modprobe st || true
  st=$(lsscsi -g | awk '$2 == "tape" {print $(NF-1), $NF; exit}'); changer=$(lsscsi -g | awk '$2 == "mediumx" {print $NF; exit}')
  lsscsi -g
  if [ -z "$st" ] || [ -z "$changer" ]; then echo "::warning::tape drives were NOT tested: this computer cannot simulate one"; exit 0; fi
  sudo mtx -f "$changer" status | head -20
  slot=$(sudo mtx -f "$changer" status | sed -n 's/.*Storage Element \([0-9]*\):Full.*L[5-9].*/\1/p' | head -1)
  drive=${st%% *}; sudo mtx -f "$changer" load "${slot:-1}" 0; sleep 5
  sudo mt -f "${drive/st/nst}" status
  test_drive "${drive/st/nst}" "${st##* }"
fi
exit $fail
