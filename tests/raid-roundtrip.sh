#!/usr/bin/env bash
# End-to-end check: Linux md builds real arrays, then `diskwitness raid`
# rebuilds them from the disk images alone, also with disks missing. The
# result must equal what the kernel showed, byte for byte.
# Needs root, mdadm, ntfs-3g and zip.
set -euo pipefail
BIN=$(realpath "${BIN:-./target/debug/diskwitness}")
WORK=$(mktemp -d)
MD=/dev/md/dwtest
cleanup() {
  sudo umount "$WORK/mnt" 2>/dev/null || true
  sudo mdadm --stop "$MD" >/dev/null 2>&1 || true
  for l in $(losetup -l -n -O NAME,BACK-FILE | awk -v w="$WORK" 'index($2, w) {print $1}'); do sudo losetup -d "$l"; done
  rm -rf "$WORK"
}
trap cleanup EXIT
mkdir "$WORK/mnt"
sudo modprobe -a raid0 raid1 raid10 raid456
fail=0
check() { if [ "$2" = "$3" ]; then echo "PASS $1"; else echo "FAIL $1"; fail=1; fi; }

# name, level, disks, chunk KiB, layout, metadata, filesystem
while read -r name level n chunk layout meta fs; do
  echo "== $name"
  d="$WORK/$name"; mkdir "$d"; loops=()
  for i in $(seq 1 "$n"); do
    truncate -s 48M "$d/$i.img"
    loops+=("$(sudo losetup --find --show "$d/$i.img")")
  done
  args=(--level="$level" --raid-devices="$n" --metadata="$meta" --run --bitmap=none)
  [ "$level" = 1 ] || args+=(--chunk="$chunk")
  [ "$layout" = - ] || args+=(--layout="$layout")
  sudo mdadm --create "$MD" "${args[@]}" "${loops[@]}" 2>&1 | grep -v '^mdadm: Defaulting' || true
  sudo mdadm --wait "$MD" || true
  if [ "$fs" = ntfs ]; then
    sudo mkntfs -F -Q "$MD" >/dev/null; sudo mount -t ntfs-3g "$MD" "$WORK/mnt"
  else
    sudo mkfs.ext4 -q "$MD"; sudo mount "$MD" "$WORK/mnt"
  fi
  sudo mkdir "$WORK/mnt/Docs"
  for i in $(seq 1 40); do
    head -c $((RANDOM * 20 + 100000)) /dev/urandom > "$WORK/x"
    (cd "$WORK" && rm -f x.zip && zip -q x.zip x)
    sudo cp "$WORK/x.zip" "$WORK/mnt/Docs/file $i.zip"
  done
  head -c 900000 /dev/urandom > "$WORK/lost.bin"
  lost=$(sha256sum < "$WORK/lost.bin")
  sudo cp "$WORK/lost.bin" "$WORK/mnt/Docs/lost.bin"; sync
  sudo rm "$WORK/mnt/Docs/lost.bin"; sync
  sudo umount "$WORK/mnt"
  want=$(sudo cat "$MD" | sha256sum)
  sudo mdadm --stop "$MD" 2>/dev/null
  for l in "${loops[@]}"; do sudo losetup -d "$l"; done
  before=$(cat "$d"/*.img | sha256sum)

  # The hash of the whole array as rebuilt.
  whole() { rm -f "$WORK/out.img"*; "$BIN" image "$1" "$WORK/out.img" >/dev/null 2>&1; sha256sum < "$WORK/out.img"; }
  # Disks are always handed over in the wrong order.
  mapfile -t all < <(ls -r "$d"/*.img)
  "$BIN" raid find "${all[@]}" --save "$d/all.dwraid"
  check "$name: all disks" "$want" "$(whole "$d/all.dwraid")"
  "$BIN" undelete "$d/all.dwraid" --out "$WORK/un" >/dev/null
  check "$name: deleted file recovered" "$lost" "$(sha256sum < "$WORK/un/Docs/lost.bin")"
  rm -rf "$WORK/un"

  case $level in 1|5) gone="1 2 3" ;; 10) gone="1 4" ;; 6) gone="1 3,4 2,5 1,5" ;; *) gone="" ;; esac
  for g in $gone; do
    [ "${g##*,}" -le "$n" ] || continue
    keep=(); for f in "${all[@]}"; do [[ ",$g," == *",$(basename "$f" .img),"* ]] || keep+=("$f"); done
    "$BIN" raid find "${keep[@]}" --save "$d/no$g.dwraid" >/dev/null
    check "$name: without disk $g" "$want" "$(whole "$d/no$g.dwraid")"
  done

  # Metadata 1.0 sits at the end, so the data starts at byte 0 as it does on
  # hardware controllers. Ignore it and work the settings out from the data.
  if [ "$meta" = 1.0 ]; then
    size=$(stat -c %s "$WORK/out.img" 2>/dev/null || echo 0)
    guess() {
      local tag=$1; shift
      if timeout 300 "$BIN" raid find "$@" --ignore-metadata --save "$d/$tag.dwraid"; then
        rm -f "$WORK/out.img"*; "$BIN" image "$d/$tag.dwraid" "$WORK/out.img" >/dev/null 2>&1
        check "$name: settings worked out ($tag)" "$want" "$(head -c "$size" "$WORK/out.img" | sha256sum)"
      else
        check "$name: settings worked out ($tag)" yes no
      fi
    }
    whole "$d/all.dwraid" >/dev/null; size=$(stat -c %s "$WORK/out.img")
    guess worked-out "${all[@]}"
    [ "$level" = 5 ] && guess worked-out-one-missing "${all[@]:1}" --missing 1
  fi
  check "$name: disks unchanged" "$before" "$(cat "$d"/*.img | sha256sum)"
  rm -rf "$d"
done <<'SETS'
raid0 0 3 64 - 1.2 ext4
raid0-data 0 4 128 - 1.0 ntfs
raid1 1 2 64 - 1.2 ntfs
raid5-ls 5 4 64 left-symmetric 1.2 ntfs
raid5-la 5 3 32 left-asymmetric 1.1 ext4
raid5-rs 5 4 128 right-symmetric 0.90 ext4
raid5-ra 5 5 64 right-asymmetric 1.2 ntfs
raid5-data 5 4 64 left-asymmetric 1.0 ntfs
raid6-ls 6 5 64 left-symmetric 1.2 ext4
raid6-ra 6 5 32 right-asymmetric 1.2 ntfs
raid10 10 4 64 n2 1.2 ext4
raid10-odd 10 5 64 n2 1.2 ntfs
SETS
exit $fail
