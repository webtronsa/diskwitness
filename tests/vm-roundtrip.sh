#!/usr/bin/env bash
# Virtual disks written by DiskWitness, checked by QEMU: is the file sound, and
# does it hold the original byte for byte? A single partition is mounted by
# Linux from the new disk. With VBOX=1 the disks are also attached to real
# VirtualBox machines, which are never started.
set -euo pipefail
BIN=$(realpath "${BIN:-./target/debug/diskwitness}")
W=$(mktemp -d); mkdir "$W/mnt"
LOOP=; NBD=
cleanup() {
  sudo umount "$W/mnt" 2>/dev/null || true
  [ -z "$NBD" ] || sudo qemu-nbd -d "$NBD" >/dev/null || true
  sudo dmsetup remove dwbad 2>/dev/null || true
  [ -z "$LOOP" ] || sudo losetup -d "$LOOP" || true
  rm -rf "$W"
}
trap cleanup EXIT
fail=0
ok()  { echo "PASS $1"; }
bad() { echo "FAIL $1"; fail=1; }
check() { if "${@:2}" > "$W/log" 2>&1; then ok "$1"; else bad "$1"; tail -5 "$W/log"; fi; }
refused() { # name, words in the message, command
  if "${@:3}" > "$W/log" 2>&1; then bad "$1: accepted"; elif grep -q "$2" "$W/log"; then ok "$1"; else bad "$1: unclear"; cat "$W/log"; fi
}
# QEMU takes the size of a VHD from its old-style geometry unless told not to.
image() { case $1 in *.vhd) echo "driver=vpc,force_size_calc=current_size,file.driver=file,file.filename=$1" ;; *) echo "driver=${1##*.},file.driver=file,file.filename=$1" ;; esac; }
same() { qemu-img compare --image-opts "driver=raw,file.driver=file,file.filename=$1" "$(image "$2")"; }

# A GPT drive with an EFI partition and an NTFS one, sized like a real drive:
# not a whole number of anything but sectors.
truncate -s $((200 * 1048576 + 512 * 7)) "$W/drive.img"
sfdisk -q "$W/drive.img" <<'S'
label: gpt
start=2048, size=81920, type=U
start=83968, size=300000, type=EBD0A0A2-B9E5-4433-87C0-68B6B72699C7
S
truncate -s $((300000 * 512)) "$W/ntfs"
mkntfs -F -Q -p 83968 -H 255 -S 63 "$W/ntfs" >/dev/null 2>&1
sudo mount -t ntfs-3g -o "loop,uid=$(id -u),gid=$(id -g)" "$W/ntfs" "$W/mnt"
head -c 20000000 /dev/urandom > "$W/mnt/photo.bin"
yes "a plain text" 2>/dev/null | head -c 3000000 > "$W/mnt/text.txt" || true
want=$(cat "$W/mnt/photo.bin" "$W/mnt/text.txt" | sha256sum)
sync; sudo umount "$W/mnt"
dd if="$W/ntfs" of="$W/drive.img" bs=512 seek=83968 conv=notrunc status=none
before=$(sha256sum < "$W/drive.img")

for f in vmdk vdi vhdx vhd; do
  d="$W/whole.$f"
  check "$f: converted and read back" "$BIN" to-vm "$W/drive.img" "$d" --verify
  # QEMU has no check for VHD files.
  [ $f = vhd ] || check "$f: qemu-img check" qemu-img check -f $f "$d"
  check "$f: same contents, says QEMU" same "$W/drive.img" "$d"
  n=$(stat -c %s "$d"); [ "$n" -lt 60000000 ] && ok "$f: empty blocks left out ($n bytes)" || bad "$f: $n bytes"
done
[ "$(sha256sum < "$W/drive.img")" = "$before" ] && ok "source unchanged" || bad "source changed"

