#!/usr/bin/env bash
# First look at the images (temporary).
set -uo pipefail
BIN=$PWD/target/release/diskwitness; B=https://cfreds-archive.nist.gov; mkdir -p look w; L=$PWD/look; cd w
get() { curl -sfL --retry 4 -o "$2" "$B/$1" || { echo "NO $1" | tee -a "$L/log"; return 1; }; sha256sum "$2" >> "$L/sums"; }
tags() { python3 - "$1" <<'P' | gzip > "$2"
import sys,re
f=open(sys.argv[1],'rb'); n=0; prev=None
while True:
    b=f.read(1<<20)
    if not b: break
    for i in range(0,len(b),512):
        s=b[i:i+512]
        if s.strip(b'\0') and b'not used' not in s[:64].lower() and b'not-used' not in s[:64].lower():
            t=re.sub(rb'[^ -~]',b'.',s[:120]).decode()
            if re.search(r'\.(txt|TXT)|lock|lnk',t): print(n+i//512,t)
    n+=len(b)//512
P
}
case $1 in
fat|ntfs|ext|xfat)
  for c in 01 01-recycle 02 03 04 05 05-braid 05-nest 06 07 07-one 07-two 08 09 10 11 11-mft 11-compress 12 13 14 15 16 17 01-osx 04-osx; do
    n=dfr-$c-$1; case $c in *osx) [ $1 = xfat ] || continue; n=dfr-$c;; esac
    get dfr-images/$n.dd.bz2 i.bz2 || continue
    lbzip2 -dc i.bz2 > i.dd; echo "$(sha256sum < i.dd) $n.dd $(stat -c %s i.dd)" >> "$L/sums"
    tags i.dd "$L/$n.tags.gz"
    rm -rf out; /usr/bin/time -f "%es %MKB" "$BIN" undelete i.dd --all --out out --json "$L/$n.json" > "$L/$n.txt" 2>&1; echo "$n exit $?" | tee -a "$L/log"
    cp out/diskwitness-report.json "$L/$n.report.json"
    if [ $c = 01 ]; then for s in 0 301 302 1000 $(zcat "$L/$n.tags.gz" | cut -d' ' -f1 | head -4); do echo "$n sector $s"; dd if=i.dd bs=512 skip=$s count=1 status=none | xxd; done > "$L/$n.hex"; fi
  done; gzip "$L"/*.json;;
carve)
  python3 -c "import re,sys,urllib.request" 
  for f in Archive/arc1.7z Archive/arc2.bz2 Archive/arc3.gz Archive/arc4.tar Archive/arc5.wim Archive/arc6.rar Archive/arc7.zip Audio/audio1.mp3 Audio/audio2.wav Audio/audio3.au Audio/audio4.wma Document/D1.pdf Document/D2.pdf Document/D3.xlsx Document/D4.xlsx Document/D5.docx Document/D6.docx Document/D7.pptx Graphic/000_0021.png Graphic/100_0018.tif Graphic/100_0183.gif Graphic/100_0304crop.bmp Graphic/02010025.pcx Graphic/02010026.jpg Graphic/09260002.jpg Video/vid1.mp4 Video/vid2.avi Video/vid3.mov Video/vid4.flv Video/vid5.mpg Video/vid6.wmv; do
    get FileCarving/TestFiles/$f "$(basename $f)" && stat -c '%s %n' "$(basename $f)" >> "$L/originals"; head -c 64 "$(basename $f)" | xxd >> "$L/originals"; done
  for k in Graphic Documents Archive Audio Video; do for l in 0 1 2 3 4 5; do n=L${l}_$k
    get FileCarving/Images/$n.dd.bz2 i.bz2 || continue
    lbzip2 -dc i.bz2 > i.dd; echo "$(sha256sum < i.dd) $n.dd $(stat -c %s i.dd)" >> "$L/sums"
    rm -rf out; "$BIN" carve i.dd out > "$L/$n.txt" 2>&1; echo "$n exit $?" | tee -a "$L/log"; cp out/diskwitness-report.json "$L/$n.report.json"
    # Where each original really lies: its 512-byte pieces in the image.
    python3 - i.dd <<'P' > "$L/$n.map"
import sys,glob,os
at={}
for p in glob.glob('*.*'):
    if p.startswith('i.'): continue
    d=open(p,'rb').read()
    for i in range(0,len(d)//512*512,512): at.setdefault(d[i:i+512],(p,i//512))
d=open(sys.argv[1],'rb').read(); last=None; start=0
for i in range(0,len(d),512):
    h=at.get(d[i:i+512])
    if h and last and h==(last[0],last[1]+1): last=h; continue
    if last: print(start,i//512-1,first,last)
    last=h
    if h: start=i//512; first=h
if last: print(start,'end',first,last)
P
  done; done
  get FileCarvingTestReport/graphic-images.tbz2 g.tbz2 && md5sum g.tbz2 | tee -a "$L/log" && lbzip2 -dc g.tbz2 | tar tvf - > "$L/graphic-images.list"
  get FileCarvingTestReport/graphic-src.tbz2 s.tbz2 && md5sum s.tbz2 | tee -a "$L/log" && lbzip2 -dc s.tbz2 | tar tvf - > "$L/graphic-src.list"
  mkdir g; lbzip2 -dc g.tbz2 | tar xf - -C g --exclude='*.dd' --exclude='*.dd.*'; du -a g > "$L/g.du"; find g -type f -size -200k -exec cp --parents {} "$L" \;;;
strings)
  for f in files.dd nested.dd; do get StringSearching/$f i.dd || continue; md5sum i.dd >> "$L/log"; "$BIN" info i.dd >> "$L/log" 2>&1
    "$BIN" undelete i.dd --all > "$L/$f.list" 2>&1
    /usr/bin/time -v "$BIN" search i.dd Beijing Madrid Abuja "Addis Ababa" Rome Bogota Moscow London "Buenos Aires" Berlin Tokyo "New Delhi" Paris Stockholm Luanda "Mexico City" Brasilia --csv "$L/$f.csv" > "$L/$f.txt" 2>&1
    "$BIN" search i.dd "The capitol of" --csv "$L/$f.capitol.csv" > /dev/null 2>&1; done
  get 001/CFReDS001.E01 r.E01; get images/utf-8/Cfreds001A001.dd u.dd; get images/utf-8/Cfreds-utf-8.E01 u.E01; get 001/russian-utf-16.zip r.zip; get 001/menu.pdf menu.pdf
  "$BIN" verify r.E01 >> "$L/log" 2>&1; "$BIN" verify u.E01 >> "$L/log" 2>&1
  mkdir z; (cd z; unzip -o ../r.zip; ls -lR; for f in $(find . -type f); do echo "== $f"; xxd "$f" | head -8; done) > "$L/russian.txt" 2>&1
  for i in r.E01 u.dd u.E01; do "$BIN" info $i >> "$L/log" 2>&1; "$BIN" undelete $i --all > "$L/$i.list" 2>&1
    "$BIN" search $i ЗАКУСКИ СУП БЛИНЫ ПИРОЖКИ ПЕЛМЕНИ МЯСО РЫБА СЫР МОЛОЧНЫЕ НАПИТКИ СЛАДКОЕ закуски суп блины Appetizers Soup Pancakes dumplings Beverages Dessert Cheese Meat --csv "$L/$i.csv" > "$L/$i.txt" 2>&1; done
  "$BIN" image r.E01 r.dd >> "$L/log" 2>&1; ls -la >> "$L/log"
  python3 - r.dd u.dd <<'P' > "$L/truth.txt"
import sys
W="ЗАКУСКИ СУП БЛИНЫ ПИРОЖКИ ПЕЛМЕНИ МЯСО РЫБА СЫР МОЛОЧНЫЕ НАПИТКИ СЛАДКОЕ Appetizers Soup Pancakes dumplings Beverages Dessert Cheese Meat".split()
for p in sys.argv[1:]:
    try: d=open(p,'rb').read()
    except OSError as e: print(e); continue
    for w in W:
        for v in {w,w.lower(),w.capitalize()}:
            for e in ('utf-16-be','utf-16-le','utf-8'):
                b=v.encode(e); i=d.find(b)
                while i>=0: print(p,v,e,i,d[max(0,i-8):i+len(b)+8].hex()); i=d.find(b,i+1)
P
  ;;
esac
exit 0
