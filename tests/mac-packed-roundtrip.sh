#!/usr/bin/env bash
# macOS only. Files compressed by macOS (HFS+ and APFS) and encrypted APFS
# volumes (FileVault), made with Apple's own tools. Live and deleted files must
# come back byte for byte. The passwords below protect test files only.
# Needs afsctool for LZVN and LZFSE files.
set -euo pipefail
BIN=$(cd "$(dirname "${BIN:-./target/debug/diskwitness}")" && pwd)/diskwitness
W=$(mktemp -d); DEV=; fail=0
detach() { for _ in $(seq 20); do hdiutil detach "$DEV" >/dev/null 2>&1 && { DEV=; return; }; sleep 2; done; diskutil unmountDisk force "$DEV" || true; for _ in $(seq 10); do hdiutil detach "$DEV" -force && { DEV=; return; }; sleep 6; done; echo "FAIL: macOS does not let go of $DEV"; return 1; }
trap '[ -n "$DEV" ] && hdiutil detach "$DEV" -force >/dev/null 2>&1 || true; rm -rf "$W"' EXIT
attach() { DEV=$(hdiutil attach -nomount -imagekey diskimage-class=CRawDiskImage "$1" | awk 'NR==1 {print $1}'); }
ok()  { echo "PASS $1"; }
bad() { echo "FAIL $1"; fail=1; }
node() { diskutil info "$1" | awk '/Device Node/ {print $3}'; }
# File event logs written on unmount could land on the space just freed.
quiet() { mdutil -i off "$1" >/dev/null 2>&1 || true; mkdir -p "$1/.fseventsd"; touch "$1/.fseventsd/no_log"; }
sum() { shasum -a 256 < "$1"; }
keep() { if [ -n "${KEEP:-}" ]; then mkdir -p "$KEEP"; gzip -1 -c "$1" > "$KEEP/$2.img.gz"; fi; }

# How macOS stored a file: the method number in its hidden attribute.
cat > "$W/method.py" <<'PY'
import ctypes, struct, sys
c = ctypes.CDLL(None, use_errno=True)
for p in sys.argv[1:]:
    b = ctypes.create_string_buffer(70000)
    c.getxattr.restype = ctypes.c_ssize_t
    n = c.getxattr(p.encode(), b"com.apple.decmpfs", b, ctypes.c_size_t(70000), 0, 0x20)
    print(struct.unpack("<I", b.raw[4:8])[0] if n >= 16 else "none")
PY
# Store a file uncompressed, but the way compressed files are stored.
cat > "$W/raw.py" <<'PY'
import ctypes, os, struct, sys
src, dst, method = sys.argv[1], sys.argv[2], int(sys.argv[3])
data = open(src, "rb").read()
c = ctypes.CDLL(None, use_errno=True)
def put(name, value):
    if c.setxattr(dst.encode(), name, value, ctypes.c_size_t(len(value)), 0, 0x20):
        sys.exit("setxattr: " + os.strerror(ctypes.get_errno()))
open(dst, "wb").close()
head = b"fpmc" + struct.pack("<IQ", method, len(data))
if method == 10:
    parts = [b"\xcc" + data[i:i + 65536] for i in range(0, len(data), 65536)]
    at, table = 4 * (len(parts) + 1), []
    for p in parts + [b""]:
        table.append(at); at += len(p)
    put(b"com.apple.ResourceFork", struct.pack("<%dI" % len(table), *table) + b"".join(parts))
    put(b"com.apple.decmpfs", head)
else:
    put(b"com.apple.decmpfs", head + (b"\xcc" if method == 9 else b"") + data)
os.chflags(dst, 0x20)
PY