# One partition, as a disk that Linux can mount.
sudo modprobe nbd max_part=8 2>/dev/null || true
for f in vmdk vhdx; do
  d="$W/part.$f"
  "$BIN" to-vm "$W/drive.img" "$d" --partition 2 --verify | tee "$W/said"
  grep -q 'data disk' "$W/said" && ok "$f: says it is a data disk" || bad "$f: not said"
  check "$f: partition: qemu-img check" qemu-img check -f $f "$d"
  qemu-img convert -f $f -O raw "$d" "$W/part.raw"
  sfdisk -d "$W/part.raw" | tee "$W/said"
  grep -q 'start= *2048, size= *300000, type=7' "$W/said" && ok "$f: partition table" || bad "$f: partition table"
  cmp -i $((1048576)):0 -n $((300000 * 512)) "$W/part.raw" "$W/ntfs" && ok "$f: partition contents" || bad "$f: partition contents"
  if [ -e /dev/nbd0 ]; then
    NBD=/dev/nbd0; sudo qemu-nbd -r -c $NBD -f $f "$d"; sudo udevadm settle; sleep 1; sudo partprobe $NBD 2>/dev/null || true
    sudo mount -t ntfs-3g -o ro ${NBD}p1 "$W/mnt"
    [ "$(cat "$W/mnt/photo.bin" "$W/mnt/text.txt" | sha256sum)" = "$want" ] && ok "$f: files in the mounted copy" || bad "$f: files"
    sudo umount "$W/mnt"; sudo qemu-nbd -d $NBD >/dev/null; NBD=
  else echo "SKIP $f: no network block device here, not mounted"; fi
done

# A drive with sectors that cannot be read.
LOOP=$(sudo losetup --find --show -r "$W/drive.img")
S=$(sudo blockdev --getsz "$LOOP")
if printf '0 90000 linear %s 0\n90000 8 error\n90008 71992 linear %s 90008\n162000 16 error\n162016 %s linear %s 162016\n' "$LOOP" "$LOOP" $((S - 162016)) "$LOOP" | sudo dmsetup create dwbad --readonly; then
  sudo "$BIN" to-vm /dev/mapper/dwbad "$W/bad.vdi" --verify | tee "$W/said"
  grep -q "unreadable: 4096 bytes at offset $((90000 * 512))" "$W/said" && grep -q "unreadable: 8192 bytes at offset $((162000 * 512))" "$W/said" && ok "bad sectors listed" || bad "bad sectors not listed"
  cp "$W/drive.img" "$W/holes.img"
  dd if=/dev/zero of="$W/holes.img" bs=512 seek=90000 count=8 conv=notrunc status=none
  dd if=/dev/zero of="$W/holes.img" bs=512 seek=162000 count=16 conv=notrunc status=none
  check "zeros there, all else copied" same "$W/holes.img" "$W/bad.vdi"
  [ "$(stat -c %u "$W/bad.vdi")" = "$(id -u)" ] && ok "with sudo, the file belongs to the user" || bad "owner"
  sudo dmsetup remove dwbad
else echo "SKIP bad sectors: no device mapper here"; fi
sudo losetup -d "$LOOP"; LOOP=

# Refusals.
refused "existing file kept" "already exists" "$BIN" to-vm "$W/drive.img" "$W/whole.vdi"
truncate -s 300M "$W/fat.img"; mkfs.vfat -F 32 "$W/fat.img" >/dev/null
LOOP=$(sudo losetup --find --show "$W/fat.img"); sudo mount -o "uid=$(id -u)" "$LOOP" "$W/mnt"
refused "onto the drive being read" "on the drive that is being copied" sudo "$BIN" to-vm "$LOOP" "$W/mnt/a.vdi"
truncate -s 6G "$W/large.img"
refused "FAT32 limit" "4 GB" "$BIN" to-vm "$W/large.img" "$W/mnt/a.vdi"
truncate -s 280M "$W/full.img"; head -c 250M /dev/urandom | dd of="$W/full.img" conv=notrunc status=none
head -c 60M /dev/zero > "$W/mnt/filler"
refused "too little space" "free" "$BIN" to-vm "$W/full.img" "$W/mnt/a.vdi"
refused "drive fills up" "full" "$BIN" to-vm "$W/full.img" "$W/mnt/a.vdi" --try-anyway
[ -e "$W/mnt/a.vdi" ] && bad "unfinished file left behind" || ok "unfinished file removed"
sudo "$BIN" to-vm "$LOOP" "$W/live.vdi" | tee "$W/said"; grep -q 'in use' "$W/said" && ok "says the drive is in use" || bad "in use, not said"
sudo umount "$W/mnt"; sudo losetup -d "$LOOP"; LOOP=

# VMware's own programs cannot be installed here, so this only checks that the
# settings file is changed as it should be.
printf '.encoding = "UTF-8"\nconfig.version = "8"\nvirtualHW.version = "19"\ndisplayName = "Old PC"\nsata0.present = "TRUE"\nsata0:0.present = "TRUE"\nsata0:0.fileName = "own.vmdk"\n' > "$W/pc.vmx"
cp "$W/pc.vmx" "$W/pc.old"
check "VMware: attach" "$BIN" vm attach "$W/whole.vmdk" --app vmware --vm "$W/pc.vmx"
{ cat "$W/pc.old"; printf 'sata0:1.fileName = "%s"\nsata0:1.present = "TRUE"\n' "$W/whole.vmdk"; } | cmp - "$W/pc.vmx" && cmp "$W/pc.old" "$W/pc.vmx.backup1" && ok "VMware: two lines added, backup made" || bad "VMware: settings"
refused "VMware: wrong format" "vmdk" "$BIN" vm attach "$W/whole.vdi" --app vmware --vm "$W/pc.vmx"

