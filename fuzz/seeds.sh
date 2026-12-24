#!/usr/bin/env bash
# Small volumes with a few live and deleted files, and small files and images.
set -Eeuo pipefail
trap 'echo "seeds.sh failed at line $LINENO: $BASH_COMMAND"' ERR
mkdir -p "$1"; O=$(realpath "$1"); mkdir -p "$O"/{volumes,filesystems,containers,files,tapes} mnt src/Docs/deep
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
# Found by the 24-hour run: an ext volume with an impossible record size, a UDF partition map that is too short, and an E01 section that claims to be enormous.
echo AQAAAAAAAABYAP9Lkw== | base64 -d > "$O/filesystems/ext-record-size"
echo RUMwMBUVFaHdAgD2ALhvFk5URVPNFcn/gsq7PhmlMHvyqwwsQGe8fgQrFluBPMsDc+xbVAfM0HaQRVhGQVQtQNPPpJWuXRQAAAAAAEVCRDBBMEEyLUI5RTUtNDQzMy04N0MwLTYUAAAAAAAAADhCNkI3MjY5OUM3AAAtEnl9LRIwBwAIAAkACgD//wwADQAOAA8AEAARABIAEwAUABUAFgAXxQH7jUh/ewAApKSEpKSkpKSkpKSkpKSkpKSkpKSkpKSkpKSkpKSkpKSkpKSkpKSkfX19fX19fX19fX19fX0CAAAAfX19fX19fX19fX19fX19fX19fX19fX19fX19fX19fX19pKSkpKSkpKSkpqSkpKSkpKSkABgAGQAaAAAEAEAAIQAAz/8AAAAABwb///+TAI7vMWN4eQ3sepjdNhptAP8AADYA/f8GAAcBAAAAAAAAAAAIAAkACgD//wwADQAOAA8ABQAAAAAAAAAAAAAAAAAAAAAAAAAAABoAGwDl5eXlHAAdABUAHwCpK078Kg== | base64 -d > "$O/filesystems/udf-map"
echo RVZGCQ0K/wABAQAAAGhlYWRlcjIAAAAAAAAAAAD/AAAAAAAAAPIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAI0Eyhl4nHWO4QqCQBCE56/3LslZUvYOvcSlUkJqpRc9ffW5WBQVPR0dHR0dHR0dHR0dHR0dHR0dHR0dHR0dHR0dHR3LzC17uzNzvy3k1CioVksXlGAALajAABqVcP/////cGTcggiMouXK87zWXR6oMznmXTDbmAAAAAAAAAAAAAAAEAAAAAAAAAH8Q2r4AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAP////////////////////////////////////////////////////////////////////////////8D////////////////////vUbaKv//AgAAAAAAAAAA | base64 -d > "$O/containers/ewf-section"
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
{ head -c 8192 "$O/files/z.zip"; head -c 4096 /dev/zero; tail -c +8193 "$O/files/z.zip"; } > "$O/files/split.zip"
printf '%%PDF-1.4\n1 0 obj<</Type/Catalog>>endobj\nxref\n0 1\ntrailer<<>>\nstartxref\n9\n%%%%EOF\n' > "$O/files/p.pdf"
printf 'BEGIN:VCARD\r\nFN:A\r\nEND:VCARD\r\n' > "$O/files/c.vcf"
# One small file of many kinds.
tar -C src -cf "$O/files/t.tar" Docs/deep; gzip -c "$O/files/t.tar" > "$O/files/t.tgz"
for p in bzip2 xz zstd; do if command -v $p >/dev/null; then echo hello | $p -c > "$O/files/hello.$p"; fi; done
printf '<?xml version="1.0"?><svg a="b"><svg/><g/></svg>\n' > "$O/files/s.svg"
printf 'From: a@b.c\nSubject: x\nContent-Type: multipart/mixed; boundary=q\n\n--q\n\nx\n--q--\n' > "$O/files/m.eml"
printf '%%!PS-Adobe-3.0\n%%%%BeginDocument: a\n%%%%EOF\n%%%%EndDocument\n%%%%EOF\n' > "$O/files/p.ps"
printf 'MThd\0\0\0\x06\0\0\0\1\0\x60MTrk\0\0\0\4\0\xff\x2f\0' > "$O/files/m.mid"
printf 'fLaC\x80\0\0\x22\x10\0\x10\0\0\0\0\0\0\0\x0a\xc4\x40\xf0\0\0\x10\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\xff\xf8\xc9\x08\0' > "$O/files/f.flac"
# Small tapes: tar in every format, and tiny LTFS and MTF ones.
for f in v7 gnu pax ustar; do tar --format=$f -b 4 -C src/Docs/deep -cf "$O/tapes/$f" .; done
truncate -s 1M src/sparse; echo end >> src/sparse; tar -S --format=gnu -b 4 -C src -cf "$O/tapes/s1" sparse; tar -S --format=pax -b 4 -C src -cf "$O/tapes/s2" sparse; rm src/sparse
python3 - "$O/tapes" <<'P'
import struct, sys
o = sys.argv[1]
def tap(name, blocks):
    with open(f'{o}/{name}', 'wb') as f:
        for b in blocks:
            n = struct.pack('<I', len(b)); f.write(n + b + b'\0' * (len(b) % 2) + n if b else n)
