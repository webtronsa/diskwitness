#!/usr/bin/env bash
# Pretend USB sticks built by the kernel's device mapper, honest and fake. The
# test must tell them apart and leave the contents exactly as they were.
set -euo pipefail
BIN=$(realpath "${BIN:-./target/debug/diskwitness}")
W=$(mktemp -d); N=dwfake
cleanup() {
  sudo umount "$W/mnt" 2>/dev/null || true
  sudo dmsetup remove --retry $N 2>/dev/null || true
  for l in $(losetup -l -n -O NAME,BACK-FILE | awk -v w="$W" 'index($2, w) {print $1}'); do sudo losetup -d "$l"; done
  sudo rm -rf "$W"
}
trap cleanup EXIT
mkdir "$W/mnt"; fail=0
ok()  { echo "PASS $1"; }
bad() { echo "FAIL $1"; fail=1; }
MB=2048 # sectors

# name, real MB; the table comes on standard input, with @ for the real space
stick() {
  head -c "$2M" /dev/urandom > "$W/real"
  L=$(sudo losetup --find --show "$W/real")
  sed "s|@|$L|" | sudo dmsetup create $N
  sudo dmsetup mknodes >/dev/null 2>&1 || true
  before=$(sha256sum < "$W/real")
}
drop() { sudo dmsetup remove --retry $N; sync; sudo losetup -d "$L"; }
check() { # name, verdict, lowest and highest real MB accepted
  sudo "$BIN" capacity /dev/mapper/$N --journal "$W/j" --yes > "$W/out" 2>"$W/err" || { bad "$1: failed"; cat "$W/err"; }
  cat "$W/out"
  local real; real=$(sed -n 's/^real bytes: //p' "$W/out")
  grep -q "^$2" "$W/out" && ok "$1: $2" || bad "$1: expected $2"
  [ "${real:-0}" -ge $(($3 * 1048576)) ] && [ "${real:-0}" -le $(($4 * 1048576)) ] && ok "$1: real size" || bad "$1: real size $real"
  drop
  [ "$(sha256sum < "$W/real")" = "$before" ] && ok "$1: contents put back" || bad "$1: contents changed"
}

stick honest 300 <<< "0 $((300 * MB)) linear @ 0"
check "honest stick" GENUINE 300 300

stick wrap 64 < <(for i in $(seq 0 15); do echo "$((i * 64 * MB)) $((64 * MB)) linear @ 0"; done)
check "1 GB stick that wraps at 64 MB" FAKE 64 64

stick lost 100 <<EOF
0 $((100 * MB)) linear @ 0
$((100 * MB)) $((900 * MB)) zero
EOF
check "1 GB stick that loses writes past 100 MB" FAKE 99 100

stick error 50 <<EOF
0 $((50 * MB)) linear @ 0
$((50 * MB)) $((450 * MB)) error
EOF
check "500 MB stick that refuses writes past 50 MB" FAKE 49 50

# Saving what is really there, and refusing a stick in use.
stick save 40 <<EOF
0 $((40 * MB)) linear @ 0
$((40 * MB)) $((200 * MB)) zero
EOF
sudo "$BIN" image /dev/mapper/$N "$W/copy" --limit $((40 * 1048576)) >/dev/null 2>&1
sudo cmp "$W/copy" "$W/real" && ok "only the real part copied" || bad "copy of the real part"
sudo mkfs.vfat -F 32 /dev/mapper/$N >/dev/null; sudo mount /dev/mapper/$N "$W/mnt"
sudo "$BIN" capacity "$(realpath /dev/mapper/$N)" --journal "$W/j" --yes 2>"$W/err" && bad "tested a mounted stick" || { grep -q unmount "$W/err" && ok "refuses a stick in use" || { bad "unclear message"; cat "$W/err"; }; }
sudo umount "$W/mnt"
sudo "$BIN" capacity /dev/mapper/$N --journal "$W/j" 2>/dev/null && bad "wrote without --yes" || ok "nothing written without --yes"
drop
exit $fail
