#!/usr/bin/env bash
# Files that a real FAT32 or NTFS volume stored in two pieces, then deleted.
# The deep scan must join them byte for byte or leave them alone: a joined
# file that differs from its original fails the test. Also checks the verdicts
# on intact, cut-off and overwritten files, and the kinds of data.
# Needs root (loop mounts), and photographs from the ubuntu-wallpapers packages.
set -euo pipefail
BIN=$(realpath "${BIN:-./target/debug/diskwitness}")
W=$(mktemp -d); trap 'sudo umount "$W/mnt" 2>/dev/null || true; rm -rf "$W"' EXIT
mkdir "$W/in" "$W/mnt"; cd "$W/in"
IM=$(command -v magick || command -v convert)
n=0
# Each photograph gives two pictures, its left half and its right half.
for side in West East; do for p in $(find /usr/share/backgrounds -name '*.jpg' -size +300k | sort | head -16); do
  n=$((n + 1)); i=$(printf %02d $n)
  $IM "$p" -gravity $side -crop 50%x100%+0+0 +repage half.ppm; p=half.ppm
  case $((n % 5)) in
    # The same code tables in every file, as cameras do it.
    0|1) $IM "$p" -strip -resize 1600x -interlace none -define jpeg:optimize-coding=off -quality 88 "j$i.jpg" ;;
    2) $IM "$p" -strip -resize 1400x -interlace none -quality 80 "j$i.jpg" ;;
    3) $IM "$p" -strip -resize 1500x -interlace none -define jpeg:optimize-coding=off -quality 85 t.jpg; jpegtran -restart 1 t.jpg > "j$i.jpg"; rm t.jpg ;;
    4) $IM "$p" -strip -resize 600x "p$i.png" ;;
  esac
done; done; rm half.ppm
[ $n -ge 20 ] || { echo "FAIL only $n photographs to work with"; exit 1; }
for i in 1 2 3 4 5 6; do
  { echo "Report $i"; seq $((i * 1000)) 7 $((i * 90000)) | sed "s/\$/ is number $i in a line of text/"; } > d$i.txt
  { echo a,b,c; seq 1 $((i * 700)) | awk -v s=$i 'BEGIN{srand(s)}{print $1","rand()","rand()*s}'; } > t$i.csv
done
soffice --headless --convert-to docx d1.txt d2.txt >/dev/null 2>&1; soffice --headless --convert-to odt d3.txt d4.txt >/dev/null 2>&1
soffice --headless --convert-to xlsx t5.csv t6.csv >/dev/null 2>&1; soffice --headless --convert-to pdf d1.txt >/dev/null 2>&1
head -c 200000 /dev/urandom > r.bin
zip -q z1.zip d5.txt r.bin t6.csv; zip -q -0 z2.zip r.bin d6.txt; 7z a z3.zip d3.txt r.bin t5.csv >/dev/null
$IM j01.jpg -resize 500x g.gif; ffmpeg -v error -f lavfi -i sine=d=5 s.ogg; ffmpeg -v error -f lavfi -i testsrc=d=2:s=320x240 v.mp4
mkdir ../other; mv d*.txt t*.csv r.bin ../other
cd "$W"; ls -la in

cat > test.py <<'P'
import hashlib, json, os, random, subprocess, sys
step, fs, size, cluster = sys.argv[1], sys.argv[2], sys.argv[3], int(sys.argv[4])
BIN = sys.argv[5]
files = {n: open('in/' + n, 'rb').read() for n in sorted(os.listdir('in'))}
rnd = random.Random(fs + str(cluster)); noise = random.Random(1)  # the same layout in every run
img = f'{fs}{cluster}.img'

def run(*a): subprocess.run(a, check=True)
def mount():
    kind = ['-t', 'ntfs-3g'] if fs == 'ntfs' else ['-t', 'vfat']
    run('sudo', 'mount', *kind, '-o', f'loop,uid={os.getuid()},gid={os.getgid()}', img, 'mnt')
