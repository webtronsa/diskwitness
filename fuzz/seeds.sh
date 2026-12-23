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
truncate -s 1M small.raw; dd if=src/Docs/deep/a.bin of=small.raw conv=notrunc status=none
qemu-img convert -O vmdk small.raw "$O/containers/a"; qemu-img convert -O vmdk -o subformat=streamOptimized small.raw "$O/containers/b"
qemu-img convert -O qcow2 -o cluster_size=4096 small.raw "$O/containers/c"; qemu-img convert -c -O qcow2 -o cluster_size=4096 small.raw "$O/containers/d"
qemu-img convert -O vdi small.raw "$O/containers/e"; qemu-img convert -O vpc small.raw "$O/containers/f"
ewfacquire -u -q -t ev small.raw >/dev/null; cp ev.E01 "$O/containers/g"
truncate -s 2200K luks; printf pass | cryptsetup luksFormat -q --type luks1 --pbkdf-force-iterations 1000 luks -; head -c 900K luks > "$O/containers/h"
# Two deleted shadow copies in the free space of a small NTFS volume.
truncate -s 2M vss; if mkntfs -F -Q -c 4096 vss >log 2>&1; then
truncate -s 960K vss
python3 - vss "$O/containers/i" <<'PY'
import struct, sys
d = bytearray(open(sys.argv[1], "rb").read())
ID = bytes.fromhex("6B87083876C1484EB7AE04046E6CC752")
d[0x1E00:0x1E18] = ID + struct.pack("<II", 1, 1)
def piece(n, kind, inside, body=b""):
    b = ID + struct.pack("<IIQQQ", 1, kind, inside << 14, n << 14, 0)
    d[n << 14:(n + 1) << 14] = (b.ljust(128, b"\0") + body).ljust(16384, b"\0")
for n, home in (45, 1), (52, 2):
    piece(n, 4, 0, bytes([n]) * 64)
    piece(n + 1, 3, 1, struct.pack("<QQQII", home << 14, 3 << 14, (n + 3) << 14, 0, 0) + struct.pack("<QQQII", 9 << 14, 10 << 14, 0, 1, 0))
    piece(n + 2, 5, 2, struct.pack("<QQQ", (n + 3) << 14, 3 << 14, 4 << 14))
open(sys.argv[2], "wb").write(d)
PY
else echo "SKIP vss:"; cat log; fi
(cd src && zip -qr "$O/files/z.zip" .); cp "$O"/containers/[a-f] "$O/files/"
printf '%%PDF-1.4\n1 0 obj<</Type/Catalog>>endobj\nxref\n0 1\ntrailer<<>>\nstartxref\n9\n%%%%EOF\n' > "$O/files/p.pdf"
printf 'BEGIN:VCARD\r\nFN:A\r\nEND:VCARD\r\n' > "$O/files/c.vcf"
rm -rf src mnt small.raw ev.E01 luks vss log; ls -la "$O"/*
[ "$(ls "$O/volumes" | wc -l)" -ge 8 ] || { echo "too few volumes to start from"; exit 1; }
