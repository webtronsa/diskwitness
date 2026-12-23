#!/usr/bin/env bash
# Small volumes with a few live and deleted files, and small files and images.
set -Eeuo pipefail
trap 'echo "seeds.sh failed at line $LINENO: $BASH_COMMAND"' ERR
mkdir -p "$1"; O=$(realpath "$1"); mkdir -p "$O"/{volumes,filesystems,containers,files} mnt src/Docs/deep
head -c 3000 /dev/urandom > src/Docs/deep/a.bin; echo hello > src/hello.txt; head -c 20000 /dev/urandom > "src/Docs/A longer file name.jpg"
fill() { sudo cp -r src/. mnt/; for i in $(seq 1 25); do echo "text $i" | sudo tee "mnt/Docs/gone $i.txt" >/dev/null; done; sync; sudo sh -c 'rm mnt/Docs/gone*1*.txt mnt/hello.txt'; sudo umount mnt; }
vol() { truncate -s "$2" "$O/volumes/$1.img"; if ! "${@:3}" "$O/volumes/$1.img" >log 2>&1; then echo "SKIP $1:"; cat log; rm "$O/volumes/$1.img"; fi; }
vol ntfs 4M mkntfs -F -Q; sudo mount -t ntfs-3g -o loop "$O/volumes/ntfs.img" mnt && fill
vol fat16 5M mkfs.vfat -F 16 -s 1; sudo mount -o loop "$O/volumes/fat16.img" mnt && fill
vol fat12 1M mkfs.vfat -F 12; sudo mount -o loop "$O/volumes/fat12.img" mnt && fill
vol exfat 4M mkfs.exfat; if sudo mount -t exfat -o loop "$O/volumes/exfat.img" mnt; then fill; fi
vol ext4 4M mkfs.ext4 -q -F -O ^metadata_csum; sudo mount -o loop "$O/volumes/ext4.img" mnt && fill
vol ext3 4M mkfs.ext3 -q -F; sudo mount -o loop "$O/volumes/ext3.img" mnt && fill
vol hfs 4M mkfs.hfsplus
genisoimage -quiet -J -R -o "$O/volumes/joliet.img" src 2>/dev/null; genisoimage -quiet -udf -o "$O/volumes/udf.img" src 2>/dev/null
truncate -s 6M "$O/volumes/table.img"; printf 'label: gpt\nstart=2048, size=8192\n' | sfdisk -q "$O/volumes/table.img"; dd if="$O/volumes/fat12.img" of="$O/volumes/table.img" bs=1M seek=1 conv=notrunc status=none
for i in 1 2 3 4; do head -c 400 /dev/urandom > "$O/filesystems/$i"; done
# Found earlier: an HFS+ catalog that claims to be enormous.
echo VVVVVVVVVVVVVVVVAUNEMDAxAbpMtsDUvyeQk/WbRSP/a7w///trtJcq9v9C9Ncy0lGD/VmkGbFCRt1GsWFy1tyerzCh9QnypcCa4QZ5A9ARq6VXmhnWukZC5Kc4 | base64 -d > "$O/filesystems/hfs-size"
# An exFAT file that claims to be enormous, and an ext3 volume with too many inodes per group.
echo AAAA3zwzXXB+IAlTt31nNCEXRTNDOUUzMTYtMEI1Qy00REI4LRgxN0QtRjkyREYwKWbf9PbnOsZ6UBp7z31oXwFHXhLJ1W+BlYFtouBhEOj9gwOUZNFLwGWk8dyT/PeqdkglyVVfZUkt08/MRdextet4Dgo1UTXZHi2VSybG5Peb0yZvoLBTze1YOGGrcJqHZHUueO4GvkuDreHJKv0O01ziWHPxJTdOsNiOtddprmXT7A== | base64 -d > "$O/filesystems/exfat-size"
echo AQAAKwDq | base64 -d > "$O/filesystems/ext3-inodes"
# An ext4 volume with impossible group descriptors, and NTFS volumes with an impossible place and size of the file table.
printf '\x02\0\0\xff\0\x40' > "$O/filesystems/ext4-descriptors"
printf '\x07\0\0\x36\0\x37' > "$O/filesystems/ntfs-table-place"; printf '\x07\0\0\x40\0\x80' > "$O/filesystems/ntfs-record-size"
truncate -s 1M small.raw; dd if=src/Docs/deep/a.bin of=small.raw conv=notrunc status=none
qemu-img convert -O vmdk small.raw "$O/containers/a"; qemu-img convert -O vmdk -o subformat=streamOptimized small.raw "$O/containers/b"
qemu-img convert -O qcow2 -o cluster_size=4096 small.raw "$O/containers/c"; qemu-img convert -c -O qcow2 -o cluster_size=4096 small.raw "$O/containers/d"
qemu-img convert -O vdi small.raw "$O/containers/e"; qemu-img convert -O vpc small.raw "$O/containers/f"
ewfacquire -u -q -t ev small.raw >/dev/null; cp ev.E01 "$O/containers/g"
truncate -s 2200K luks; printf pass | cryptsetup luksFormat -q --type luks1 --pbkdf-force-iterations 1000 luks -; head -c 900K luks > "$O/containers/h"
(cd src && zip -qr "$O/files/z.zip" .); cp "$O"/containers/[a-f] "$O/files/"
printf '%%PDF-1.4\n1 0 obj<</Type/Catalog>>endobj\nxref\n0 1\ntrailer<<>>\nstartxref\n9\n%%%%EOF\n' > "$O/files/p.pdf"
printf 'BEGIN:VCARD\r\nFN:A\r\nEND:VCARD\r\n' > "$O/files/c.vcf"
rm -rf src mnt small.raw ev.E01 luks log; ls -la "$O"/*
[ "$(ls "$O/volumes" | wc -l)" -ge 8 ] || { echo "too few volumes to start from"; exit 1; }
