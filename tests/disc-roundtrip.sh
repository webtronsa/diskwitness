#!/usr/bin/env bash
# Disc images made by genisoimage, xorriso and mkudffs: every file must come
# back byte for byte, and files dropped by a later session must be found.
set -euo pipefail
BIN=$(realpath "${BIN:-./target/debug/diskwitness}")
W=$(mktemp -d); fail=0
trap 'sudo umount "$W/mnt" 2>/dev/null || true; sudo rm -rf "$W"' EXIT
cd "$W"; mkdir mnt
ok()  { echo "PASS $1"; }
bad() { echo "FAIL $1"; fail=1; }
D="src/Holiday photos/2024/Kaapstad en die berg"
mkdir -p "$D" src/a/b/c/d/e/f/g/h/i/j
head -c 700001 /dev/urandom > "$D/Tafelberg by sonsondergang – één.jpg"
head -c 5000000 /dev/urandom > "src/A rather long file name, longer than sixty-four letters in all.pdf"
head -c 3000 /dev/urandom > src/a/b/c/d/e/f/g/h/i/j/deep.bin
head -c 2048 /dev/urandom > src/exact.bin; : > src/empty.txt
for i in $(seq 1 300); do head -c $((i * 13)) /dev/urandom > "src/a/many files $i.txt"; done
sums() { (cd "$1" && find . -type f ! -name 'diskwitness-report*' -exec sha256sum {} + | sort -k2); }
sums src > want
all() { # image, label
  rm -rf out; before=$(sha256sum < "$1")
  "$BIN" undelete "$1" --all --out out >log 2>&1 || cat log
  sums out > got
  if diff want got > d; then ok "$2"; else bad "$2"; head -6 d; tail -3 log; fi
  [ "$before" = "$(sha256sum < "$1")" ] || bad "$2: image changed"
  n=$("$BIN" undelete "$1" 2>/dev/null | grep -c excellent || true)
  [ "$n" = 0 ] && ok "$2: nothing listed as deleted" || bad "$2: $n live files listed as deleted"
}
genisoimage -quiet -J -joliet-long -iso-level 3 -D -input-charset utf-8 -o joliet.iso src 2>/dev/null; all joliet.iso "ISO with Joliet names"
genisoimage -quiet -R -iso-level 3 -input-charset utf-8 -o rock.iso src 2>/dev/null; all rock.iso "ISO with Rock Ridge names, moved folders"
xorriso -as mkisofs -quiet -o xorriso.iso src 2>/dev/null; all xorriso.iso "ISO by xorriso"
genisoimage -quiet -udf -allow-limited-size -R -D -input-charset utf-8 -o udf.iso src 2>/dev/null; all udf.iso "UDF and ISO on one disc"
cp xorriso.iso hybrid.iso; printf 'label: dos\nstart=64, size=100, type=17\n' | sfdisk -q hybrid.iso; all hybrid.iso "disc with a partition table"

# Three sessions, written the way a CD burner does it, then the way xorriso does.
mkdir s2 s3; cp -r src/. s2; rm "s2/exact.bin" "s2/$(basename "src/A rather long file name, longer than sixty-four letters in all.pdf")"
head -c 90000 /dev/urandom > s2/new.bin; head -c 5555 /dev/urandom > "s2/a/many files 7.txt"
old=$(sha256sum < "src/a/many files 7.txt")
genisoimage -quiet -R -input-charset utf-8 -o one.iso src 2>/dev/null
blocks=$(( ($(stat -c %s one.iso) / 2048 + 15) / 16 * 16 )); truncate -s $((blocks * 2048)) one.iso
genisoimage -quiet -R -input-charset utf-8 -C 0,$blocks -o two.iso s2 2>/dev/null; cat one.iso two.iso > sessions.iso
xorriso -outdev x.iso -map src / -commit >/dev/null 2>&1
xorriso -dev x.iso -rm_r /exact.bin "/A rather long file name, longer than sixty-four letters in all.pdf" -- -update "$W/s2/a/many files 7.txt" "/a/many files 7.txt" -map s2/new.bin /new.bin -commit >/dev/null 2>&1
for i in sessions x; do
  rm -rf out; "$BIN" undelete $i.iso --out out > log 2>/dev/null; cat log | tail -6
  grep -q "exact.bin" log && [ "$(sha256sum < out/exact.bin)" = "$(sha256sum < src/exact.bin)" ] \
    && cmp "out/A rather long file name, longer than sixty-four letters in all.pdf" src/A*.pdf && ok "$i: files of an earlier session" || bad "$i: earlier session"
  find out -name 'many files 7*' -exec sha256sum {} + | grep -q "${old%% *}" && ok "$i: earlier version of a file" || bad "$i: earlier version"
done

# A file over 4 GiB is stored in several pieces.
mkdir big; truncate -s 4300M big/film.mkv; printf end >> big/film.mkv
genisoimage -quiet -R -iso-level 3 -allow-limited-size -o big.iso big 2>/dev/null; rm -rf out
"$BIN" undelete big.iso --all --out out >/dev/null 2>&1; cmp big/film.mkv out/film.mkv && ok "file over 4 GiB" || bad "file over 4 GiB"
rm -rf big big.iso out

sudo modprobe udf 2>/dev/null || true
for kind in "hd --blocksize=512" "hd --blocksize=2048" "dvdram" "cdrw" "bdre"; do
  rm -f u.img; truncate -s 200M u.img; opt=${kind#* }; [ "$opt" = "$kind" ] && opt=
  mkudffs --media-type=${kind%% *} $opt --label="DW disc" u.img >/dev/null 2>&1 || { echo "SKIP UDF $kind: mkudffs"; continue; }
  sudo mount -t udf -o loop,uid=$(id -u) u.img mnt 2>/dev/null || { echo "SKIP UDF $kind: cannot be written here"; continue; }
  sudo cp -r src/. mnt/; sudo umount mnt; all u.img "UDF $kind"
done
exit $fail
