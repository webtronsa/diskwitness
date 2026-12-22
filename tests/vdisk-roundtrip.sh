#!/usr/bin/env bash
# Virtual machine disks written by QEMU, in every kind DiskWitness reads. Each
# must give back the original disk byte for byte, and a deleted file with it.
set -euo pipefail
BIN=$(realpath "${BIN:-./target/debug/diskwitness}")
W=$(mktemp -d); mkdir "$W/mnt"
trap 'sudo umount "$W/mnt" 2>/dev/null || true; rm -rf "$W"' EXIT
fail=0
ok()  { echo "PASS $1"; }
bad() { echo "FAIL $1"; fail=1; }

# A disk with an NTFS volume, a hole, and a deleted file.
truncate -s 300M "$W/raw"
mkntfs -F -Q "$W/raw" >/dev/null 2>&1
sudo mount -t ntfs-3g -o "loop,uid=$(id -u),gid=$(id -g)" "$W/raw" "$W/mnt"
mkdir "$W/mnt/Docs"
for i in 1 2 3 4 5; do head -c 7000000 /dev/urandom > "$W/mnt/Docs/keep$i.bin"; done
{ yes "text that packs well" || true; } 2>/dev/null | head -c 9000000 > "$W/mnt/Docs/text.txt"
head -c 5000000 /dev/urandom > "$W/mnt/Docs/lost.bin"
want=$(sha256sum < "$W/mnt/Docs/lost.bin")
sync; rm "$W/mnt/Docs/lost.bin"; sync; sudo umount "$W/mnt"
size=$(stat -c %s "$W/raw")

compare() { # name image original
  local before after
  before=$(cat "$(dirname "$2")"/* | sha256sum)
  rm -f "$W/back"
  if ! "$BIN" image "$2" "$W/back" 2> "$W/err"; then bad "$1: not opened"; tail -3 "$W/err"; return; fi
  # Some formats round the size up; the extra must be zeros.
  if cmp -n "$(stat -c %s "$3")" "$3" "$W/back" && [ "$(tail -c +$(( $(stat -c %s "$3") + 1 )) "$W/back" | tr -d '\0' | wc -c)" = 0 ]; then ok "$1"; else bad "$1: contents differ"; fi
  after=$(cat "$(dirname "$2")"/* | sha256sum)
  [ "$before" = "$after" ] || bad "$1: image changed"
}

while read -r name fmt opts; do
  mkdir "$W/$name"
  args=(); [ "$opts" = - ] || args=(-o "$opts")
  qemu-img convert -f raw -O "$fmt" "${args[@]}" "$W/raw" "$W/$name/disk.$fmt"
  compare "$name" "$W/$name/disk.$fmt" "$W/raw"
  rm -rf "${W:?}/$name"
done <<'EOF'
vhd-dynamic vpc subformat=dynamic,force_size=on
vhd-fixed vpc subformat=fixed,force_size=on
vhdx-dynamic vhdx subformat=dynamic
vhdx-fixed vhdx subformat=fixed
vhdx-1m-blocks vhdx subformat=dynamic,block_size=1M
qcow2-v2 qcow2 compat=0.10
qcow2-v3 qcow2 compat=1.1
qcow2-4k-clusters qcow2 cluster_size=4k
qcow2-2m-clusters qcow2 cluster_size=2M
vdi-dynamic vdi -
vdi-fixed vdi static=on
vmdk-one-file vmdk subformat=monolithicSparse
vmdk-flat vmdk subformat=monolithicFlat
vmdk-split vmdk subformat=twoGbMaxExtentSparse
vmdk-split-flat vmdk subformat=twoGbMaxExtentFlat
vmdk-stream vmdk subformat=streamOptimized
EOF

mkdir "$W/packed"
qemu-img convert -c -f raw -O qcow2 "$W/raw" "$W/packed/d.qcow2"
compare "qcow2-compressed" "$W/packed/d.qcow2" "$W/raw"

# Snapshots: later writes in files on top, including zeros over old data.
for f in qcow2 vmdk; do
  mkdir "$W/snap-$f"; cd "$W/snap-$f"
  qemu-img convert -f raw -O $f "$W/raw" base.$f
  qemu-img create -q -f $f -b base.$f -F $f one.$f
  qemu-io -f $f -c 'write -P 0x5a 1M 300k' -c 'write -P 0x11 200M 64k' one.$f >/dev/null
  qemu-img create -q -f $f -b one.$f -F $f two.$f
  qemu-io -f $f -c 'write -P 0x77 1100k 10k' -c 'write -z 60M 2M' two.$f >/dev/null
  qemu-img convert -f $f -O raw two.$f "$W/snap.raw"
  compare "$f with two snapshots" "$W/snap-$f/two.$f" "$W/snap.raw"
  mv base.$f away; "$BIN" image two.$f "$W/no" 2> "$W/err" && bad "$f: missing layer ignored" || { grep -q 'same folder' "$W/err" && ok "$f: says which file is missing" || { bad "$f: unclear message"; cat "$W/err"; }; }
  cd - >/dev/null
done

# A deleted file straight out of a virtual machine disk.
qemu-img convert -f raw -O vmdk "$W/raw" "$W/vm.vmdk"
"$BIN" undelete "$W/vm.vmdk" --out "$W/out" >/dev/null 2>&1
[ "$(sha256sum < "$W/out/Docs/lost.bin")" = "$want" ] && ok "deleted file recovered from a VMDK" || bad "deleted file from a VMDK"

# Files QEMU's own tests use: one Hyper-V machine that was cut off mid-write,
# so its last changes are only in the log, and one made by VMware.
mkdir "$W/log"; cd "$W/log"
S=https://raw.githubusercontent.com/qemu/qemu/v9.2.0/tests/qemu-iotests/sample_images
curl -sfL --retry 3 "$S/iotest-dirtylog-10G-4M.vhdx.bz2" | bunzip2 > dirty.vhdx
cp dirty.vhdx "$W/fixed.vhdx"
qemu-img check -r all "$W/fixed.vhdx" >/dev/null 2>&1 || true
cmp -s dirty.vhdx "$W/fixed.vhdx" && bad "the sample had no pending changes" || ok "sample has pending changes"
qemu-img convert -O raw "$W/fixed.vhdx" "$W/log.raw"
"$BIN" image dirty.vhdx "$W/log.back" 2> "$W/err" || cat "$W/err"
cmp "$W/log.raw" "$W/log.back" && ok "changes waiting in the VHDX log are included" || bad "VHDX log"
rm -f "$W/log.raw" "$W/log.back"; cd - >/dev/null

# Not supported: must say so, not show wrong data.
qemu-img convert -f raw -O qcow2 -o compression_type=zstd -c "$W/raw" "$W/z.qcow2"
"$BIN" image "$W/z.qcow2" "$W/no" 2> "$W/err" && bad "zstd image accepted" || { grep -q 'not supported yet' "$W/err" && ok "unsupported kind refused clearly" || { bad "unclear message"; cat "$W/err"; }; }
"$BIN" repair apply "$W/vm.vmdk" --id all --journal "$W/j" --yes 2> "$W/err" && bad "repair wrote to a virtual disk" || ok "repair refuses virtual disks"
exit $fail
