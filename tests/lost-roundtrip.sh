#!/usr/bin/env bash
# End-to-end check of lost-partition restore on real disks:
#   1. partitions deleted from a GPT are found and put back exactly;
#   2. a GPT disk whose table was wiped (as `diskpart clean` does) is rebuilt;
#   3. the same for an MBR disk with sector 0 erased.
# Each time the table must match the original, every file must still be
# intact, and undo must return the damaged disk byte for byte.
# Needs root plus jq, ntfs-3g, dosfstools, exfatprogs and hfsprogs.
set -euo pipefail
BIN=$(readlink -f "${BIN:-./target/debug/diskwitness}")
W=$(mktemp -d)
LOOP=
trap 'sudo umount "$W/mnt" 2>/dev/null || true; [ -n "$LOOP" ] && sudo losetup -d "$LOOP" 2>/dev/null || true; rm -rf "$W"' EXIT
cd "$W"
mkdir mnt
die() { echo "FAIL: $*"; exit 1; }
MB=$((1024 * 1024))
FS=(ntfs fat32 exfat ext4 hfsplus)
MNT=(ntfs-3g vfat exfat ext4 hfsplus)

table() { sfdisk -J "$1" | jq -c '[.partitiontable.partitions[] | [.start, .size]] | sort'; }
loop() { LOOP=$(sudo losetup --find --show ${4:-} --offset "$2" --sizelimit "$3" "$1"); }
unloop() { sudo losetup -d "$LOOP"; LOOP=; }

make_disk() { # file, label, number of partitions
  truncate -s 420M "$1"
  { echo "label: $2"; for ((i = 0; i < $3; i++)); do echo "start=$((2048 + i * 80 * 2048)), size=70MiB"; done; } | sfdisk -q "$1"
  for ((i = 0; i < $3; i++)); do
    loop "$1" $(((1 + i * 80) * MB)) $((70 * MB))
    case ${FS[i]} in
      ntfs) sudo mkntfs -Q -F -p $((2048 + i * 80 * 2048)) -H 255 -S 63 "$LOOP" ;;
      fat32) sudo mkfs.vfat -F 32 -n CARD "$LOOP" ;;
      exfat) sudo mkfs.exfat "$LOOP" ;;
      ext4) sudo mkfs.ext4 -q -L home "$LOOP" ;;
      hfsplus) sudo mkfs.hfsplus -v Mac "$LOOP" ;;
    esac >/dev/null
    # hfsplus cannot be mounted on every kernel; the others hold a test file.
    if [ "${FS[i]}" != hfsplus ]; then
      sudo mount -t "${MNT[i]}" "$LOOP" mnt
      head -c 3000000 /dev/urandom | sudo tee mnt/file.bin >/dev/null
      sudo sha256sum mnt/file.bin | cut -d' ' -f1 > "$1.$i.sum"
      sudo umount mnt
    fi
    unloop
  done
}

check() { # name, damaged disk, original table, partitions, original disk
  echo "== $1"
  cp "$2" before.img
  "$BIN" find-partitions "$2" | tee found.txt
  cmp "$2" before.img || die "searching changed the disk"
  ! "$BIN" repair partitions "$2" --at all --journal "j-$1" >/dev/null 2>&1 || die "wrote without --yes"
  cmp "$2" before.img || die "the preview changed the disk"
  "$BIN" repair partitions "$2" --at all --journal "j-$1" --yes
  [ "$(table "$2")" = "$3" ] || die "$1: table is $(table "$2"), expected $3"
  sfdisk --verify "$2" || die "$1: sfdisk --verify"
  "$BIN" repair check "$2" | grep -q "No repairable damage" || die "$1: repair check finds damage"
  ! "$BIN" find-partitions "$2" | grep -q LOST || die "$1: something is still lost"
  for ((i = 0; i < $4; i++)); do
    cmp -i $(((1 + i * 80) * MB)) -n $((70 * MB)) "$2" "$5" || die "$1: ${FS[i]} volume changed"
    [ "${FS[i]}" = hfsplus ] && continue
    read -r start size < <(table "$2" | jq -r ".[$i] | @tsv")
    loop "$2" $((start * 512)) $((size * 512)) -r
    sudo mount -t "${MNT[i]}" -o ro "$LOOP" mnt
    [ "$(sudo sha256sum mnt/file.bin | cut -d' ' -f1)" = "$(cat "$5.$i.sum")" ] || die "$1: ${FS[i]} file"
    sudo umount mnt; unloop
  done
  echo "PASS: $1: table exact, volumes unchanged, files intact"
  "$BIN" repair undo "j-$1"/*.json --target "$2" --yes
  cmp "$2" before.img || die "$1: undo is not exact"
  echo "PASS: $1: undo restored the damaged disk byte for byte"
}

make_disk gpt.img gpt 5
T=$(table gpt.img)
cp gpt.img a.img
sfdisk -q --delete a.img 2 4
check deleted-from-gpt a.img "$T" 5 gpt.img

cp gpt.img b.img
dd if=/dev/zero of=b.img bs=1M count=1 conv=notrunc status=none
dd if=/dev/zero of=b.img bs=1M count=1 seek=419 conv=notrunc status=none
check wiped-gpt b.img "$T" 5 gpt.img

make_disk mbr.img dos 4
cp mbr.img c.img
dd if=/dev/zero of=c.img bs=512 count=1 conv=notrunc status=none
check erased-mbr c.img "$(table mbr.img)" 4 mbr.img

# XFS and Btrfs refuse to be as small as the volumes above.
truncate -s 600M big.img
printf 'label: gpt\nstart=2048, size=655360\nstart=657408, size=262144\n' | sfdisk -q big.img
i=0
for fs in xfs btrfs; do
  read -r start size < <(table big.img | jq -r ".[$i] | @tsv")
  loop big.img $((start * 512)) $((size * 512))
  if [ $fs = xfs ]; then sudo mkfs.xfs -q -L data "$LOOP"; else sudo mkfs.btrfs -q -L pool "$LOOP"; fi
  sudo mount "$LOOP" mnt; head -c 3000000 /dev/urandom | sudo tee mnt/file.bin >/dev/null
  sudo sha256sum mnt/file.bin | cut -d' ' -f1 > big.$i.sum; sudo umount mnt; unloop; i=$((i + 1))
done
T=$(table big.img)
cp --sparse=always big.img d.img
dd if=/dev/zero of=d.img bs=512 count=34 conv=notrunc status=none
dd if=/dev/zero of=d.img bs=512 count=33 seek=$((600 * 2048 - 33)) conv=notrunc status=none
cp --sparse=always d.img before.img
"$BIN" find-partitions d.img | tee found.txt
[ "$(grep -c LOST found.txt)" = 2 ] || die "xfs and btrfs: expected two lost volumes"
"$BIN" repair partitions d.img --at all --journal j-big --yes
[ "$(table d.img)" = "$T" ] || die "xfs and btrfs: table is $(table d.img), expected $T"
for i in 0 1; do
  read -r start size < <(table d.img | jq -r ".[$i] | @tsv")
  loop d.img $((start * 512)) $((size * 512)) -r
  sudo mount -o ro "$LOOP" mnt
  [ "$(sudo sha256sum mnt/file.bin | cut -d' ' -f1)" = "$(cat big.$i.sum)" ] || die "xfs and btrfs: file $i"
  sudo umount mnt; unloop
done
"$BIN" repair undo j-big/*.json --target d.img --yes
cmp d.img before.img || die "xfs and btrfs: undo is not exact"
echo "PASS: lost XFS and Btrfs partitions put back, files intact, undo exact"
