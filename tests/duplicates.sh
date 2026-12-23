#!/usr/bin/env bash
# Duplicate files with the real Recycle Bin or Trash of this computer.
set -euo pipefail
EXE=""; [ "${RUNNER_OS:-}" = Windows ] && EXE=.exe
BIN=${BIN:-./target/debug/diskwitness$EXE}
D="$HOME/dw-duplicates-test"; rm -rf "$D"; mkdir -p "$D/a" "$D/b" "$D/code/.git"
trap 'rm -rf "$D"' EXIT
fail=0
check() { if eval "$2"; then echo "PASS $1"; else echo "FAIL $1"; fail=1; fi; }

head -c 300000 /dev/urandom > "$D/a/photo.jpg"
cp "$D/a/photo.jpg" "$D/b/photo (1).jpg"; cp "$D/a/photo.jpg" "$D/b/renamed é.bin"
# Same size and same ends, one byte different in the middle.
cp "$D/a/photo.jpg" "$D/b/almost.jpg"; printf 'X' | dd of="$D/b/almost.jpg" bs=1 seek=150000 conv=notrunc 2>/dev/null
cmp -s "$D/a/photo.jpg" "$D/b/almost.jpg" && { printf 'Y' | dd of="$D/b/almost.jpg" bs=1 seek=150000 conv=notrunc 2>/dev/null; }
cp "$D/a/photo.jpg" "$D/code/asset.jpg"
ln "$D/a/photo.jpg" "$D/a/hardlink.jpg"
touch -t 202001010101 "$D/a/photo.jpg"

"$BIN" duplicates "$D" > "$D/../dw-out"; cat "$D/../dw-out"
check "three copies found by content" 'grep -q "^3 x " "$D/../dw-out"'
check "one different byte is not a duplicate" '! grep -q almost "$D/../dw-out"'
check "code projects are left out" '! grep -q asset "$D/../dw-out"'
check "looking removes nothing" '[ -f "$D/b/photo (1).jpg" ] && [ -f "$D/b/renamed é.bin" ]'

"$BIN" duplicates "$D" --remove oldest | tee "$D/../dw-out"
check "two extra copies moved" 'grep -q "^2 extra copies moved" "$D/../dw-out"'
check "the oldest stays" '[ -f "$D/a/photo.jpg" ]'
check "the extras are gone from the folder" '[ ! -e "$D/b/photo (1).jpg" ] && [ ! -e "$D/b/renamed é.bin" ]'
check "other files untouched" '[ -f "$D/b/almost.jpg" ] && [ -f "$D/code/asset.jpg" ]'
case "$(uname -s)" in
  Darwin) check "they are in the Trash" 'cmp -s "$HOME/.Trash/photo (1).jpg" "$D/a/photo.jpg"' ;;
  Linux) check "they are in the Trash" 'cmp -s "$HOME/.local/share/Trash/files/photo (1).jpg" "$D/a/photo.jpg"' ;;
  *) n=$(powershell -NoProfile -Command "@((New-Object -ComObject Shell.Application).NameSpace(10).Items() | Where-Object { \$_.ExtendedProperty('System.Recycle.DeletedFrom') -like '*dw-duplicates-test*' }).Count" | tr -d '\r')
     check "they are in the Recycle Bin ($n)" '[ "$n" = 2 ]' ;;
esac
check "program folders are refused" '! "$BIN" duplicates "$([ -d /c/Windows ] && echo "C:\\Windows" || echo /usr)" >/dev/null 2>&1'
rm -f "$D/../dw-out"
exit $fail