d = open(f'{o}/gnu', 'rb').read(); tap('tar.tap', [d[i:i + 2048] for i in range(0, len(d), 2048)] + [b'', b''])
def index(g, n): return (f'<?xml version="1.0"?><ltfsindex version="2.4.0"><generationnumber>{g}</generationnumber><directory><name>v</name><contents><directory><name>d</name><contents>' + n + '</contents></directory></contents></directory></ltfsindex>').encode()
def file(n, b): return f'<file><name>{n}</name><length>9</length><modifytime>2026-01-02T03:04:05.6Z</modifytime><extentinfo><extent><fileoffset>0</fileoffset><partition>b</partition><startblock>{b}</startblock><byteoffset>0</byteoffset><bytecount>9</bytecount></extent></extentinfo></file>'
label = b'<?xml version="1.0"?><ltfslabel version="2.4.0"><volumeuuid>u</volumeuuid><location><partition>b</partition></location><blocksize>4096</blocksize></ltfslabel>'
tap('ltfs.tap', [b'VOL1'.ljust(80), b'', label, b'', b'some data', b'', index(1, file('a%20b', 4) + file('c', 4)), b'', b'more data', b'', index(2, file('c', 8)), b''])
def x(b, n): return b[:n] + struct.pack('<H', __import__('functools').reduce(lambda a, w: a ^ w[0], struct.iter_unpack('<H', b[:n]), 0)) + b[n + 2:]
def text(b, at, s): return b[:at] + struct.pack('<HH', len(s), 100) + b[at + 4:] + s
def stream(i, d, a=0): return (x(struct.pack('<4sHHQHHH', i, 0, a, len(d), 0, 0xabe if a & 16 else 0, 0), 20) + d).ljust((22 + len(d) + 3) // 4 * 4, b'\0')
def block(i, at=0, s=b'', *streams):
    b = struct.pack('<4sIH', i, 0, 0).ljust(48, b'\0') + b'\1' + b'\0' * 51
    if at: b = text(b, at, s)
    b = b.ljust((len(b) + 3) // 4 * 4, b'\0'); b = x(b[:8] + struct.pack('<H', len(b)) + b[10:], 50) + b''.join(streams)
    return b + stream(b'SPAD', b'\0' * (-(len(b) + 22) % 512))
frame = x(struct.pack('<2sHQIIBBH', b'FH', 0, 4, 4, 3, 1, 0, 0), 22) + bytes([0x20, 0xe0, 0x5c])
m = [block(b'TAPE'), block(b'SSET'), block(b'VOLB', 56, b'C:'), block(b'DIRB', 80, b'x\0y\0'), block(b'FILE', 84, b'one', stream(b'STAN', b'data', 32), stream(b'CSUM', b'data'), stream(b'ADAT', b'\2\0\0\0n\0alt')), block(b'FILE', 84, b'two', stream(b'STAN', frame, 16)), block(b'FILE', 84, b'three', stream(b'STAN', b''), stream(b'SPAR', b'\0\1' + b'\0' * 6 + b'far')), block(b'ESET')]
open(f'{o}/mtf', 'wb').write(b''.join(m)); tap('mtf.tap', m)
P
# Files compressed by macOS: LZVN and LZFSE, in the attribute.
printf 'fpmc\x07\0\0\0\x0a\0\0\0\0\0\0\0\xc0\x03abc\xe1x\xf3\x06\0' > "$O/files/lzvn"
printf 'fpmc\x0b\0\0\0\x05\0\0\0\0\0\0\0bvx-\x05\0\0\0hellobvx$' > "$O/files/lzfse"
rm -rf src mnt small.raw ev.E01 luks vss log; ls -la "$O"/*
[ "$(ls "$O/volumes" | wc -l)" -ge 8 ] || { echo "too few volumes to start from"; exit 1; }
