#!/usr/bin/env bash
# XFS and Btrfs volumes made and changed by the Linux kernel: files deleted in
# several ways must come back byte for byte, with their names and folders.
set -euo pipefail
BIN=$(realpath "${BIN:-./target/debug/diskwitness}")
W=$(mktemp -d); mkdir "$W/mnt"; m="$W/mnt"
trap 'sudo umount "$m" 2>/dev/null || true; rm -rf "$W"' EXIT
fail=0
ok()  { echo "PASS $1"; }
bad() { echo "FAIL $1"; fail=1; }

run() { # name mkfs-command mount-options [cut: as if the drive was pulled out]
  local name=$1 mk=$2 opt=$3 img="$W/$1.img" out="$W/out-$1"
  echo "== $name"
  truncate -s 512M "$img"
  $mk "$img" >/dev/null 2>&1 || { bad "$name: could not make the volume"; return; }
  if ! sudo mount -o "loop,$opt" "$img" "$m" 2>"$W/err"; then
    # Newer kernels leave out the old version of XFS.
    if [[ $name = xfs-v4* ]]; then echo "SKIP $name: this kernel cannot mount it"; else bad "$name: mount"; cat "$W/err"; fi
    return
  fi
  sudo chown "$(id -u):$(id -g)" "$m"
  mkdir -p "$m/Photos/2024" "$m/Docs/Reports" "$m/Many" "$m/Stay"
  echo "a short note" > "$m/tiny note.txt"
  head -c 350000 /dev/urandom > "$m/Photos/2024/Holiday picture.jpg"
  head -c 5242881 /dev/urandom > "$m/Docs/Reports/Q3 report.pdf"
  seq 1 400000 > "$m/Docs/Reports/numbers.csv"
  # Written in turns, so that they end up in many pieces.
  for i in $(seq 1 40); do
    head -c 100000 /dev/urandom >> "$m/Docs/Reports/pieces.bin"
    head -c 100000 /dev/urandom >> "$m/Stay/other.bin"
    [ $((i % 8)) = 0 ] && sync "$m/Docs/Reports/pieces.bin" "$m/Stay/other.bin"
  done
  # A hole in the middle.
  head -c 50000 /dev/urandom > "$m/Docs/Reports/holes.img"
  head -c 50000 /dev/urandom | dd of="$m/Docs/Reports/holes.img" bs=1000 seek=9000 conv=notrunc status=none
  for i in $(seq 1 300); do echo "file number $i $RANDOM" > "$m/Many/document number $i.txt"; done
  for i in $(seq 1 30); do head -c 9000 /dev/urandom > "$m/Stay/keep$i.bin"; done
  if [[ $name = btrfs* ]]; then
    btrfs subvolume create "$m/home" >/dev/null
    mkdir "$m/home/ann"; head -c 200000 /dev/urandom > "$m/home/ann/diary.txt"
  fi
  sync
  ( cd "$m" && find . -type f ! -path './Stay/*' ! -path './Many/*' -print0 | xargs -0 sha256sum
    cd "$m" && find ./Many -name '*[05].txt' -print0 | xargs -0 sha256sum ) > "$W/sums"
  sleep 1
  rm -f "$m/tiny note.txt" "$m"/Many/*[05].txt
  rm -rf "$m/Photos" "$m/Docs/Reports" "$m/home/ann"
  sync
  if [ "${4:-}" = cut ]; then cp --sparse=always "$img" "$img.cut"; sudo umount "$m"; mv "$img.cut" "$img"; else sudo umount "$m"; fi
  # Linux may write the last of the volume after umount returns.
  for _ in $(seq 100); do [ -n "$(losetup -n -O NAME -j "$img" 2>/dev/null)" ] || break; sleep 0.2; done
  # From here nobody but root can write to it: a program that tries is refused.
  chmod a-w "$img"
  local before after; before=$(sha256sum < "$img")
  "$BIN" undelete "$img" --out "$out" 2>"$W/err" | tail -n 4 || { bad "$name: undelete"; cat "$W/err"; return; }
  after=$(sha256sum < "$img"); [ "$before" = "$after" ] || bad "$name: volume changed"
  if (cd "$out" && sha256sum -c --quiet "$W/sums") > "$W/bad" 2>&1; then
    ok "$name: all $(wc -l < "$W/sums") deleted files recovered intact"
  else
    bad "$name: $(grep -c FAILED "$W/bad") of $(wc -l < "$W/sums")"
    head -12 "$W/bad"; (cd "$out" && find . -type f | sort | head -40)
  fi
  if [ "$(find "$out" -type f ! -name 'diskwitness-report*' | wc -l)" -gt $(($(wc -l < "$W/sums") + 3)) ]; then bad "$name: more files than were deleted"; fi
  if [ -e "$out/Stay" ] || [ -e "$out/Many/document number 1.txt" ]; then bad "$name: live files listed as deleted"; else ok "$name: live files not listed"; fi
  rm -rf "$out"; rm -f "$img"
}

run xfs "mkfs.xfs -q -L DWTEST" noatime
run xfs-1k "mkfs.xfs -q -b size=1024 -n size=8192" noatime
run xfs-v4 "mkfs.xfs -q -m crc=0" noatime
run xfs-cut "mkfs.xfs -q" noatime cut
run xfs-1k-cut "mkfs.xfs -q -b size=1024 -n size=8192" noatime cut
run xfs-v4-cut "mkfs.xfs -q -m crc=0" noatime cut
# Trimming is the drive's own erasing; without it freed space keeps its data.
run btrfs "mkfs.btrfs -q -L DWTEST" noatime,nodiscard
for c in zlib lzo zstd; do run "btrfs-$c" "mkfs.btrfs -q" "noatime,nodiscard,compress-force=$c"; done
run btrfs-single "mkfs.btrfs -q -m single -n 4096" noatime,nodiscard

# Every file of a volume that was not deleted, including inside a snapshot.
echo "== live files"
for fs in xfs btrfs; do
  img="$W/$fs.img"; truncate -s 512M "$img"; mkfs.$fs -q "$img" >/dev/null 2>&1
  sudo mount -o loop "$img" "$m"; sudo chown "$(id -u):$(id -g)" "$m"
  mkdir "$m/a"; for i in 1 2 3; do head -c $((i * 90001)) /dev/urandom > "$m/a/$i.bin"; done; sync
  [ $fs = btrfs ] && btrfs subvolume snapshot "$m" "$m/snap" >/dev/null
  (cd "$m" && find . -type f -print0 | xargs -0 sha256sum) > "$W/sums"
  sudo umount "$m"
  "$BIN" undelete "$img" --out "$W/live-$fs" --all >/dev/null 2>"$W/err" || cat "$W/err"
  (cd "$W/live-$fs" && sha256sum -c --quiet "$W/sums") && ok "$fs: live files read back" || { bad "$fs: live files"; find "$W/live-$fs" | head; }
done
exit $fail
