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
# Documents whose text is compressed: live, deleted, and inside an archive.
( cd "$W" && printf 'Payment to HARBOUR-5519 is due.\n' > memo.txt && soffice --headless --convert-to docx memo.txt >/dev/null 2>&1 \
  && soffice --headless --convert-to pdf memo.txt >/dev/null 2>&1 && zip -q bundle.zip memo.txt )
cp "$W/memo.docx" "$W/memo.pdf" "$W/bundle.zip" "$W/mnt/office/"; cp "$W/memo.docx" "$W/mnt/office/gone.docx"
sync; sleep 1; rm "$W/mnt/office/gone.docx" "$W/mnt/office/letter.bin" "$W/mnt/office/contraband.bin"; sync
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

"$BIN" search "$W/disk.raw" harbour-5519 2>/dev/null | tee "$W/s"
for f in "memo.docx " "memo.pdf " "bundle.zip > memo.txt " "gone.docx (deleted)"; do
  grep -qF "/office/$f" "$W/s" && ok "found inside $f" || bad "text inside $f"
done
"$BIN" search "$W/disk.raw" harbour-5519 --no-documents 2>/dev/null > "$W/s"
grep -q "match(es)" "$W/s" && ! grep -q "memo\.docx\|memo\.pdf\|gone\.docx" "$W/s" && ok "that text is not readable straight off the disk" || bad "document test proves nothing"

"$BIN" hash-check "$W/ev.E01" --flag "$W/flag.txt" --ignore "$W/good.txt" 2>/dev/null | tee "$W/h"
grep -q "^FLAGGED  /office/contraband.bin (deleted)" "$W/h" && grep -q "1 known-good" "$W/h" && ok "hash sets" || bad "hash sets"

"$BIN" timeline "$W/ev.E01" "$W/t.csv" 2>/dev/null
grep -q "deleted,.*,/office/letter.bin" "$W/t.csv" && grep -q "live,.*,/office/normal.bin" "$W/t.csv" && ok timeline || bad timeline

if "$BIN" repair apply "$W/ev.E01" --id all --journal "$W/j" --yes 2>/dev/null; then bad "repair accepted an E01"; else ok "repair refuses evidence"; fi
sha256sum -c --quiet "$W/ev.sums" && ok "evidence files unchanged" || bad "evidence files changed"

# Make evidence images and let libewf judge them.
"$BIN" image "$W/disk.raw" "$W/new.E01" --split 2 --case-number "CASE 10" --examiner "Zoë T" --description "Made here" 2>/dev/null | tee "$W/n"
grep -q "^VERIFIED" "$W/n" && [ "$(ls "$W"/new.E* | wc -l)" -gt 1 ] && ok "split E01 made" || bad "making an E01"
ewfverify -q "$W/new.E01" | tee "$W/n" | tail -4
grep -q "SUCCESS" "$W/n" && ok "libewf verifies it" || bad "libewf rejects it"
ewfinfo "$W/new.E01" | tee "$W/n"
grep -q "CASE 10" "$W/n" && grep -q "Zoë T" "$W/n" && grep -q "Made here" "$W/n" && ok "libewf reads the case details" || bad "case details"
ewfexport -q -u -f raw -S 0 -t "$W/exported" "$W/new.E01" >/dev/null 2>&1 || true
cmp "$W/exported.raw" "$W/disk.raw" && ok "libewf gets the same disk back" || bad "contents differ in libewf"
"$BIN" image "$W/disk.raw" "$W/new.E01" >/dev/null 2>&1 && bad "wrote over an existing image" || ok "existing image kept"

# A disk with eight dead sectors and one slow area.
truncate -s 64M "$W/plain.raw"; L=$(sudo losetup --find --show "$W/plain.raw"); sudo modprobe dm-delay 2>/dev/null || true
printf '0 40000 linear %s 0\n40000 8 error\n40008 91064 linear %s 40008\n' "$L" "$L" | sudo dmsetup create dwbad
sudo "$BIN" surface /dev/mapper/dwbad 2>/dev/null | tee "$W/n"
grep -q "^unreadable: 4096 bytes at offset 20480000" "$W/n" && grep -q "^BAD" "$W/n" && ok "surface scan finds the dead sectors" || bad "surface scan"
sudo "$BIN" image /dev/mapper/dwbad "$W/bad.E01" 2>/dev/null | tee "$W/n"
sudo chmod a+r "$W/bad.E01"
grep -q "unreadable: 4096 bytes at offset 20480000" "$W/n" && ewfinfo "$W/bad.E01" | grep -q "40000" && ok "dead sectors listed in the E01" || { bad "bad sectors in E01"; ewfinfo "$W/bad.E01"; }
sudo dmsetup remove dwbad
if printf '0 80000 linear %s 0\n80000 2048 delay %s 80000 900\n82048 49024 linear %s 82048\n' "$L" "$L" "$L" | sudo dmsetup create dwslow; then
  sudo "$BIN" surface /dev/mapper/dwslow 2>/dev/null | tee "$W/n"
  grep -q "^slow: " "$W/n" && grep -q "^CAUTION" "$W/n" && ok "surface scan finds the slow area" || bad "slow area"
  sudo dmsetup remove dwslow
else echo "SKIP slow area: this kernel has no dm-delay"; fi
sudo "$BIN" surface "$L" 2>/dev/null | grep -q "^GOOD" && ok "healthy disk is good" || bad "healthy disk"
sudo losetup -d "$L"

"$BIN" case check "$W/case" && ok "case log intact" || bad "case log"
"$BIN" case report "$W/case" "$W/report.html" && grep -q "CASE-9" "$W/report.html" && ok "case report" || bad "case report"
sed -i '2s/verify/nothing/' "$W/case/custody-log.jsonl"
"$BIN" case check "$W/case" 2>/dev/null && bad "altered log accepted" || ok "altered log detected"

# One changed byte in the middle of the last segment must fail verification.
last=$(ls "$W"/ev.E* | tail -1); mid=$(( $(stat -c %s "$last") / 2 ))
b=$(xxd -s $mid -l 1 -p "$last"); printf "\\x$(printf %02x $(( 0x$b ^ 0xff )))" | dd of="$last" bs=1 seek=$mid conv=notrunc status=none
"$BIN" verify "$W/ev.E01" >/dev/null 2>&1 && bad "damaged evidence verified" || ok "damaged evidence rejected"
exit $fail
