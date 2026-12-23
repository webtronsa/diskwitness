#!/usr/bin/env bash
# macOS only. Create real HFS+ and APFS disks, write files, delete them, and
# verify `diskwitness undelete` brings every file back byte for byte.
set -euo pipefail
BIN=$(cd "$(dirname "${BIN:-./target/debug/diskwitness}")" && pwd)/diskwitness
W=$(mktemp -d)
DEV=
trap '[ -n "$DEV" ] && hdiutil detach "$DEV" -force >/dev/null 2>&1 || true; rm -rf "$W"' EXIT
fail=0

attach() { DEV=$(hdiutil attach -nomount -imagekey diskimage-class=CRawDiskImage "$1" | awk 'NR==1 {print $1}'); }
detach() { for _ in 1 2 3 4 5; do hdiutil detach "$DEV" >/dev/null 2>&1 && { DEV=; return; }; sleep 1; done; for _ in $(seq 10); do hdiutil detach "$DEV" -force && { DEV=; return; }; sleep 6; done; echo "FAIL: macOS does not let go of $DEV"; return 1; }

for fs in JHFS+ APFS; do
  img="$W/disk.img"; rm -f "$img"
  mkfile -n 200m "$img"
  attach "$img"
  name="DW${fs%+}"
  diskutil eraseDisk "$fs" "$name" GPT "$DEV" >/dev/null
  m="/Volumes/$name"
  mdutil -i off "$m" >/dev/null 2>&1 || true
  # macOS logs file events to .fseventsd on unmount, and those log files can
  # land on the blocks just freed. Turn that off (read at mount) so the test
  # measures recovery and not whether macOS happened to overwrite a file.
  mkdir -p "$m/.fseventsd"; touch "$m/.fseventsd/no_log"
  part=$(diskutil info "$m" | awk '/Device Node/ {print $3}')
  diskutil unmount "$m" >/dev/null; diskutil mount "$part" >/dev/null
  mkdir -p "$m/Photos/2024" "$m/Docs/Reports"
  head -c 300     /dev/urandom > "$m/tiny note.txt"
  head -c 350000  /dev/urandom > "$m/Photos/2024/Holiday picture.jpg"
  head -c 5242881 /dev/urandom > "$m/Docs/Reports/Q3 report.pdf"
  head -c 70000   /dev/urandom > "$m/Docs/keep-me.bin"
  (cd "$m" && shasum -a 256 "tiny note.txt" "Photos/2024/Holiday picture.jpg" "Docs/Reports/Q3 report.pdf") > "$W/sums"
  cp "$m/Docs/keep-me.bin" "$W/keep-$name"
  sync; sleep 2
  rm -f "$m/tiny note.txt"
  rm -rf "$m/Photos" "$m/Docs/Reports"
  sync; sleep 2
  detach

  # Keep the disk and its hashes so a failure can be studied elsewhere.
  if [ -n "${KEEP:-}" ]; then mkdir -p "$KEEP"; gzip -1 -c "$img" > "$KEEP/$name.img.gz"; cp "$W/sums" "$KEEP/$name.sums"; fi

  out="$W/out-$name"
  echo "== $fs"
  shasum -a 256 "$img" > "$W/before"
  "$BIN" undelete "$img" --out "$out" | tee "$W/list" | tail -n 40
  shasum -a 256 -c "$W/before" >/dev/null || { echo "FAIL $fs: the disk image was modified"; fail=1; }
  # Several volumes in one disk are saved in volume-N folders.
  root=$(dirname "$(find "$out" -name 'tiny note.txt' | head -1)")
  if [ -n "$root" ] && (cd "$root" && shasum -a 256 -c "$W/sums"); then
    echo "PASS $fs: all deleted files recovered intact"
    # An intact file must not be reported as overwritten.
    if grep -q "now used by other files\|are in use" "$W/list"; then echo "FAIL $fs: intact files rated as damaged"; fail=1; fi
  else
    echo "FAIL $fs"; find "$out" -type f | head -30; fail=1
  fi
  # Lose the partition table (the GPT signature survives, both copies are
  # broken), put the partition back, and let macOS itself mount it.
  lost="$W/lost.img"; cp "$img" "$lost"
  last=$(($(stat -f %z "$lost") / 512 - 1))
  dd if=/dev/zero of="$lost" bs=512 seek=2 count=32 conv=notrunc 2>/dev/null
  dd if=/dev/zero of="$lost" bs=512 seek=$last count=1 conv=notrunc 2>/dev/null
  "$BIN" find-partitions "$lost"
  "$BIN" repair partitions "$lost" --at all --journal "$W/journal-$name" --yes
  attach "$lost"
  sleep 2; diskutil mountDisk "$DEV" >/dev/null || true
  if cmp "$m/Docs/keep-me.bin" "$W/keep-$name"; then
    echo "PASS $fs: lost partition put back and mounted by macOS"
  else
    echo "FAIL $fs: restored partition did not mount"; diskutil list "$DEV"; fail=1
  fi
  detach
  if find "$out" -name keep-me.bin | grep -q .; then echo "FAIL $fs: live file listed as deleted"; fail=1; fi
done
exit $fail
