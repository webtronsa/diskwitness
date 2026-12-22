#!/usr/bin/env bash
# End-to-end check: format real filesystems, write files, delete them, and
# verify `diskwitness undelete` brings every file back byte-for-byte.
# Needs root (loop mounts) plus ntfs-3g, dosfstools and exfatprogs.
set -euo pipefail
BIN=${BIN:-./target/debug/diskwitness}
WORK=$(mktemp -d)
trap 'sudo umount "$WORK/mnt" 2>/dev/null || true; rm -rf "$WORK"' EXIT
mkdir -p "$WORK/mnt"
fail=0

for fs in ntfs fat32 exfat ext4 ext3; do
  img="$WORK/$fs.img"
  truncate -s 96M "$img"
  case $fs in
    ntfs)  mkntfs -F -Q -L DWTEST "$img" >/dev/null; mopt="-t ntfs-3g" ;;
    fat32) mkfs.vfat -F 32 -n DWTEST "$img" >/dev/null; mopt="-t vfat" ;;
    ext4)  mkfs.ext4 -q -L DWTEST "$img"; mopt="-t ext4" ;;
    ext3)  mkfs.ext3 -q -L DWTEST "$img"; mopt="-t ext3" ;;
    exfat) mkfs.exfat -L DWTEST "$img" >/dev/null; mopt="-t exfat" ;;
  esac
  case $fs in
    ext*) sudo mount $mopt -o loop "$img" "$WORK/mnt"; sudo chown -R "$(id -u):$(id -g)" "$WORK/mnt" ;;
    *)    sudo mount $mopt -o loop,uid=$(id -u),gid=$(id -g) "$img" "$WORK/mnt" ;;
  esac
  m="$WORK/mnt"
  mkdir -p "$m/Photos/2024" "$m/Docs/Reports"
  head -c 300      /dev/urandom > "$m/tiny note.txt"              # NTFS: resident in the MFT
  head -c 350000   /dev/urandom > "$m/Photos/2024/Holiday picture.jpg"
  head -c 5242881  /dev/urandom > "$m/Docs/Reports/Q3 report.pdf"  # odd size, many clusters
  head -c 70000    /dev/urandom > "$m/Docs/keep-me.bin"            # stays: must not be listed
  ( cd "$m" && find . -type f ! -name keep-me.bin -print0 | xargs -0 sha256sum ) > "$WORK/$fs.sums"
  sync
  rm -f "$m/tiny note.txt"
  rm -rf "$m/Photos" "$m/Docs/Reports"
  sync
  sudo umount "$m"

  out="$WORK/out-$fs"
  echo "== $fs"
  "$BIN" undelete "$img" --out "$out" | tail -n 12
  # NTFS and exFAT keep full names. FAT erases the first letter of a deleted
  # short (8.3) name, so there the check is on contents, not paths.
  if [ "$fs" = fat32 ]; then
    want=$(cut -d' ' -f1 "$WORK/$fs.sums" | sort)
    got=$(cd "$out" && find . -type f ! -name diskwitness-report.json -print0 | xargs -0 sha256sum | cut -d' ' -f1 | sort)
    ok=$([ "$want" = "$got" ] && echo y || echo n)
  else
    ok=$( (cd "$out" && sha256sum -c --quiet "$WORK/$fs.sums") >/dev/null && echo y || echo n)
  fi
  if [ "$ok" = y ]; then
    echo "PASS $fs: all deleted files recovered intact"
  else
    echo "FAIL $fs"; (cd "$out" && find . -type f | sort); fail=1
  fi
  if [ -e "$out/Docs/keep-me.bin" ]; then echo "FAIL $fs: live file listed as deleted"; fail=1; fi
done
exit $fail