def write(name, data, mode='wb'):
    with open('mnt/' + name, mode) as f:
        f.write(data); f.flush(); os.fsync(f.fileno())

open(img, 'wb').truncate(int(size) << 20)
if fs == 'ntfs': run('mkntfs', '-F', '-Q', '-q', '-c', str(cluster), img)
else: run('mkfs.vfat', '-F', '32', '-s', str(cluster // 512), img)
mount()

# A few pictures only serve to fill the room between pieces.
fill = [files.pop(n) for n in [n for n in files if n.endswith('.jpg')][-4:]]
picture = files.pop([n for n in files if n.endswith('.png')][-1])
names = list(files)
jpgs = [n for n in names if n.endswith('.jpg')]
pngs = [n for n in names if n.endswith('.png')]
zips = [n for n in names if n.split('.')[1] in ('zip', 'docx', 'odt', 'xlsx')]
gaps = [
    ('text', lambda: open('other/d2.txt', 'rb').read()[:rnd.randrange(20000, 200000)]),
    ('noise', lambda: noise.randbytes(rnd.randrange(5000, 300000))),
    ('whole photo', lambda: rnd.choice(fill)),
    ('middle of a photo', lambda: rnd.choice(fill)[30000:]),
    ('zeros', lambda: bytes(rnd.randrange(5000, 100000))),
    ('whole picture', lambda: picture),
]
# What is done to each file: some stay whole, some are cut off or partly
# overwritten, a few lie in three pieces, and the rest in two.
plan = {}
for group in (jpgs, pngs, zips):
    group = group[:]; rnd.shuffle(group)
    few = 1 if len(group) < 12 else 2
    for how in ('whole', 'cut', 'overwritten', 'three', 'lost end'):
        for _ in range(few if how != 'three' or group[0].endswith('.jpg') else 1):
            if len(group) > 2: plan[group.pop()] = how
    for n in group: plan[n] = 'two'
for n in names: plan.setdefault(n, 'whole')
order = names[:]; rnd.shuffle(order)
gapkind, extra = {}, {}
UNIT = 32768
def holes():
    """NTFS puts a new file where the most room is. So fill the volume with
    small files, and before each write free only as many stretches as the
    file is to have pieces."""
    items = [make() for _, make in gaps * 3]; rnd.shuffle(items)
    extra.update({f'gap{i}': g for i, g in enumerate(items)})
    stream = b''.join(g + bytes(-len(g) % UNIT) for g in items)
    for n in names: write(n, b'')
    write('pad', b'')
    def pad():
        with open('mnt/pad', 'ab', buffering=0) as f:
            block = UNIT
            while block >= cluster:
                try: f.write(noise.randbytes(block))
                except OSError: block //= 2
    def unit(k, d):
        with open(f'mnt/u{k}', 'wb' if k not in units else 'r+b') as f: f.write(d)
    # First a number in each unit, to see where it lies; then real contents.
    units, k = {}, 0
    try:
        while True:
            unit(k, bytes(UNIT - 16) + b'unit%012d' % k); units[k] = b'unit%012d' % k; k += 1
    except OSError: os.path.exists(f'mnt/u{k}') and os.remove(f'mnt/u{k}')
    pad(); run('sync')
    raw = open(img, 'rb').read()
    units = {v: k for k, v in units.items()}
    at = sorted((o - UNIT + cluster, units[raw[o + cluster - 16:o + cluster]]) for o in range(0, len(raw), cluster)
                if raw[o + cluster - 16:o + cluster] in units)
    runs = []
    for o, k in at:
        if runs and runs[-1][-1][0] + UNIT == o: runs[-1].append((o, k))
        else: runs.append([(o, k)])
    # Contents run on in the order in which the units lie on the disk.
    for i, (o, k) in enumerate(at):
        p = i * UNIT % len(stream)
        with open(f'mnt/u{k}', 'r+b') as f: f.write(stream[p:p + UNIT])
    # The pieces of a file lie up to 40 MiB apart, within reach of the search,
    # but two files have a second piece too far away for it.
    two = [n for n in order if plan[n] == 'two']
    far = [[n for n in two if n in g][0] for g in (jpgs, zips)]
    for n in order:
        how = plan[n]; d = files[n][:len(files[n]) * 6 // 10] if how == 'cut' else files[n]
        m = {'two': 2, 'lost end': 2, 'three': 3}.get(how, 1)
        need = -(-len(d) * (1 if m == 1 else 1.15) // (m * UNIT)); need = int(need)
        gapkind[n] = 'full volume'; first, tries = None, 0
        for _ in range(m):
            while True:
                r = rnd.choice([r for r in runs if len(r) > need + 1]); i = rnd.randrange(len(r) - need)
                apart = abs(r[i][0] - first) if first is not None else None
                if apart is None and (n not in far or r[i][0] < 60 << 20): break
                if apart is not None and (70 << 20 < apart if n in far else apart < 40 << 20): break
                tries += 1
                if tries % 1000 == 0: first = None  # start this file somewhere else
            if first is None: first = r[i][0]
            runs.remove(r); runs += [x for x in (r[:max(i - 1, 0)], r[i + need + 1:]) if x]
            for _, k in r[i:i + need]: os.remove(f'mnt/u{k}')
        run('sync'); write(n, d, 'r+b'); pad()
if fs == 'ntfs': holes()
else:
  for k, n in enumerate(order):
      d, how = files[n], plan[n]
      cuts = {'two': 1, 'lost end': 1, 'three': 2}.get(how, 0)
      at = sorted(rnd.randrange(len(d) // 5, len(d) * 4 // 5) for _ in range(cuts))
      if how == 'cut':
          write(n, d[:len(d) * 6 // 10]); continue
      last = 0
      for c in at:
          write(n, d[last:c], 'ab'); last = c
          gapkind[n], make = gaps[(k + cuts) % len(gaps)]
          extra[f'gap{len(extra)}'] = g = make()
          write(f'gap{len(extra) - 1}', g)
      write(n, d[last:], 'ab')
run('sync'); run('sudo', 'umount', 'mnt')

# Where each file really lies, found by its contents.
image = open(img, 'rb').read()
def pieces(d):
    out, p = [], 0
    while p < len(d):
        # A block may occur twice (zeros, for one): take the longest match.
        best, i = (0, 0), image.find(d[p:p + 512])
        while i >= 0:
            m = 0
            while m < len(d) - p and image.startswith(d[p + m:p + m + 512], i + m): m += 512
            best = max(best, (min(m, len(d) - p), -i))
            if m >= min(len(d) - p, 65536): break
            i = image.find(d[p:p + 512], i + 512)
        if not best[0]: return None
        out.append((-best[1], best[0])); p += best[0]
    return out
where = {n: pieces(files[n][:len(files[n]) * 6 // 10] if plan[n] == 'cut' else files[n]) for n in names}
mount()
for n in os.listdir('mnt'):
    if n in files or n.startswith('gap'): os.remove('mnt/' + n)
run('sync'); run('sudo', 'umount', 'mnt')
with open(img, 'r+b') as f:
    for n in names:
        if plan[n] in ('overwritten', 'lost end'):
            at, length = where[n][-1]
            f.seek(at + length // 2 // cluster * cluster); f.write(noise.randbytes(max(4096, cluster)))
image = open(img, 'rb').read()

fail = 0
def bad(m):
    global fail; fail = 1; print('FAIL', m)
def carve(out, *more):
    r = subprocess.run(['bash', '-c', 'time "$0" "$@"', BIN, 'carve', img, out, *more], capture_output=True, text=True)
    print('\n'.join(r.stdout.splitlines()[-3:]), [l for l in r.stderr.splitlines() if l.startswith('real')])
    if r.returncode: bad('carve: ' + r.stderr[-600:]); sys.exit(1)
    items = json.load(open(out + '/diskwitness-report.json'))['items']
    for i in items:
        i['data'] = open(f"{out}/{i['output_path']}", 'rb').read()
        if b''.join(image[r['offset']:r['offset'] + r['length']] for r in i['ranges']) != i['data']:
            bad(f"{i['output_path']}: its contents are not at the places the report gives")
        if len(i['ranges']) == 2 and i['data'] not in allowed:
            bad(f"{i['output_path']} is joined wrongly: {i['quality']}, {i['ranges']}")
    return items
allowed = list(files.values()) + list(extra.values()) + fill + [picture]
print(f'== {fs}, clusters of {cluster}')
plain = carve(f'plain-{img}')
if any(len(i['ranges']) != 1 for i in plain): bad('a plain scan joined pieces')
items = carve(f'out-{img}', '--pieces')

wrong = joined = 0
for i in items:
    v = i['quality']['verdict']
    if len(i['ranges']) == 2:
        joined += 1
        wrong += i['data'] not in allowed
    elif v == 'complete' and not any(i['data'] in d for d in allowed):
        bad(f"{i['output_path']} is called complete but is no file of ours: {i['quality']}")
print(f'{joined} joined, {wrong} of them wrong')

got = {i['hashes']['sha256']: i for i in items}
at = {}
for i in items: at.setdefault(i['ranges'][0]['offset'], i)
tally, far = {}, []
REACH = 64 << 20
# A file that is left out must be told as damaged, with one of these reasons.
WHY = ('could not be proven to belong to it', 'more than one piece fits', 'too large to finish', 'also claimed by another file', 'no piece within reach fits')
for n in names:
    d, w = files[n], where[n]
    hit = got.get(hashlib.sha256(d).hexdigest()); here = at.get(w[0][0]) if w else None
    said = here and here['quality']
    kind = 'jpg' if n in jpgs else 'png' if n in pngs else 'zip' if n in zips else 'rest'
    how, count = plan[n], len(w or [])
    print(f'  {n:9} {how:12} {count} piece(s) {gapkind.get(n, ""):18}', 'WHOLE' if hit else '-----', said)
    # By default the rest is looked for up to 64 MiB away. A file whose rest is
    # further off cannot come back, and must be reported as damaged.
    away = count == 2 and not all(w[0][0] - REACH <= o and o + l <= w[0][0] + REACH for o, l in w)
    if how == 'two' and count == 2 and away:
        print('   ', n, 'has its second piece', (w[1][0] - w[0][0]) >> 20, 'MiB away: out of reach')
        far.append(n)
        if hit: bad(f'{n}: found, though out of reach')
        if not said or said['verdict'] != 'damaged': bad(f'{n}: out of reach, but {said}')
    if how == 'two' and count == 2 and not away:
        if not hit and (not said or said['verdict'] != 'damaged' or not any(w in said['reason'] for w in WHY)): bad(f'{n}: not joined, but {said}')
        t = tally.setdefault(kind, [0, 0]); t[1] += 1; t[0] += bool(hit)
        if hit and (len(hit['ranges']) != 2 or hit['quality']['verdict'] != 'complete'): bad(f'{n}: found, but not told as joined')
        if not hit and kind in ('png', 'zip'): bad(f'{n}: two pieces, not joined')
    if how == 'whole' and count == 1:
        want = {'mp4': ('cannot_tell',), 'pdf': ('complete', 'cannot_tell')}.get(n.split('.')[1], ('complete',))
        if not hit or hit['quality']['verdict'] not in want: bad(f'{n}: intact, but {hit and hit["quality"]}')
    if how in ('cut', 'overwritten', 'lost end', 'three') and count == {'lost end': 2, 'three': 3}.get(how, 1):
        if hit: bad(f'{n}: cannot be whole')
        if how in ('cut', 'overwritten') and (not said or said['verdict'] != 'damaged'): bad(f'{n}: {how}, but {said}')
print('joined by kind:', tally, 'out of reach:', far)
if far:
    # With a longer reach the ones that have checksums must all come back.
    again = [i['data'] for i in carve(f'far-{img}', '--pieces', '--reach', '512', '--types', 'png,zip') if len(i['ranges']) == 2]
    for n in far:
        if n not in jpgs and files[n] not in again: bad(f'{n}: not joined with a longer reach either')
# PNG and ZIP have checksums, so all must come back. JPEG has none: a join that
# cannot be told from a wrong one is left out, and the file is reported as
# damaged with the reason. JPEG files joined when last measured: 6 of 12 on FAT32
# with 4096-byte clusters, 3 of 12 with 512, 5 of 11 on NTFS: 14 of 35, or 40%.
# PNG 6 of 6, ZIP 11 of 11, wrong joins 0. The JPEG numbers must not fall:
floor = {'fat324096': 6, 'fat32512': 3, 'ntfs4096': 5}[fs + str(cluster)]
for kind in ('jpg', 'png', 'zip'):
    good, all_ = tally.get(kind, [0, 0])
    print(f'RATE {img} {kind}: {good} of {all_} joined')
    if all_ < (5 if kind == 'jpg' else 1): bad(f'only {all_} {kind} files lay in two pieces')
    elif good < (floor if kind == 'jpg' else all_): bad(f'only {good} of {all_} {kind} files came back')
print('FAIL' if fail else 'PASS', img)
os.remove(img)
sys.exit(fail)
P
fail=0
python3 test.py - fat32 300 4096 "$BIN" || fail=1
python3 test.py - fat32 80 512 "$BIN" || fail=1
python3 test.py - ntfs 160 4096 "$BIN" || fail=1

# The kind of data, on files whose kind is known.
mkdir kinds; cat other/d1.txt other/d2.txt > kinds/text; iconv -t UTF-16LE other/d1.txt > kinds/utf16; tail -c +20000 in/j01.jpg > kinds/jpeg
gzip -c other/d6.txt > kinds/deflate; openssl enc -aes-128-ctr -pbkdf2 -pass pass:x -in other/d6.txt -out kinds/dense; head -c 300000 /dev/zero > kinds/nothing
# Encrypted data right after compressed data must not be taken for more of it.
cat kinds/deflate kinds/dense kinds/dense kinds/dense kinds/dense kinds/dense kinds/dense kinds/dense kinds/dense > kinds/after
ffmpeg -v error -f lavfi -i testsrc2=d=6:s=640x480 -f mpegts kinds/video
python3 - "$BIN" <<'P' || fail=1
import os, subprocess, sys
words = {'text': 'text', 'utf16': 'text (UTF-16)', 'jpeg': 'JPEG', 'deflate': 'compressed data (deflate', 'dense': 'encrypted', 'after': 'encrypted', 'nothing': 'nothing', 'video': 'video'}
fail = 0
for n in sorted(os.listdir('kinds')):
    size = os.path.getsize('kinds/' + n)
    out = subprocess.run([sys.argv[1], 'kinds', 'kinds/' + n, '--block', '16384'], check=True, capture_output=True, text=True).stdout.splitlines()
    starts = [int(l.split()[0]) for l in out] + [size]
    share = {}
    for l, a, b in zip(out, starts, starts[1:]):
        k = l.split(None, 3)[3]; share[k] = share.get(k, 0) + (b - a) / size
    part = lambda w: sum(v for k, v in share.items() if k == w or w != 'text' and k.startswith(w))
    ok = part(words[n]) >= 0.9
    if n == 'after':
        packed = os.path.getsize('kinds/deflate') / size
        ok = abs(part(words[n]) - (1 - packed)) < 0.03 and abs(part(words['deflate']) - packed) < 0.03
    print('PASS' if ok else 'FAIL', n, {k: round(v, 2) for k, v in share.items()}); fail |= not ok
sys.exit(fail)
P
exit $fail
