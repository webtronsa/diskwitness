#!/usr/bin/env bash
# Convert, resize and move partitions on real disks:
#   1. every change on NTFS, FAT32, exFAT and ext4 volumes, on GPT and MBR,
#      checked with each filesystem's own checker and file hashes, then undone;
#   2. everything that must be refused, writing nothing;
#   3. a real (loop) device, mounted straight after a move;
#   4. the program killed at many of its writes and flushes, then finished or
#      undone, with all files intact.
# Needs root plus jq, gdisk, ntfs-3g, dosfstools, exfatprogs, cryptsetup and
# strace. On Windows it tests a virtual drive instead.
set -euo pipefail
if [ "${OS:-}" = Windows_NT ]; then
  exec powershell -NoProfile -ExecutionPolicy Bypass -File "$(cygpath -w "$(dirname "$0")/partition-changes.ps1")"
fi
BIN=$(readlink -f "${BIN:-./target/debug/diskwitness}")
W=$(mktemp -d)
LOOP=
trap 'code=$?; [ $code = 0 ] || echo "stopped at line $LINENO: $BASH_COMMAND"; sudo umount "$W/mnt" 2>/dev/null || true; [ -n "$LOOP" ] && sudo losetup -d "$LOOP" 2>/dev/null || true; sudo rm -rf "$W"' EXIT
cd "$W"
mkdir mnt
die() { echo "FAIL: $*"; exit 1; }
M=$((1024 * 1024))
declare -A TYPE=([ntfs]=ntfs-3g [fat32]=vfat [exfat]=exfat [ext4]=ext4)

table() { sfdisk -J "$1" | jq -c '[.partitiontable.partitions[] | [.start, .size]] | sort'; }
place() { sfdisk -J "$1" | jq -r ".partitiontable.partitions[$(($2 - 1))] | \"\(.start) \(.size)\""; }
loop() { LOOP=$(sudo losetup --find --show ${4:-} --offset "$2" --sizelimit "$3" "$1"); }
unloop() { # ntfs-3g may hold it a moment longer than umount says
  sudo losetup -d "$LOOP"
  for _ in $(seq 100); do [ -e "/sys/block/$(basename "$LOOP")/loop/backing_file" ] || break; sleep 0.2; done
  LOOP=
}

format() { # image, start sector, sectors, filesystem, sums file
  loop "$1" $(($2 * 512)) $(($3 * 512))
  case $4 in
    ntfs) sudo mkntfs -Q -F -L Data -p "$2" -H 255 -S 63 "$LOOP" ;;
    fat32) sudo mkfs.vfat -F 32 -s 1 -h "$2" -n DATA "$LOOP" ;;
    exfat) sudo mkfs.exfat -L Data "$LOOP" ;;
    ext4) sudo mkfs.ext4 -q -L Data "$LOOP" ;;
  esac >/dev/null
  sudo mount -t "${TYPE[$4]}" "$LOOP" mnt
  sudo mkdir -p mnt/Documents/deep mnt/many
  head -c 9000000 /dev/urandom | sudo tee mnt/Documents/large.bin >/dev/null
  head -c 70000 /dev/urandom | sudo tee mnt/Documents/deep/small.bin >/dev/null
  for i in $(seq 1 60); do head -c $((i * 331)) /dev/urandom | sudo tee "mnt/many/file $i" >/dev/null; done
  # Fill most of the rest, so that data lies all over the volume.
  head -c $(($(df --output=avail -B1 mnt | tail -1) * 8 / 10)) /dev/urandom | sudo tee mnt/fill.bin >/dev/null
  (cd mnt && sudo find . -type f -print0 | sort -z | sudo xargs -0 sha256sum) > "$5"
  sudo umount mnt
  unloop
}

