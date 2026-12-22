#!/usr/bin/env bash
# Forensic tools against real evidence: a real ext4 disk with live and deleted
# files, imaged to split E01 files by ewfacquire (libewf), an independent tool.
set -euo pipefail
BIN=${BIN:-./target/debug/diskwitness}
W=$(mktemp -d); mkdir "$W/mnt"
trap 'sudo umount "$W/mnt" 2>/dev/null || true; rm -rf "$W"' EXIT
fail=0
ok()  { echo "PASS $1"; }
bad() { echo "FAIL $1"; fail=1; }

truncate -s 64M "$W/disk.raw"
mkfs.ext4 -q "$W/disk.raw"
sudo mount -o loop "$W/disk.raw" "$W/mnt"; sudo chown -R "$(id -u):$(id -g)" "$W/mnt"
mkdir "$W/mnt/office"
{ head -c 9000 /dev/urandom; echo "transfer to ACCOUNT-7731 tonight"; head -c 9000 /dev/urandom; } > "$W/mnt/office/letter.bin"
head -c 3000000 /dev/urandom > "$W/mnt/office/contraband.bin"
head -c 50000 /dev/urandom > "$W/mnt/office/normal.bin"
sha1sum "$W/mnt/office/contraband.bin" | cut -d' ' -f1 > "$W/flag.txt"
sha256sum "$W/mnt/office/normal.bin" | cut -d' ' -f1 > "$W/good.txt"
want=$(sha256sum < "$W/mnt/office/letter.bin")
sync; sleep 1; rm "$W/mnt/office/letter.bin" "$W/mnt/office/contraband.bin"; sync
sudo umount "$W/mnt"

ewfacquire -u -q -c deflate:fast -f encase6 -S 2MiB -d sha1 -C CASE-9 -e Tester -E ITEM-1 -D disk -t "$W/ev" "$W/disk.raw" >/dev/null
n=$(ls "$W"/ev.E* | wc -l); echo "$n segment files"
[ "$n" -gt 1 ] && ok "split evidence set" || bad "expected several segments"
sha256sum "$W"/ev.E* > "$W/ev.sums"

"$BIN" case new "$W/case" --number "CASE-9" --examiner "Tester" >/dev/null
"$BIN" --case "$W/case" verify "$W/ev.E01" | tee "$W/v"
grep -q "^VERIFIED" "$W/v" && grep -q "case number: CASE-9" "$W/v" && ok "stored hashes verified" || bad verify

"$BIN" image "$W/ev.E01" "$W/back.raw" 2>/dev/null
cmp "$W/disk.raw" "$W/back.raw" && ok "E01 contents equal the original disk" || bad "E01 contents differ"

"$BIN" --case "$W/case" undelete "$W/ev.E01" --out "$W/out" 2>/dev/null | tail -5
[ "$(sha256sum < "$W/out/office/letter.bin")" = "$want" ] && ok "deleted file recovered from E01" || bad "recovery from E01"

"$BIN" search "$W/ev.E01" account-7731 2>/dev/null | tee "$W/s"
grep -q "/office/letter.bin (deleted)" "$W/s" && ok "keyword found in deleted file" || bad search

"$BIN" hash-check "$W/ev.E01" --flag "$W/flag.txt" --ignore "$W/good.txt" 2>/dev/null | tee "$W/h"
grep -q "^FLAGGED  /office/contraband.bin (deleted)" "$W/h" && grep -q "1 known-good" "$W/h" && ok "hash sets" || bad "hash sets"

"$BIN" timeline "$W/ev.E01" "$W/t.csv" 2>/dev/null
grep -q "deleted,.*,/office/letter.bin" "$W/t.csv" && grep -q "live,.*,/office/normal.bin" "$W/t.csv" && ok timeline || bad timeline

if "$BIN" repair apply "$W/ev.E01" --id all --journal "$W/j" --yes 2>/dev/null; then bad "repair accepted an E01"; else ok "repair refuses evidence"; fi
sha256sum -c --quiet "$W/ev.sums" && ok "evidence files unchanged" || bad "evidence files changed"

"$BIN" case check "$W/case" && ok "case log intact" || bad "case log"
"$BIN" case report "$W/case" "$W/report.html" && grep -q "CASE-9" "$W/report.html" && ok "case report" || bad "case report"
sed -i '2s/verify/nothing/' "$W/case/custody-log.jsonl"
"$BIN" case check "$W/case" 2>/dev/null && bad "altered log accepted" || ok "altered log detected"

# One changed byte in the middle of the last segment must fail verification.
last=$(ls "$W"/ev.E* | tail -1); mid=$(( $(stat -c %s "$last") / 2 ))
b=$(xxd -s $mid -l 1 -p "$last"); printf "\\x$(printf %02x $(( 0x$b ^ 0xff )))" | dd of="$last" bs=1 seek=$mid conv=notrunc status=none
"$BIN" verify "$W/ev.E01" >/dev/null 2>&1 && bad "damaged evidence verified" || ok "damaged evidence rejected"
exit $fail
