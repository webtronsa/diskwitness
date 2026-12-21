#!/usr/bin/env bash
# End-to-end check of safe repair on a real GPT disk image with NTFS, FAT32
# and exFAT partitions:
#   1. write files, then damage the primary GPT and all three boot sectors;
#   2. `diskwitness repair check` must find exactly those four problems;
#   3. `repair apply --id all` must make every file readable again, intact;
#   4. `repair undo` must return the disk to its damaged state byte for byte.
# Needs root plus gdisk, ntfs-3g, dosfstools and exfatprogs.
set -euo pipefail
BIN=$(readlink -f "${BIN:-./target/debug/diskwitness}")
W=$(mktemp -d)
trap 'sudo umount "$W/mnt" 2>/dev/null || true; [ -n "${LOOP:-}" ] && sudo losetup -d "$LOOP" 2>/dev/null || true; rm -rf "$W"' EXIT
cd "$W"
mkdir mnt journals
truncate -s 300M disk.img
sgdisk -q -n 1:2048:+80M -t 1:0700 -c 1:Win -n 2:0:+80M -t 2:0700 -c 2:Card -n 3:0:0 -t 3:0700 -c 3:Camera disk.img
start() { partx -g -n "$1" -o START disk.img | tr -d ' '; }
count() { partx -g -n "$1" -o SECTORS disk.img | tr -d ' '; }
for i in 1 2 3; do echo "partition $i: start $(start $i), $(count $i) sectors"; done
# Attach partition $1 as its own loop device (no partition nodes needed).
for i in 1 2 3; do OFF[$i]=$(( $(start $i) * 512 )); LEN[$i]=$(( $(count $i) * 512 )); done
part() { sudo losetup --find --show ${2:-} --offset "${OFF[$1]}" --sizelimit "${LEN[$1]}" disk.img; }
fstype=(ntfs-3g vfat exfat)
LOOP=$(part 1); sudo mkntfs -Q -F -L WIN -p "$(start 1)" -H 255 -S 63 "$LOOP" >/dev/null; sudo losetup -d "$LOOP"
LOOP=$(part 2); sudo mkfs.vfat -F 32 -n CARD "$LOOP" >/dev/null; sudo losetup -d "$LOOP"
LOOP=$(part 3); sudo mkfs.exfat -L CAMERA "$LOOP" >/dev/null; sudo losetup -d "$LOOP"
for i in 1 2 3; do
  LOOP=$(part $i)
  sudo mount -t "${fstype[$((i-1))]}" -o uid=$(id -u) "$LOOP" mnt
  mkdir -p mnt/folder
  head -c 3000000 /dev/urandom > "mnt/folder/file$i.bin"
  (cd mnt && sha256sum "folder/file$i.bin") > "sums$i"
  sudo umount mnt
  sudo losetup -d "$LOOP"
done
LOOP=

zero() { dd if=/dev/zero of=disk.img bs=512 seek="$1" count=1 conv=notrunc status=none; }
S1=$(start 1); S2=$(start 2); S3=$(start 3)
zero 1      # primary GPT header
zero "$S1"  # NTFS boot sector
zero "$S2"  # FAT32 boot sector
zero "$S3"  # exFAT boot sector
sha256sum disk.img > damaged.sha

echo "== check"
"$BIN" repair check disk.img | tee check.txt
for id in gpt-primary "boot-ntfs@" "boot-fat32@" "boot-exfat@"; do
  grep -q "\[$id" check.txt || { echo "FAIL: check did not find $id"; exit 1; }
done
[ "$(grep -c '^\[' check.txt)" -eq 4 ] || { echo "FAIL: expected exactly 4 repairs"; exit 1; }

echo "== apply without --yes must write nothing"
! "$BIN" repair apply disk.img --id all --journal journals >/dev/null 2>&1
sha256sum -c --quiet damaged.sha

echo "== apply"
"$BIN" repair apply disk.img --id all --journal journals --yes
cp disk.img repaired.img
"$BIN" repair check disk.img | grep -q "No repairable damage" || { echo "FAIL: damage remains"; exit 1; }
sgdisk -v disk.img | grep -q "No problems found" || { echo "FAIL: sgdisk -v"; sgdisk -v disk.img; exit 1; }

for i in 1 2 3; do
  LOOP=$(part $i -r)
  sudo mount -t "${fstype[$((i-1))]}" -o ro "$LOOP" mnt
  (cd mnt && sha256sum -c --quiet "$W/sums$i") && echo "PASS: ${fstype[$((i-1))]} partition mounts and its file is intact"
  sudo umount mnt
  sudo losetup -d "$LOOP"
done
LOOP=

echo "== undo"
for j in journals/*.json; do "$BIN" repair undo "$j" --target repaired.img --yes; done
(sha256sum repaired.img | cut -d' ' -f1; cut -d' ' -f1 damaged.sha) | uniq | wc -l | grep -qx 1 \
  && echo "PASS: undo restored the damaged image byte for byte" \
  || { echo "FAIL: undo did not restore the original bytes"; exit 1; }