volume_ok() { # image, start sector, sectors of the partition, filesystem, sums file
  # NTFS keeps a spare of its first sector in the partition's last one.
  [ "$4" != ntfs ] || cmp -i $(($2 * 512)):$((($2 + $3 - 1) * 512)) -n 512 "$1" "$1" || die "NTFS spare boot sector"
  loop "$1" $(($2 * 512)) $(($3 * 512)) -r
  case $4 in
    ntfs) sudo ntfsfix -n "$LOOP" ;;
    fat32) sudo fsck.vfat -n "$LOOP" ;;
    exfat) sudo fsck.exfat -n "$LOOP" ;;
    ext4) sudo e2fsck -fn "$LOOP" ;;
  esac >fsck.log 2>&1 || { cat fsck.log; die "$4 checker finds errors"; }
  ! grep -qiE 'differ|corrupt|mismatch|FAILED' fsck.log || { cat fsck.log; die "$4 checker complains"; }
  sudo mount -t "${TYPE[$4]}" -o ro "$LOOP" mnt
  (cd mnt && sudo sha256sum -c --quiet "$W/$5") || die "$4: files changed"
  sudo umount mnt
  unloop
}

table_ok() { # image, gpt or dos
  [ "$(sfdisk -J "$1" | jq -r .partitiontable.label)" = "$2" ] || die "not a $2 table"
  sfdisk --verify "$1" >verify.log 2>&1 || { cat verify.log; die "sfdisk --verify"; }
  [ "$2" = dos ] || { sgdisk -v "$1" | tee verify.log | grep -q "No problems found" || { cat verify.log; die "sgdisk -v"; }; }
}

# Three partitions: a neighbour, the one that changes, another neighbour.
make_disk() { # image, label, filesystem
  rm -f "$1"; truncate -s 260M "$1"
  local swap=S; [ "$2" = dos ] && swap=82
  printf 'label: %s\nstart=2048, size=8MiB, type=%s\nstart=131072, size=50MiB\nstart=491520, size=8MiB, type=%s\n' "$2" $swap $swap | sfdisk -q "$1"
  local ty; case "$2.$3" in gpt.ext4) ty=0FC63DAF-8483-4772-8E79-3D69D8477DE4 ;; gpt.*) ty=EBD0A0A2-B9E5-4433-87C0-68B6B72699C7 ;; dos.ext4) ty=83 ;; dos.fat32) ty=c ;; *) ty=7 ;; esac
  sfdisk -q --part-type "$1" 2 $ty
  for s in 2048 491520; do
    loop "$1" $((s * 512)) $((8 * M)); sudo mkswap "$LOOP" >/dev/null; unloop
    head -c 4000000 /dev/urandom | dd of="$1" bs=1M seek=$((s / 2048 + 1)) conv=notrunc status=none
  done
  format "$1" 131072 102400 "$3" "$1.sums"
}
neighbours_ok() { # changed image, original
  for s in 2048 491520; do cmp -i $((s * 512)) -n $((8 * M)) "$1" "$2" || die "a neighbour changed"; done
}
# After undo, everything but free space is as before.
undone_ok() { # image, original
  cmp -n $M "$1" "$2" || die "undo: the start of the disk differs"
  cmp -i $((259 * M)) "$1" "$2" || die "undo: the end of the disk differs"
  cmp -i $((64 * M)) -n $((50 * M)) "$1" "$2" || die "undo: the partition differs"
  neighbours_ok "$1" "$2"
}
# Every byte that a change without a copy altered must be in its journal.
only_journaled() { # changed image, image before, journal
  head -1 "$3" | cut -c10- | jq -r '.change.stages[].write[] | "\(.offset) \(.offset + (.new | length) / 2)"' >ranges
  [ -s ranges ] || die "no writes in the journal"
  { cmp -l "$1" "$2" || true; } | awk 'NR == FNR { from[NR] = $1; to[NR] = $2; n = NR; next }
    { ok = 0; for (i = 1; i <= n; i++) if ($1 > from[i] && $1 <= to[i]) ok = 1; if (!ok) { print "byte", $1; exit 1 } }' ranges - || die "a write is missing from the journal"
}
repair() { "$BIN" repair "$@" >out.log 2>&1 || { cat out.log; die "repair $*"; }; }
refused() { # expected words, arguments
  local want=$1; shift
  sha256sum disk.img >before.sha
  if "$BIN" repair "$@" --journal jr --yes >out.log 2>&1; then cat out.log; die "accepted: $*"; fi
  grep -qi -- "$want" out.log || { cat out.log; die "refused for another reason: $*"; }
  sha256sum -c --quiet before.sha || die "a refusal wrote to the disk: $*"
}

