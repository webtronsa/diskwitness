#!/usr/bin/env bash
# Files made by ordinary programs, laid on a disk with no filesystem. The deep
# scan must find each with its exact length and the right extension.
set -euo pipefail
BIN=$(realpath "${BIN:-./target/debug/diskwitness}")
W=$(mktemp -d); trap 'rm -rf "$W"' EXIT; mkdir "$W/in"; cd "$W/in"
fail=0
ok()  { echo "PASS $1"; }
bad() { echo "FAIL $1"; fail=1; }
FF="ffmpeg -v error -y -f lavfi -i testsrc=d=2:s=320x240:r=10 -f lavfi -i sine=d=2"
SND="ffmpeg -v error -y -f lavfi -i sine=d=5"
IM=$(command -v magick || command -v convert)
$IM -size 300x200 plasma:red-blue p.png; for e in jpg gif bmp tif; do $IM p.png p.$e; done
$IM p.png -compress LZW lzw.tif; $IM p.png -compress RLE rle.psd; $IM p.png -compress None plain.psd; $IM p.png psb:large.psb
$FF v.mp4; $FF v.mov; $FF v.mkv; $FF v.webm; $FF v.avi; $FF v.wmv; $FF v.ogv
$SND -metadata title=Song s.mp3; $SND -id3v2_version 0 -write_xing 0 plain.mp3; $SND -b:a 64k -ar 22050 -id3v2_version 3 -write_id3v1 1 low.mp3
$SND s.ogg; $SND s.opus; $SND s.wma; $SND s.m4a; $SND s.wav
printf 'Report for Ann Smith\n\nTotal 4250.\n%s\n' "$(seq 1 3000)" > d.txt; printf 'a,b\n1,2\n%s\n' "$(seq 1 500 | sed 's/$/,x/')" > t.csv
soffice --headless --convert-to doc d.txt >/dev/null 2>&1; soffice --headless --convert-to docx d.txt >/dev/null 2>&1
soffice --headless --convert-to odt d.txt >/dev/null 2>&1; soffice --headless --convert-to rtf d.txt >/dev/null 2>&1; soffice --headless --convert-to pdf d.txt >/dev/null 2>&1
soffice --headless --convert-to xls t.csv >/dev/null 2>&1; soffice --headless --convert-to xlsx t.csv >/dev/null 2>&1; soffice --headless --convert-to ods t.csv >/dev/null 2>&1
head -c 300000 /dev/urandom > r.bin
7z a a.7z r.bin d.txt >/dev/null; 7z a a.zip r.bin d.txt >/dev/null
rar a -ma5 five.rar r.bin d.txt >/dev/null || rar a five.rar r.bin d.txt >/dev/null; rar a -ma4 four.rar r.bin d.txt >/dev/null 2>&1 || rm -f four.rar
rar a -ma5 -htb -rr5 extra.rar r.bin >/dev/null 2>&1 || rm -f extra.rar
sqlite3 db.sqlite 'create table t(a); insert into t values (1),(2);'
printf 'BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Ann Smith\r\nEND:VCARD\r\nBEGIN:VCARD\r\nVERSION:3.0\r\nFN:Bob\r\nEND:VCARD\r\n' > c.vcf
# Virtual machine disks, partly filled.
truncate -s 40M vm; dd if=r.bin of=vm bs=1M seek=3 conv=notrunc status=none; dd if=r.bin of=vm bs=1M seek=30 conv=notrunc status=none
qemu-img convert -O vmdk vm m.vmdk; qemu-img convert -O vmdk -o subformat=streamOptimized vm stream.vmdk; qemu-img convert -O qcow2 vm m.qcow2; qemu-img convert -c -O qcow2 vm small.qcow2
qemu-img convert -O vpc vm m.vhd; qemu-img convert -O vhdx vm m.vhdx; qemu-img convert -O vdi vm m.vdi; rm vm
rm -f d.txt t.csv r.bin; find . -size 0 -delete
cd "$W"; : > disk.img
# Every file starts on a 4 KB boundary with zeros after it, as on a real drive.
for f in in/*; do head -c 8192 /dev/urandom >> disk.img; cat "$f" >> disk.img; truncate -s %4096 disk.img; done
head -c 8192 /dev/urandom >> disk.img
"$BIN" carve disk.img out > log 2>&1 || { bad "scan"; tail -5 log; }
(cd out && find . -type f ! -name 'diskwitness-report*' -exec sha256sum {} +) > found
# Some programs pad a virtual disk with zeros after its last block. Nothing in
# the file says how many, so only those may be missing, and the disk inside
# must be the same.
padded() {
  local o n; for o in out/*.vmdk; do
    n=$(stat -c %s "$o"); [ "$n" -lt "$(stat -c %s "$1")" ] && cmp -s -n "$n" "$o" "$1" \
      && [ "$(tail -c +$((n + 1)) "$1" | tr -d '\0' | wc -c)" = 0 ] && qemu-img compare "$o" "$1" >/dev/null && return 0
  done; return 1
}
for f in in/*; do
  s=$(sha256sum < "$f" | cut -d' ' -f1); e=${f##*.}
  hit=$(grep "^$s" found | head -1 | sed 's/.*\.//' || true)
  if [ "$hit" = "$e" ]; then ok "$(basename "$f")"; elif [ -n "$hit" ]; then bad "$(basename "$f"): found as .$hit"
  elif [ "$e" = vmdk ] && padded "$f"; then ok "$(basename "$f") (without the zeros after its end)"; else bad "$(basename "$f"): not found whole ($(stat -c %s "$f") bytes)"
    # What came back instead, and what the file says about itself.
    ls -l out | grep "\.$e" || true; head -c 80 "$f" | xxd
    if [ "$e" = vmdk ]; then qemu-img info "$f" | head -12; tail -c 1100 "$f" | xxd | tail -34; fi
  fi
done
echo "$(ls in | wc -l) files, $(wc -l < found) found"
[ "$(ls in | wc -l)" -ge 42 ] || bad "too few kinds made"
[ "$(wc -l < found)" -le $(($(ls in | wc -l) + 2)) ] || { bad "too many false finds"; ls -la out | head -60; }
exit $fail