if [ "${VBOX:-}" = 1 ]; then
  VBoxManage --version
  info() { VBoxManage showvminfo "$1" --machinereadable; }
  mkdir "$W/vms"
  VBoxManage createvm --name "Old PC" --ostype Linux26_64 --register --basefolder "$W/vms" >/dev/null
  VBoxManage storagectl "Old PC" --name IDE --add ide
  VBoxManage storageattach "Old PC" --storagectl IDE --port 0 --device 0 --type dvddrive --medium emptydrive
  for f in vmdk vdi vhd; do
    check "VirtualBox opens the $f" VBoxManage showmediuminfo disk "$W/whole.$f"
    grep -E 'Format|Capacity' "$W/log" || true
    rm -f "$W/clone.raw"
    check "VirtualBox reads the $f" VBoxManage clonemedium disk "$W/whole.$f" "$W/clone.raw" --format RAW
    check "$f: same contents, says VirtualBox" cmp -n "$(stat -c %s "$W/drive.img")" "$W/drive.img" "$W/clone.raw"
    VBoxManage closemedium disk "$W/clone.raw" >/dev/null 2>&1 || true
    check "VirtualBox: attach the $f" "$BIN" vm attach "$W/whole.$f" --app virtualbox --vm "Old PC"
    info "Old PC" | grep -q "\"SATA-[0-9]*-0\"=\"$W/whole.$f\"" && ok "$f: the machine has it" || { bad "$f: not there"; info "Old PC" | grep -i sata; }
  done
  info "Old PC" | grep -q '"IDE-0-0"="emptydrive"' && ok "its own drive stayed" || bad "own drive"
  refused "the same disk twice" "already attached" "$BIN" vm attach "$W/whole.vdi" --app virtualbox --vm "Old PC"
  # Undo with the commands it gave.
  info "Old PC" | grep "$W/whole.vdi"
  cp "$W/part.vmdk" "$W/undo.vmdk"
  "$BIN" to-vm "$W/drive.img" "$W/undo.vdi" >/dev/null
  "$BIN" vm attach "$W/undo.vdi" --app virtualbox --vm "Old PC" | grep -E "^  '" > "$W/undo.sh"
  cat "$W/undo.sh"; check "undo commands work" bash -e "$W/undo.sh"
  info "Old PC" | grep -q undo.vdi && bad "still attached" || ok "detached again"
  [ -s "$W/undo.vdi" ] && ok "undo keeps the file" || bad "file gone"
  # A new machine, with a name that a shell would trip over.
  odd='New $(touch /tmp/dw-oops) & Co; #1'
  odd=${odd//\//_}
  check "VirtualBox: new machine" "$BIN" vm attach "$W/undo.vdi" --app virtualbox --new "$odd" --memory 1024 --folder "$W/vms"
  info "$odd" | grep -E '^(name|memory|firmware|ostype|cableconnected1)=|undo.vdi' | tee "$W/said"
  grep -qi 'firmware="EFI' "$W/said" && grep -q 'undo.vdi' "$W/said" && grep -q 'memory=1024' "$W/said" && ok "UEFI, memory and disk" || bad "new machine settings"
  refused "a name that is taken" "already a virtual machine" "$BIN" vm attach "$W/undo.vdi" --app virtualbox --new "Old PC"
  "$BIN" vm list | tee "$W/said"
  grep -q 'off      Old PC' "$W/said" && ok "machines listed" || bad "machines listed"
  "$BIN" vm list --json | jq -e '.[0].machines | length == 2' >/dev/null && ok "list as JSON" || bad "JSON"
  # A machine that sleeps must be left alone. Nothing here can be started, so
  # a saved state is made up.
  head -c 100 /dev/zero > "$W/x.sav"
  if VBoxManage adoptstate "Old PC" "$W/x.sav" >/dev/null 2>&1; then
    "$BIN" to-vm "$W/drive.img" "$W/more.vdi" >/dev/null
    refused "a sleeping machine" "not fully shut down" "$BIN" vm attach "$W/more.vdi" --app virtualbox --vm "Old PC"
  fi
fi
exit $fail
