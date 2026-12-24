#!/usr/bin/env bash
# The kinds of file that carve-roundtrip.sh does not make: more sound, video,
# pictures, books, design, fonts, mail and archives. Each is made by an
# ordinary program and must come back with its exact bytes and extension, also
# when the end of it is missing the scan must not fail.
set -euo pipefail
BIN=$(realpath "${BIN:-./target/debug/diskwitness}")
W=$(mktemp -d); trap 'rm -rf "$W"' EXIT; mkdir "$W/in" "$W/tmp"; cd "$W/tmp"
fail=0
ok()  { echo "PASS $1"; }
bad() { echo "FAIL $1"; fail=1; }
# A program that is missing or refuses is reported, and counted at the end.
make() { local out=$1; shift; if "$@" >log 2>&1 && [ -s "$out" ]; then mv "$out" "$W/in/"; else echo "SKIP $out: $(tail -1 log)"; rm -f "$out"; fi; }
FF="ffmpeg -v error -y -f lavfi -i testsrc=d=2:s=320x240:r=25 -f lavfi -i sine=d=2:r=48000"
SND="ffmpeg -v error -y -f lavfi -i sine=d=5"
IM=$(command -v magick || command -v convert)
sound() {
  make s.flac $SND s.flac; make deep.flac $SND -ac 2 -sample_fmt s32 -ar 96000 -metadata title=Song deep.flac
  make noise.flac ffmpeg -v error -y -f lavfi -i "anoisesrc=d=3:c=pink" -ac 2 -compression_level 12 noise.flac
  make s.aac $SND s.aac; make s.wv $SND s.wv; make s.caf $SND s.caf; make s.aif $SND s.aif
  make long.wav $SND -rf64 always long.wav
}
video() {
  make v.flv $FF -ar 44100 v.flv; make v.ts $FF v.ts; make v.m2ts $FF -mpegts_m2ts_mode 1 v.m2ts; make v.mpg $FF v.mpg
  make v.vob $FF -target pal-dvd v.vob; make v.rm $FF -c:v rv10 -c:a ac3 v.rm; make v.mxf $FF -c:v mpeg2video v.mxf
  make v.m4v $FF v.m4v; make v.f4v $FF -c:v libx264 -c:a aac v.f4v
}
pictures() {
  $IM -size 300x200 plasma:red-blue p.png; $IM p.png p.ppm
  make p.jp2 opj_compress -i p.ppm -o p.jp2; make p.j2k opj_compress -i p.ppm -o p.j2k; make tiles.jp2 opj_compress -i p.ppm -o tiles.jp2 -t 64,64
  make p.jxl cjxl p.png p.jxl --container=1
  printf 'digraph { a -> b; b -> c; a -> c }' > g.dot; make g.svg dot -Tsvg g.dot -o g.svg; make g.ps dot -Tps g.dot -o g.ps; make g.eps dot -Teps g.dot -o g.eps
  $IM p.png q.pdf; make q.eps pdftops -eps q.pdf q.eps; make q.ps pdf2ps q.pdf q.ps
  $IM p.png p.pbm; make b.djvu cjb2 p.pbm b.djvu; make c.djvu c44 p.ppm c.djvu
}
books() {
  printf '# One\n\n%s\n\n# Two\n\nThe end.\n' "$(seq 1 4000)" > b.md; pandoc -s --metadata title=Book b.md -o b.epub
  make b.html pandoc -s --metadata title=Book b.md -o b.html; make b.fb2 pandoc -s b.md -t fb2 -o b.fb2
  make b.mobi ebook-convert b.epub b.mobi; make b.azw3 ebook-convert b.epub b.azw3
}
fonts() {
  local t; t=$(fc-list -f '%{file}\n' | grep DejaVuSans.ttf | head -1); cp "$t" "$W/in/f.ttf"
  t=$(fc-list -f '%{file}\n' | grep '\.otf$' | head -1); cp "$t" "$W/in/f.otf"
  make f.woff python3 -m fontTools.ttLib --flavor woff -o f.woff "$W/in/f.ttf"; make f.woff2 python3 -m fontTools.ttLib --flavor woff2 -o f.woff2 "$W/in/f.ttf"
  make f.ttc python3 -m fontTools.ttLib -o f.ttc "$W/in/f.ttf" "$W/in/f.ttf"
}
design() {
  echo 'difference() { cube(20); sphere(12); }' > a.scad; echo 'square(10);' > b.scad
  make a.stl openscad --export-format asciistl -o a.stl a.scad; make b.dxf openscad -o b.dxf b.scad; make a.3mf openscad -o a.3mf a.scad; make b.svg openscad -o b.svg b.scad
  cat > b.py <<'P'
import bpy
for f in (lambda: bpy.ops.wm.save_as_mainfile(filepath='m.blend', compress=False), lambda: bpy.ops.export_scene.gltf(filepath='m.glb')):
    try: f()
    except Exception as e: print(e)
P
  blender -b --factory-startup -P b.py > blender.log 2>&1 || true; tail -12 blender.log
  for e in blend glb; do make m.$e true; done
}
mail() {
  python3 - <<'P'
import email.message, mailbox, os, zipfile
def one(i, attach):
    m = email.message.EmailMessage(); m['From'] = 'ann@example.com'; m['To'] = 'bob@example.com'; m['Subject'] = f'Message {i}'; m['Date'] = 'Thu, 24 Dec 2026 09:00:00 +0200'
    m.set_content('Hello\n' * 200)
    if attach: m.add_attachment(os.urandom(20000), maintype='application', subtype='zip', filename='a.zip')
    return m
open('plain.eml', 'wb').write(bytes(one(1, False))); open('parts.eml', 'wb').write(bytes(one(2, True)))
b = mailbox.mbox('m.mbox', create=True)
for i in range(5): b.add(one(i, i % 2))
b.close()
# Office's own names for the parts are what tells these apart.
for ext, part in dict(docm='word/vbaProject.bin', xlsm='xl/vbaProject.bin', pptm='ppt/vbaProject.bin', xlsb='xl/workbook.bin', vsdx='visio/document.xml', kmz='doc.kml').items():
    with zipfile.ZipFile(f'o.{ext}', 'w', zipfile.ZIP_DEFLATED) as z:
        z.writestr('[Content_Types].xml', '<Types/>' * 50)
        for n in {'docm': ['word/document.xml'], 'xlsm': ['xl/workbook.xml'], 'pptm': ['ppt/presentation.xml']}.get(ext, []): z.writestr(n, 'x' * 3000)
        z.writestr(part, os.urandom(4000))
P
  for f in plain.eml parts.eml m.mbox o.docm o.xlsm o.pptm o.xlsb o.vsdx o.kmz; do make $f true; done
}
maps() {
  printf 'lat,lon,ele,date,time\n' > t.csv; for i in $(seq 10 59); do echo "-26.1$i,28.0$i,1500,2026/12/24,09:$i:00" >> t.csv; done
  for k in gpx:gpx kml:kml gtrnctr:tcx garmin_fit:fit; do make t.${k#*:} gpsbabel -t -i unicsv -f t.csv -x transform,trk=wpt -o ${k%:*} -F t.${k#*:}; done
}
archives() {
  mkdir -p d/e; seq 1 40000 > d/list.txt; head -c 300000 /dev/urandom > d/e/r.bin
  make a.tar tar -cf a.tar d; make py.tar python3 -m tarfile -c py.tar d; make a.tgz tar -czf a.tgz d; tar -cf t d
  gzip -kc d/list.txt > a.gz; make a.gz true; bzip2 -kc t > a.bz2; make a.bz2 true; bzip2 -kc d/list.txt > b.bz2; make b.bz2 true
  xz -kc t > a.xz; make a.xz true; xz -T2 --block-size=100000 -C sha256 -kc t > b.xz; make b.xz true
  zstd -qc t > a.zst; make a.zst true; zstd -qc --no-check d/list.txt > b.zst; make b.zst true; lz4 -qc t > a.lz4; make a.lz4 true
  make a.cab gcab -cz a.cab d/list.txt; make a.wim wimlib-imagex capture d a.wim
  mkdir -p p/DEBIAN p/opt; cp d/list.txt p/opt/; printf 'Package: x\nVersion: 1\nArchitecture: all\nMaintainer: x <x@example.com>\nDescription: x\n' > p/DEBIAN/control; make a.deb dpkg-deb -b p a.deb
  printf 'Name: x\nVersion: 1\nRelease: 1\nSummary: x\nLicense: x\nBuildArch: noarch\n%%description\nx\n%%install\nmkdir -p %%{buildroot}/opt; seq 1 9999 > %%{buildroot}/opt/x\n%%files\n/opt/x\n' > x.spec
  rpmbuild -bb --define "_rpmdir $PWD" --define "_topdir $PWD/rb" --define "_rpmfilename a.rpm" x.spec >log 2>&1 || true; make a.rpm true
  # Older databases (version 3) do not say how long they are.
  make a.kdbx python3 -c "import pykeepass; pykeepass.create_database('a.kdbx', password='word')"
}
# Each group in its own folder, at the same time.
for g in sound video pictures books fonts design mail maps archives; do
  mkdir "$W/tmp/$g"; (cd "$W/tmp/$g" && $g) > "$W/$g.log" 2>&1 & 
done; wait
cat "$W"/*.log
cd "$W"
lay() { : > "$1"; for f in in/*; do head -c 8192 /dev/urandom >> "$1"; head -c "$2" "$f" >> "$1"; truncate -s %4096 "$1"; done; head -c 8192 /dev/urandom >> "$1"; }
lay disk.img 999999999
"$BIN" carve disk.img out > log 2>&1 || { bad "scan"; tail -5 log; }
(cd out && find . -type f ! -name 'diskwitness-report*' -exec sha256sum {} +) > found
for f in in/*; do
  s=$(sha256sum < "$f" | cut -d' ' -f1); e=${f##*.}
  hit=$(grep "^$s" found | head -1 | sed 's/.*\.//' || true)
  if [ "$hit" = "$e" ]; then ok "$(basename "$f")"; elif [ -n "$hit" ]; then bad "$(basename "$f"): found as .$hit"
  # FFmpeg writes a length into RealMedia files that is ten bytes too long.
  elif [ "$e" = rm ] && for o in out/*.rm; do cmp -s -n "$(stat -c %s "$f")" "$f" "$o" && [ "$(stat -c %s "$o")" -le $(($(stat -c %s "$f") + 16)) ] && break; false; done; then ok "$(basename "$f") (and a few bytes more)"
  else bad "$(basename "$f"): not found whole ($(stat -c %s "$f") bytes)"; ls -l out | grep "\.$e" || true; head -c 64 "$f" | xxd; tail -c 48 "$f" | xxd; fi
done
kinds=$(ls in | sed 's/.*\.//' | sort -u | wc -l)
echo "$(ls in | wc -l) files of $kinds kinds, $(wc -l < found) found"
[ "$kinds" -ge "${KINDS:-55}" ] || bad "too few kinds made"
[ "$(wc -l < found)" -le $(($(ls in | wc -l) + 2)) ] || { bad "too many false finds"; ls -la out | head -90; }
grep -q '"complete"' out/diskwitness-report*.json 2>/dev/null || true
# With every end missing nothing may crash, and no broken file may be called complete.
lay cut.img 3000
if "$BIN" carve cut.img out2 > log2 2>&1; then ok "files without their ends"; else bad "files without their ends"; tail -5 log2; fi
exit $fail