echo "== 1. changes, checks and undo"
for label in gpt dos; do
  for fs in ntfs fat32 exfat ext4; do
    make_disk disk.img $label $fs
    cp --sparse=always disk.img orig.img
    volume_ok disk.img 131072 102400 $fs disk.img.sums
    if "$BIN" repair move disk.img --partition 2 --to $((70 * M)) --journal j0 >out.log 2>&1; then die "moved without --yes"; fi
    grep -q "nothing written" out.log || { cat out.log; die "no preview"; }
    cmp disk.img orig.img || die "the preview wrote"
    # Overlapping (up and down), touching, and far away.
    for to in 67 61 14 180 100; do
      rm -rf j
      repair move disk.img --partition 2 --to $((to * M)) --journal j --yes
      [ "$(place disk.img 2)" = "$((to * 2048)) 102400" ] || die "$label $fs: at $(place disk.img 2), not $to MiB"
      table_ok disk.img $label
      volume_ok disk.img $((to * 2048)) 102400 $fs disk.img.sums
      neighbours_ok disk.img orig.img
      if [ $fs = fat32 ] || [ $fs = ntfs ]; then
        hidden=$(od -An -tu4 -j $((to * M + 28)) -N4 disk.img | tr -d ' ')
        [ "$hidden" = $((to * 2048)) ] || die "$fs: boot sector says $hidden"
      fi
      "$BIN" repair check disk.img | grep -q "No repairable damage" || die "repair check finds damage"
      repair undo j/*.journal --yes
      undone_ok disk.img orig.img
      volume_ok disk.img 131072 102400 $fs disk.img.sums
    done
    echo "PASS: $label $fs: moved to five places and back, files and checker fine"
    rm -rf j
    # A move overwrites the free space it goes to, and undo does not bring that
    # back: the partition's data stays behind there. This is all that differs.
    cmp -i $((14 * M)):$((64 * M)) -n $((50 * M)) disk.img orig.img || die "free space at 14 MiB is not the copy the move there left behind"
    # So everything below is compared with the disk as it is now, every byte.
    cp --sparse=always disk.img before.img
    repair resize disk.img --partition 2 --size max --journal j --yes
    only_journaled disk.img before.img j/*.journal
    [ "$(place disk.img 2)" = "131072 360448" ] || die "grown to $(place disk.img 2)"
    table_ok disk.img $label; volume_ok disk.img 131072 360448 $fs disk.img.sums
    repair resize disk.img --partition 2 --size 60MiB --journal j2 --yes
    [ "$(place disk.img 2)" = "131072 122880" ] || die "cut to $(place disk.img 2)"
    table_ok disk.img $label; volume_ok disk.img 131072 122880 $fs disk.img.sums
    refused "is not supported" resize disk.img --partition 2 --size $((40 * M))
    refused "only room" resize disk.img --partition 2 --size $((177 * M))
    # A partition bigger than its volume moves as a whole.
    cp --sparse=always disk.img half.img
    for to in 69 170; do
      rm -rf j3
      repair move disk.img --partition 2 --to ${to}MiB --journal j3 --yes
      table_ok disk.img $label; volume_ok disk.img $((to * 2048)) 122880 $fs disk.img.sums; neighbours_ok disk.img orig.img
      repair undo j3/*.journal --yes
      cmp -i $((64 * M)) -n $((60 * M)) disk.img half.img || die "undo of moving a grown partition"
      table_ok disk.img $label; volume_ok disk.img 131072 122880 $fs disk.img.sums
    done
    # The moves used free space, so only the partition itself is compared.
    repair resize disk.img --partition 2 --size min --journal j4 --yes
    table_ok disk.img $label; volume_ok disk.img 131072 "$(place disk.img 2 | cut -d' ' -f2)" $fs disk.img.sums
    repair undo j4/*.journal --yes; rm -rf j3 j4
    cp --sparse=always half.img disk.img
    repair undo j2/*.journal --yes; repair undo j/*.journal --yes
    rm -rf j2; cmp disk.img before.img || die "undo of resize is not exact"
    other=dos; to=mbr; [ $label = dos ] && { other=gpt; to=gpt; }
    rm -rf j
    repair convert disk.img --to $to --journal j --yes
    [ "$(table disk.img)" = "$(table orig.img)" ] || die "converted table: $(table disk.img)"
    only_journaled disk.img before.img j/*.journal
    table_ok disk.img $other; volume_ok disk.img 131072 102400 $fs disk.img.sums; neighbours_ok disk.img orig.img
    cp --sparse=always disk.img half.img
    repair convert disk.img --to ${label/dos/mbr} --journal j2 --yes
    [ "$(table disk.img)" = "$(table orig.img)" ] || die "converted back: $(table disk.img)"
    table_ok disk.img $label; volume_ok disk.img 131072 102400 $fs disk.img.sums
    repair undo j2/*.journal --yes; cmp disk.img half.img || die "undo of the second conversion"
    repair undo j/*.journal --yes; cmp disk.img before.img || die "undo of the first conversion"
    rm -rf j j2
    echo "PASS: $label $fs: resized and converted there and back, undo exact"
  done
done

echo "== grown partition: the volume's own system can use the space"
make_disk disk.img gpt ext4
repair resize disk.img --partition 2 --size max --journal jg --yes
loop disk.img $((64 * M)) $((176 * M)); sudo e2fsck -fp "$LOOP" >/dev/null; sudo resize2fs "$LOOP" >/dev/null 2>&1; unloop
volume_ok disk.img 131072 360448 ext4 disk.img.sums
if "$BIN" repair undo jg/*.journal --yes >out.log 2>&1; then die "undo cut off a volume that had grown"; fi
grep -q "no longer fit" out.log || { cat out.log; die "wrong reason"; }
echo "PASS: undo refuses to cut off a volume that has grown"

echo "== logical partitions become ordinary ones"
truncate -s 200M logical.img
printf 'label: dos\nstart=2048, size=60MiB, type=7\nstart=124928, size=130MiB, type=5\nstart=126976, size=50MiB, type=c\nstart=231424, size=50MiB, type=83\n' | sfdisk -q logical.img
format logical.img 2048 122880 ntfs l1; format logical.img 126976 102400 fat32 l2; format logical.img 231424 102400 ext4 l3
cp --sparse=always logical.img orig.img
repair convert logical.img --to gpt --journal jl --yes
[ "$(table logical.img)" = "[[2048,122880],[126976,102400],[231424,102400]]" ] || die "logical: $(table logical.img)"
table_ok logical.img gpt
volume_ok logical.img 2048 122880 ntfs l1; volume_ok logical.img 126976 102400 fat32 l2; volume_ok logical.img 231424 102400 ext4 l3
repair undo jl/*.journal --yes; cmp logical.img orig.img || die "logical: undo"
echo "PASS: logical partitions converted, undo exact"

echo "== 2. refusals"
damage() { # words, filesystem, command run on the partition's loop device
  make_disk disk.img gpt $2
  loop disk.img $((64 * M)) $((50 * M)); sudo sh -c "$3" sh "$LOOP" >damage.log 2>&1 || { cat damage.log; die "$3"; }; unloop
  refused "$1" move disk.img --partition 2 --to $((70 * M))
  refused "$1" move disk.img --partition 2 --to $((180 * M))
  refused "$1" resize disk.img --partition 2 --size max
  refused "$1" convert disk.img --to mbr
  echo "PASS: refused: $2, $1"
}
damage "not closed cleanly" ntfs 'ntfsfix "$1"'
damage "not closed cleanly" ext4 'debugfs -w -R "ssv state 0" "$1"'
damage "not closed cleanly" ext4 'debugfs -w -R "feature +needs_recovery" "$1"'
damage "not closed cleanly" exfat 'printf "\002" | dd of="$1" bs=1 seek=106 conv=notrunc'
damage "not closed cleanly" fat32 'printf "\001" | dd of="$1" bs=1 seek=65 conv=notrunc'
damage "file table differ" fat32 'printf "x" | dd of="$1" bs=1 seek=$((32 * 512 + 40000)) conv=notrunc'
damage "damaged" ntfs 'dd if=/dev/zero of="$1" bs=4096 seek=4 count=1 conv=notrunc'
damage "LUKS" ext4 'printf pass | cryptsetup luksFormat -q --pbkdf-force-iterations 1000 --pbkdf pbkdf2 "$1" -'
damage "BitLocker" ntfs 'printf -- "-FVE-FS-" | dd of="$1" bs=1 seek=3 conv=notrunc'
damage "no intact volume" ext4 'head -c 9000000 /dev/urandom > "$1"'
make_disk disk.img gpt ntfs
refused "does not fit" move disk.img --partition 2 --to $((8 * M))
refused "does not fit" move disk.img --partition 2 --to $((200 * M))
refused "multiple of 1 MiB" move disk.img --partition 2 --to $((70 * M + 512))
refused "no partition 7" move disk.img --partition 7 --to $((70 * M))
printf '\377' | dd of=disk.img bs=1 seek=1100 conv=notrunc status=none
refused "repair check" move disk.img --partition 2 --to $((70 * M))
echo "PASS: refused: wrong places and a damaged table"

echo "== 3. a device"
make_disk disk.img gpt ext4
cp --sparse=always disk.img orig.img
LOOP=$(sudo losetup --find --show --partscan disk.img); sudo udevadm settle
if "$BIN" repair move disk.img --partition 2 --to $((70 * M)) --journal jd --yes >out.log 2>&1; then die "changed an image that is attached"; fi
grep -q "loop device" out.log || { cat out.log; die "wrong reason"; }
sudo mount -o ro "${LOOP}p2" mnt
if sudo "$BIN" repair move "$LOOP" --partition 2 --to $((70 * M)) --journal jd --yes >out.log 2>&1; then die "moved a mounted volume"; fi
grep -q "in use" out.log || { cat out.log; die "wrong reason"; }
sudo umount mnt
sudo swapon "${LOOP}p1"
if sudo "$BIN" repair convert "$LOOP" --to mbr --journal jd --yes >out.log 2>&1; then die "changed a disk with swap in use"; fi
sudo swapoff "${LOOP}p1"
if sudo "$BIN" repair move "${LOOP}p2" --partition 1 --to $((70 * M)) --journal jd --yes >out.log 2>&1; then die "accepted a partition as a disk"; fi
grep -q "whole disk" out.log || { cat out.log; die "wrong reason"; }
cmp disk.img orig.img || die "a refusal wrote to the device"
for to in 67 180; do
  sudo rm -rf jd
  sudo "$BIN" repair move "$LOOP" --partition 2 --to $((to * M)) --journal jd --yes | tee out.log
  ! grep -q "still uses the old" out.log || die "the system did not take the new table"
  sudo udevadm settle
  [ "$(cat /sys/class/block/"$(basename "$LOOP")"p2/start)" = $((to * 2048)) ] || die "the system uses the old place"
  sudo mount -o ro "${LOOP}p2" mnt; (cd mnt && sudo sha256sum -c --quiet "$W/disk.img.sums") || die "files"; sudo umount mnt
  sudo "$BIN" repair undo jd/*.journal --yes >/dev/null; sudo udevadm settle
  undone_ok disk.img orig.img
done
# Files change after a move: undo would lose them.
sudo rm -rf jd
sudo "$BIN" repair move "$LOOP" --partition 2 --to $((67 * M)) --journal jd --yes >/dev/null; sudo udevadm settle
sudo mount "${LOOP}p2" mnt; echo new | sudo tee mnt/new.txt >/dev/null; sudo umount mnt
if sudo "$BIN" repair undo jd/*.journal --yes >out.log 2>&1; then die "undo dropped a new file"; fi
sudo mount -o ro "${LOOP}p2" mnt; grep -q new mnt/new.txt || die "new file"; sudo umount mnt
unloop
echo "PASS: device: busy ones refused, moved partitions usable at once"

echo "== 4. killed at many points"
# Runs the program and kills it as it enters the given write or flush.
killed() { # call, number, arguments
  local call=$1 n=$2 code=0; shift 2
  strace -f -qq -o /dev/null -e "trace=$call" -e "inject=$call:signal=SIGKILL:when=$n" "$BIN" repair "$@" >out.log 2>&1 || code=$?
  [ $code = 137 ]
}
journal() { "$BIN" repair resume j/*.journal 2>&1 || true; }
kills=0
interrupt() { # name, filesystem, new start in MiB (or "same"), new sectors, arguments
  local name=$1 fs=$2 to=$3 size=$4; shift 4
  local at=$to; [ "$to" = same ] && at=64
  cp --sparse=always orig.img disk.img; rm -rf j
  strace -f -qq -o calls -e trace=write,fsync "$BIN" repair "$@" --journal j --yes >/dev/null 2>&1 || die "$name does not run"
  cmp -s disk.img orig.img && die "$name changed nothing"
  local after newlabel; after=$(table disk.img); newlabel=$(sfdisk -J disk.img | jq -r .partitiontable.label)
  local turn=0 call total step n
  for call in write fsync; do
    total=$(grep -c "$call(" calls)
    step=$((total / 8 + 1))
    for ((n = 1 + turn % 2; n <= total; n += step)); do
      turn=$((turn + 1))
      cp --sparse=always orig.img disk.img; rm -rf j
      killed $call $n "$@" --journal j --yes || die "$name was not killed at $call $n of $total"
      kills=$((kills + 1))
      if ! ls j/*.journal >/dev/null 2>&1 || journal | grep -q "not a complete partition journal"; then
        cmp disk.img orig.img || die "$name: changed without a journal"
        continue
      fi
      # The table must be readable, and the volume never offered half-moved.
      sfdisk -J disk.img >/dev/null || die "$name: no table after $call $n"
      local how=resume other=undo
      [ $((turn % 2)) = 0 ] && { how=undo; other=resume; }
      # Every third time, kill the rescue as well and turn round.
      if [ $((turn % 3)) = 0 ] && killed fsync $((2 + turn % 5)) $how j/*.journal --yes; then
        kills=$((kills + 1)); [ $((turn % 2)) = 0 ] || { how=$other; }
      fi
      if ! "$BIN" repair $how j/*.journal --yes >out.log 2>&1; then
        # Only because the last write had finished everything already.
        grep -qE "already (complete|undone)|was undone" out.log || { cat out.log; die "$name: $how after $call $n"; }
      fi
      if journal | grep -q "state: complete"; then
        [ "$(table disk.img)" = "$after" ] || die "$name: wrong table after $call $n"
        table_ok disk.img "$newlabel"
        volume_ok disk.img $((at * 2048)) "$size" "$fs" disk.img.sums; neighbours_ok disk.img orig.img
      else
        journal | grep -q "state: undone" || die "$name: neither complete nor undone after $call $n"
        undone_ok disk.img orig.img
        volume_ok disk.img 131072 102400 "$fs" disk.img.sums
      fi
    done
  done
  echo "PASS: $name: killed at many points, always finished or undone"
}
for fs in ntfs fat32 exfat ext4; do
  label=gpt; [ $fs = fat32 ] || [ $fs = ext4 ] && label=dos
  make_disk disk.img $label $fs
  cp --sparse=always disk.img orig.img
  interrupt "$label $fs up 5 MiB" $fs 69 102400 move disk.img --partition 2 --to $((69 * M))
  interrupt "$label $fs down 7 MiB" $fs 57 102400 move disk.img --partition 2 --to $((57 * M))
  interrupt "$label $fs far" $fs 180 102400 move disk.img --partition 2 --to $((180 * M))
  interrupt "$label $fs resize" $fs same 360448 resize disk.img --partition 2 --size max
  to=mbr; [ $label = dos ] && to=gpt
  interrupt "$label $fs convert" $fs same 102400 convert disk.img --to $to
done
[ $kills -gt 150 ] || die "only $kills kills"
echo "PASS: killed $kills times without losing a file"
