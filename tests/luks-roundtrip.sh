#!/usr/bin/env bash
# Linux encryption (LUKS) and logical volumes (LVM), made by cryptsetup and
# lvm2. Every byte must match what Linux itself decrypts.
set -euo pipefail
BIN=$(realpath "${BIN:-./target/debug/diskwitness}")
W=$(mktemp -d); fail=0; L=""
cleanup() { sudo umount "$W/mnt" 2>/dev/null || true; sudo vgchange -an dwvg >/dev/null 2>&1 || true; sudo cryptsetup close dwl 2>/dev/null || true; [ -z "$L" ] || sudo losetup -d "$L" 2>/dev/null || true; rm -rf "$W"; }
trap cleanup EXIT
ok()  { echo "PASS $1"; }
bad() { echo "FAIL $1"; fail=1; }
printf 'correct horse 7' > "$W/pass"; printf 'something else' > "$W/wrong"; head -c 64 /dev/urandom > "$W/key.bin"
FAST="--pbkdf-memory 32768 --pbkdf-force-iterations 4"
OLD="--pbkdf-force-iterations 2000"
make() { # name, cryptsetup options…
  local n=$1; shift
  rm -f "$W/$n.img"; truncate -s 48M "$W/$n.img"
  sudo cryptsetup luksFormat -q "$@" "$W/$n.img" "$W/pass"
  sudo cryptsetup open --key-file "$W/pass" "$W/$n.img" dwl
  head -c 20000000 /dev/urandom | sudo dd of=/dev/mapper/dwl bs=1M conv=notrunc status=none; sync
  sudo cat /dev/mapper/dwl > "$W/$n.plain"; sudo cryptsetup close dwl
}
same() { # name, key file, label
  rm -f "$W/out"*; before=$(sha256sum < "$W/$1.img")
  if "$BIN" --unlock "$2" image "$W/$1.img" "$W/out" > "$W/log" 2>&1 && cmp -n "$(stat -c %s "$W/$1.plain")" "$W/$1.plain" "$W/out"; then ok "$3"; else bad "$3"; tail -3 "$W/log"; fi
  [ "$before" = "$(sha256sum < "$W/$1.img")" ] || bad "$3: image changed"
}
test_kind() { local n=$1; make "$@"; same "$n" "$W/pass" "$n"; "$BIN" bitlocker "$W/$n.img" | head -1; }
test_kind luks1-xts --type luks1 $OLD
test_kind luks1-essiv-sha1 --type luks1 --cipher aes-cbc-essiv:sha256 --key-size 256 --hash sha1 $OLD
test_kind luks1-plain-sha512 --type luks1 --cipher aes-cbc-plain64 --key-size 128 --hash sha512 $OLD
test_kind luks2-argon2id --type luks2 --pbkdf argon2id $FAST
test_kind luks2-argon2i-4k --type luks2 --pbkdf argon2i $FAST --sector-size 4096
test_kind luks2-pbkdf2 --type luks2 --pbkdf pbkdf2 $OLD --key-size 256
if "$BIN" --unlock "$W/wrong" bitlocker "$W/luks2-pbkdf2.img" >/dev/null 2>&1; then bad "wrong passphrase refused"; else ok "wrong passphrase refused"; fi

n=luks2-argon2id
sudo cryptsetup luksAddKey -q $FAST --key-file "$W/pass" "$W/$n.img" "$W/key.bin"
same $n "$W/key.bin" "second key slot, binary key file"
dd if=/dev/urandom of="$W/$n.img" bs=1 seek=4100 count=200 conv=notrunc status=none
same $n "$W/pass" "damaged first header: second copy used"
"$BIN" --unlock "$W/pass" bitlocker "$W/luks1-xts.img" | grep -q "the key fits" && ok "checking a key" || bad "checking a key"

# The usual Linux laptop: LVM inside LUKS inside a partition, one deleted file.
truncate -s 400M "$W/disk.img"
printf 'label: gpt\nstart=2048, size=100000\nstart=104448, size=700000\n' | sfdisk -q "$W/disk.img"
L=$(sudo losetup --find --show --partscan "$W/disk.img"); sleep 1
sudo cryptsetup luksFormat -q --type luks2 $FAST "${L}p2" "$W/pass"; sudo cryptsetup open --key-file "$W/pass" "${L}p2" dwl
sudo pvcreate -q /dev/mapper/dwl; sudo vgcreate -q dwvg /dev/mapper/dwl
sudo lvcreate -qy -L 64M -n swap dwvg; sudo lvcreate -qy -L 160M -n home dwvg
sudo mkfs.ext4 -q /dev/dwvg/home; mkdir "$W/mnt"; sudo mount /dev/dwvg/home "$W/mnt"; sudo chown "$(id -u)" "$W/mnt"
mkdir "$W/mnt/work"; head -c 700000 /dev/urandom > "$W/mnt/work/thesis.odt"; want=$(sha256sum < "$W/mnt/work/thesis.odt")
# The folder is on the disk in $L, below LVM, encryption and a partition.
if "$BIN" carve "$L" "$W/mnt/out" >"$W/log" 2>&1 || ! grep -q "drive being recovered" "$W/log" || [ -e "$W/mnt/out" ]; then bad "saving onto the drive being recovered"; else ok "saving onto the drive being recovered is refused"; fi
sudo "$BIN" info "$L" >/dev/null && ok "that drive can still be read" || bad "reading that drive"
sync; sleep 1; rm "$W/mnt/work/thesis.odt"; sync; sudo umount "$W/mnt"
sudo vgchange -an dwvg >/dev/null; sudo cryptsetup close dwl; sudo losetup -d "$L"; L=""
"$BIN" undelete "$W/disk.img" >"$W/log" 2>&1 || true; grep -q thesis "$W/log" && bad "locked disk shows names" || ok "locked disk shows nothing"
"$BIN" --unlock "$W/pass" info "$W/disk.img" | tee "$W/log"
grep -q "dwvg/home" "$W/log" && ok "logical volume listed" || bad "logical volume listed"
"$BIN" --unlock "$W/pass" undelete "$W/disk.img" --out "$W/found" 2>/dev/null | tail -3
[ "$(find "$W/found" -name thesis.odt -exec sha256sum {} + | cut -d' ' -f1)" = "${want%% *}" ] && ok "deleted file recovered from LVM in LUKS" || bad "deleted file recovered from LVM in LUKS"
exit $fail