# Files of the sizes and kinds that take different paths.
S="$W/src"; mkdir "$S"
text() { python3 -c "import random,sys; r=random.Random($2); w=[str(r.random()) for _ in range(400)]; s=''; 
while len(s)<$1: s+=r.choice(w)+' '
sys.stdout.write(s[:$1])"; }
text 900 1 > "$S/small.txt"
text 65536 2 > "$S/exact.txt"
text 65537 3 > "$S/onemore.txt"
text 1500000 4 > "$S/large.txt"
head -c 30000 /dev/zero > "$S/zeros.bin"
head -c 200000 /dev/urandom > "$S/noise.bin"
{ text 200000 5; head -c 150000 /dev/urandom; text 90000 6; } > "$S/mixed.bin"

# Put compressed copies of every file in $1/Packed, named method-kind-file.
fill() {
  local m=$1 k t f n; mkdir -p "$m/Packed"
  for k in live gone; do

    for f in "$S"/*; do
      n=$(basename "$f")
      ditto --hfsCompression "$f" "$m/Packed/ditto-$k-$n"
      for t in ZLIB LZVN LZFSE; do
        cp "$f" "$m/Packed/$t-$k-$n"
        afsctool -c -T $t "$m/Packed/$t-$k-$n" >/dev/null 2>&1 || echo "  afsctool: $t did not compress $n"
      done
    done
    for t in 1 9 10; do
      f=small.txt; [ $t != 10 ] || f=large.txt
      if ! python3 "$W/raw.py" "$S/$f" "$m/Packed/raw$t-$k-$f" $t || ! cmp -s "$S/$f" "$m/Packed/raw$t-$k-$f"; then
        echo "  macOS itself does not read method $t here; left out"; rm -f "$m/Packed/raw$t-$k-$f"
      fi
    done
  done
  sync
  # Every file must be what macOS says it is before it is a fair test.
  for f in "$m"/Packed/*; do n=${f##*-}; cmp -s "$S/$n" "$f" || { echo "  macOS reads $f differently"; rm -f "$f"; }; done
  (cd "$m/Packed" && ls) > "$W/names"
  echo "methods used:"; (cd "$m/Packed" && python3 "$W/method.py" *) | sort -n | uniq -c
  (cd "$m/Packed" && python3 "$W/method.py" *) | sort -u > "$W/methods"
}
# Compare everything recovered into $1 with the originals: names in $2.
check() { # folder, list, label
  local miss=0 n total=0 got
  while read -r n; do
    total=$((total + 1)); got=$(find "$1" -type f -name "$n" | head -1)
    if [ -z "$got" ]; then echo "  missing: $n"; miss=$((miss + 1)); elif ! cmp -s "$got" "$S/${n##*-}"; then echo "  differs: $n"; miss=$((miss + 1)); fi
  done < "$2"
  if [ $miss = 0 ] && [ $total -gt 0 ]; then ok "$3 ($total files)"; else bad "$3: $miss of $total"; fi
}

for fs in JHFS+ APFS; do
  img="$W/disk.img"; rm -f "$img"; mkfile -n 250m "$img"; attach "$img"
  name="PK${fs%+}"; m="/Volumes/$name"
  diskutil eraseDisk "$fs" "$name" GPT "$DEV" >/dev/null
  quiet "$m"; part=$(node "$m"); diskutil unmount "$m" >/dev/null; diskutil mount "$part" >/dev/null
  echo "== $fs"; fill "$m"
  for t in 3 4 7 8 11 12; do grep -qx $t "$W/methods" || bad "$fs: no test file uses method $t"; done
  sync; sleep 2; rm -f "$m"/Packed/*-gone-*; sync; sleep 2; detach; keep "$img" "$name"
  before=$(sum "$img")
  "$BIN" undelete "$img" --all --out "$W/out" > "$W/list" 2> "$W/err" || true
  grep Packed "$W/list" | grep -v "excellent" | head -20 || true; grep failed "$W/err" | head || true
  grep -e -live- "$W/names" > "$W/live"; grep -e -gone- "$W/names" > "$W/gone"
  check "$W/out" "$W/live" "$fs: live compressed files"
  check "$W/out" "$W/gone" "$fs: deleted compressed files"
  if grep Packed "$W/list" | grep -e -gone- | grep -q "(live)"; then bad "$fs: deleted file listed as live"; fi
  [ "$before" = "$(sum "$img")" ] && ok "$fs: disk image unchanged" || bad "$fs: disk image changed"

  # Damage one piece of one file: the rest of that file must still come back.
  f=ZLIB-live-large.txt; f=$(grep -m1 -e "^LZFSE-live-large" "$W/live" || echo $f)
  at=$(python3 -c "import json,sys; print(next(i['source_offset'] for i in json.load(open(sys.argv[1]))['items'] if i['output_path'].endswith(sys.argv[2])))" "$W/out/diskwitness-report.json" "$f")
  cp "$img" "$W/hurt.img"; head -c 3000 /dev/urandom | dd of="$W/hurt.img" bs=1 seek=$((at + 100000)) conv=notrunc 2>/dev/null
  "$BIN" undelete "$W/hurt.img" --all --filter "$f" --out "$W/hurt" > "$W/log" 2>&1 || true
  if grep -q "compressed pieces are damaged" "$W/log" && python3 -c "
import sys; a,b=(open(p,'rb').read() for p in sys.argv[1:])
n=sum(a[i:i+65536]!=b[i:i+65536] for i in range(0,len(a),65536)); print('  pieces lost:',n); sys.exit(not (len(a)==len(b) and 1<=n<=3))" "$S/large.txt" "$(find "$W/hurt" -name "$f" | head -1)"; then ok "$fs: damaged piece reported, the rest recovered"; else bad "$fs: damaged piece"; tail -5 "$W/log"; fi
  # Damage all over: an error is fine, a crash or a hang is not.
  for seed in 1 2 3 4; do
    python3 -c "
import random,sys; r=random.Random($seed); f=open(sys.argv[2],'r+b'); s=open(sys.argv[1],'rb').read()
used=[i for i in range(40,len(s)//4096-40) if s[i*4096:i*4096+4096]!=bytes(4096)]
f.write(s)
for i in r.sample(used,min(len(used)//8,400)): f.seek(i*4096+r.randrange(4000)); f.write(bytes(r.randrange(256) for _ in range(r.choice([1,8,90]))))" "$img" "$W/hurt.img"
    rm -rf "$W/hurt"; code=0; perl -e 'alarm 240; exec @ARGV' "$BIN" undelete "$W/hurt.img" --all --out "$W/hurt" > "$W/log" 2>&1 || code=$?
    if [ $code -gt 1 ] || grep -q panicked "$W/log"; then bad "$fs: damaged disk $seed (exit $code)"; tail -5 "$W/log"; fi
  done
  ok "$fs: damaged disks read to the end"
  rm -rf "$W/out" "$W/hurt"
done

echo "== FileVault"
P1='Test horse 7é'; P2='another-one'; RK='ABCD-EFGH-JKLM-NPQR-STUV-WXYZ'
printf '%s\n' "$P1" > "$W/p1"; printf '%s\n' "$P2" > "$W/p2"; echo 'Test horse 8' > "$W/wrong"
img="$W/vault.img"; mkfile -n 2500m "$img"; attach "$img"
diskutil eraseDisk APFS FVPlain GPT "$DEV" >/dev/null
c=$(node /Volumes/FVPlain | sed 's/s[0-9]*$//')
diskutil apfs addVolume "$c" APFS FVOne -passphrase "$P1" >/dev/null
diskutil apfs addVolume "$c" APFS FVTwo -passphrase "$P2" >/dev/null
for v in FVPlain FVOne FVTwo; do quiet "/Volumes/$v"; done
for v in "FVOne:$P1" "FVTwo:$P2"; do
  part=$(node "/Volumes/${v%%:*}"); diskutil unmount "$part" >/dev/null
  diskutil apfs unlockVolume "$part" -passphrase "${v#*:}" >/dev/null
done
part=$(node /Volumes/FVPlain); diskutil unmount "$part" >/dev/null; diskutil mount "$part" >/dev/null
fill /Volumes/FVOne; cp "$W/names" "$W/one"
for v in FVPlain FVOne FVTwo; do
  mkdir -p "/Volumes/$v/Docs/Old"
  for k in live gone; do
    for f in large.txt noise.bin small.txt; do cp "$S/$f" "/Volumes/$v/Docs/Old/$v-$k-$f"; echo "$v-$k-$f"; done
  done > "$W/$v"
done
# A clone shares its blocks; a rewritten part gets new ones.
cp "$S/large.txt" /Volumes/FVOne/Docs/base.txt; cp -c /Volumes/FVOne/Docs/base.txt /Volumes/FVOne/Docs/clone.txt
printf 'CHANGED' | dd of=/Volumes/FVOne/Docs/clone.txt bs=1 seek=700000 conv=notrunc 2>/dev/null
cp /Volumes/FVOne/Docs/clone.txt "$W/clone.txt"
sync; sleep 2
rm -rf /Volumes/FVOne/Packed/*-gone-* /Volumes/FV*/Docs/Old/*-gone-*
sync; sleep 2; diskutil apfs list "$c" | grep -e "Volume disk" -e FileVault; detach; keep "$img" vault

before=$(sum "$img")
"$BIN" bitlocker "$img" | tee "$W/log"
grep -q "FileVault volume" "$W/log" && grep -q "unlocks with: password" "$W/log" && ok "encrypted volumes listed" || bad "encrypted volumes listed"
"$BIN" undelete "$img" --all --out "$W/none" > "$W/log" 2>&1 || true
grep -v FVPlain- "$W/log" | grep -q "large" && bad "locked volumes show names" || ok "locked volumes show nothing"
check "$W/none" "$W/FVPlain" "plain volume beside locked ones"
if "$BIN" --unlock "$W/wrong" bitlocker "$img" > "$W/log" 2>&1; then bad "wrong password accepted"; else grep -q "wrong password" "$W/log" && ok "wrong password refused" || { bad "wrong password message"; tail -3 "$W/log"; }; fi
"$BIN" --unlock "$W/p1" bitlocker "$img" | grep -q "the key fits" && ok "right password fits" || bad "right password fits"
"$BIN" --unlock "$W/p1" undelete "$img" --all --out "$W/v1" > "$W/list" 2> "$W/err" || true
grep "volume @" "$W/list"; grep failed "$W/err" | head || true
grep -e "FVOne-\|Packed" "$W/list" | grep -v excellent | head || true
check "$W/v1" "$W/FVOne" "first volume, live and deleted files"
check "$W/v1" "$W/one" "first volume, compressed files, live and deleted"
check "$W/v1" "$W/FVPlain" "plain volume beside an unlocked one"
cmp -s "$(find "$W/v1" -name clone.txt | head -1)" "$W/clone.txt" && ok "changed clone" || bad "changed clone"
find "$W/v1" -name 'FVTwo-*' | grep -q . && bad "other volume stays locked" || ok "other volume stays locked"
"$BIN" --unlock "$W/p2" undelete "$img" --all --out "$W/v2" > "$W/list" 2> "$W/err" || true
check "$W/v2" "$W/FVTwo" "second volume, live and deleted files"
check "$W/v2" "$W/FVPlain" "plain volume beside the second one"
[ "$before" = "$(sum "$img")" ] && ok "encrypted disk image unchanged" || bad "encrypted disk image changed"

# Damage: the list of keys, then blocks all over.
at=$("$BIN" bitlocker "$img" | sed -n 's/.*volume at byte \([0-9]*\).*/\1/p' | head -1)
cp "$img" "$W/hurt.img"
python3 - "$W/hurt.img" "$at" <<'PY'
import struct, sys
f = open(sys.argv[1], "r+b"); at = int(sys.argv[2])
f.seek(at + 1296); bag = struct.unpack("<Q", f.read(8))[0] * 4096 + at
f.seek(bag + 100); f.write(bytes(100))
PY
if "$BIN" --unlock "$W/p1" bitlocker "$W/hurt.img" > "$W/log" 2>&1; then bad "damaged key list accepted"; else grep -q "list of keys" "$W/log" && ok "damaged key list explained" || bad "damaged key list"; fi
tail -2 "$W/log"
for seed in 1 2 3; do
  cp "$img" "$W/hurt.img"
  python3 -c "
import mmap,random,sys; r=random.Random($seed); f=open(sys.argv[1],'r+b'); s=mmap.mmap(f.fileno(),0); no=bytes(4096)
used=[i for i in range(40,len(s)//4096-40) if s[i*4096:i*4096+4096]!=no]
for i in r.sample(used,len(used)//50): at=i*4096+r.randrange(4000); s[at:at+20]=bytes(r.randrange(256) for _ in range(20))" "$W/hurt.img"
  code=0; perl -e 'alarm 300; exec @ARGV' "$BIN" --unlock "$W/p1" undelete "$W/hurt.img" --all --out "$W/hurt" > "$W/log" 2>&1 || code=$?
  rm -rf "$W/hurt"
  if [ $code -gt 1 ] || grep -q panicked "$W/log"; then bad "damaged encrypted disk $seed (exit $code)"; tail -5 "$W/log"; else ok "damaged encrypted disk $seed: $(tail -1 "$W/log")"; fi
done

echo "== a volume encrypted later, and a recovery key"
img="$W/later.img"; mkfile -n 200m "$img"; attach "$img"
diskutil eraseDisk APFS FVLater GPT "$DEV" >/dev/null; quiet /Volumes/FVLater
for f in large.txt noise.bin; do cp "$S/$f" "/Volumes/FVLater/FVLater-live-$f"; echo "FVLater-live-$f"; done > "$W/later"
part=$(node /Volumes/FVLater); key="$RK"
if diskutil apfs encryptVolume "$part" -user EBC6C064-0000-11AA-AA11-00306543ECAC -passphrase "$RK"; then rk=1; else
  rk=; key="$P1"; echo "SKIP recovery key: macOS does not add one to a volume that is not its own"
  diskutil apfs encryptVolume "$part" -user disk -passphrase "$P1"
fi
for _ in $(seq 60); do diskutil apfs list "$part" 2>/dev/null | grep -qi "progress" || diskutil info "$part" | grep -qi "progress" || break; sleep 2; done
sleep 5; diskutil apfs list | grep -A8 FVLater | head -12; diskutil apfs listUsers "$part" || true
sync; detach; keep "$img" later
echo "$key" | tr 'A-Z' "$([ -n "$rk" ] && echo a-z || echo A-Z)" > "$W/key"
"$BIN" bitlocker "$img"
if "$BIN" --unlock "$W/key" undelete "$img" --all --out "$W/later-out" > "$W/list" 2>&1; then
  check "$W/later-out" "$W/later" "volume encrypted later${rk:+, opened with its recovery key}"
else bad "volume encrypted later"; tail -3 "$W/list"; fi
exit $fail
