#!/usr/bin/env bash
# DiskWitness against public test images made by NIST (CFReDS and CFTT), whose
# contents are published. See docs/VALIDATION.md for what the numbers mean.
#   tests/nist-images.sh recovery|carving|search
# Images come from NIST's own site into $NIST (default ./nist) and must match
# the hashes below. A result worse than the recorded one fails; so does a
# download that differs. Needs curl, lbzip2, poppler-utils, python3, and root
# to mount images read-only.
set -euo pipefail
export BIN=$(realpath "${BIN:-./target/release/diskwitness}")
SELF=$(realpath "$0"); SITE=https://cfreds-archive.nist.gov
NIST=$(realpath -m "${NIST:-nist}"); export NIST; mkdir -p "$NIST"
export W; W=$(mktemp -d -p "${RUNNER_TEMP:-/tmp}")
OUT=$(realpath -m "${OUT:-nist-results}"); mkdir -p "$OUT"
trap 'sudo umount "$W"/mnt/* 2>/dev/null || true; cp "$W"/{results,detail,setup}.txt "$OUT/" 2>/dev/null || true; rm -rf "$W"' EXIT
part() { sed -n "/^#=$1\$/,/^#=end\$/p" "$SELF" | sed '1d;$d'; }

get() { # fetch one file of the list below, unless it is there, and check it
  local want f="$NIST/$(basename "$1")"
  want=$(part hashes | awk -v p="$1" '$2 == p { print $1 }')
  [ -n "$want" ] || { echo "FAIL $1 is not in the list"; exit 1; }
  [ -f "$f" ] || { curl -sfL --retry 5 --retry-all-errors -o "$f.part" "$SITE/$1"; mv "$f.part" "$f"; }
  case ${#want} in 32) sum=md5sum ;; *) sum=sha256sum ;; esac
  [ "$($sum < "$f" | cut -d' ' -f1)" = "$want" ] || { echo "FAIL $1: not the file NIST published"; rm -f "$f"; exit 1; }
}
for f in $(part hashes | awk -v s="$1" '$3 == s { print $2 }'); do get "$f"; done
cd "$W"; mkdir mnt
part common > common.py; part "$1" > run.py
python3 run.py | tee results.txt

# Compare with the results recorded here: name, good, bad.
part known > known.txt
python3 - "$1" <<'PY'
import sys
def read(p): return {l.split()[1]: tuple(map(int, l.split()[2:4])) for l in open(p) if l.startswith(sys.argv[1] + ' ')}
known, now = read('known.txt'), read('results.txt')
worse = 0
for k in sorted(known.keys() | now.keys()):
    a, b = known.get(k), now.get(k)
    if a == b: continue
    bad = a is None or b is None or b[0] < a[0] or b[1] > a[1]
    worse += bad
    print('WORSE ' if bad else 'better', k, '(right, wrong) was', a, 'now', b)
print(f'FAIL: {worse} of {len(now)} results are worse than recorded in tests/nist-images.sh' if worse else f'{len(now)} results, none worse than recorded in tests/nist-images.sh')
sys.exit(bool(worse))
PY
exit
: <<'END_OF_PARTS'

#=common
import collections, glob, hashlib, json, mmap, os, re, shutil, subprocess, sys, unicodedata
BIN, NIST, W = os.environ['BIN'], os.environ['NIST'], os.environ['W']
detail = open('detail.txt', 'w')
def note(*a): print(*a, file=detail, flush=True)
def tool(*a):
    r = subprocess.run([BIN, *a], capture_output=True, text=True)
    if r.returncode: sys.exit(f'FAIL diskwitness {a[0]} on {a[1]}: {r.stderr[-600:]}')
    return r.stdout
def unpack(name):
    with open('i.dd', 'wb') as o: subprocess.run(['lbzip2', '-dc', f'{NIST}/{name}'], stdout=o, check=True)
#=end

#=recovery
# Every 512 bytes of NIST's test files say which file they are and which part
# of it, so a recovered file can be checked piece by piece.
exec(open('common.py').read())
LABEL = re.compile(rb'\nDFR\n(File|Tail|Block (\d+) Segment \d+ file) (.+?)(?: path (.*?))?\n\0')
def label(b):
    m = LABEL.match(b)
    if not m: return None
    return m[3].decode('utf8', 'replace'), 'tail' if m[1] == b'Tail' else int(m[2] or 0)
subprocess.run(['pdftotext', '-layout', f'{NIST}/setup-july-10-2012.pdf', 'setup.txt'], check=True)
text = open('setup.txt', encoding='utf8', errors='replace').read()
parts = re.split(r'\n[ \f]*\d+[ .]+Test Image +([\w-]+)[^\n]*\n', text)
setup = dict(zip(parts[1::2], parts[2::2]))
if len(setup) != 91: sys.exit(f'FAIL only {len(setup)} of 91 images described in the layout document: {sorted(setup)}')
# Case 04 uses names in many scripts; the labels inside use these instead.
SPELL = dict(Naan='नान', Pakora='پکوڑا', Seoul='서울', Walnut='گردو', Hummus='חומוס', Tagine='طاجين', Tea='чай',
             Vessel='Gefäß', BeiJing='北京', Tokyo='東京') | {'Mitsubishi-k': 'ミツビシ', 'Mitsubishi-h': 'みつびし'}
def same_name(got, want, fs):
    got = unicodedata.normalize('NFC', got)
    stem, dot, ext = want.partition('.')
    ok = {want, SPELL.get(stem, stem) + dot + ext}
    # FAT erases the first letter of short names.
    if fs.startswith('FAT'): ok |= {'_' + w[1:] for w in ok}
    return got in ok or got.upper() in {o.upper() for o in ok if o.startswith('_')}
KIND = dict(fat=['vfat'] * 3, xfat=['exfat'], ntfs=['ntfs-3g', 'ntfs3'], ext=['ext2', 'ext3', 'ext4'], osx=['hfsplus'] * 4)
def mounted(kind, vols):
    'Mount every volume read-only with the system\'s own driver.'
    for i, (off, size) in enumerate(vols):
        d = f'mnt/{i}'; os.makedirs(d, exist_ok=True)
        types = KIND[kind] if kind == 'ntfs' else ['ext4'] if kind == 'ext' else [KIND[kind][i]]
        for t in types:
            o = f'ro,loop,offset={off},sizelimit={size}' + (',noload' if kind == 'ext' else ',iocharset=utf8' if 'fat' in t else '')
            if not subprocess.run(['sudo', 'mount', '-t', t, '-o', o, 'i.dd', d], capture_output=True).returncode: break
        else: raise OSError(f'cannot mount volume {i}')
        yield i, off, d
    for i in range(len(vols)): subprocess.run(['sudo', 'umount', f'mnt/{i}'], capture_output=True)
def tree(d, what='f'):
    r = subprocess.run(['sudo', 'find', d, '-xdev', '-type', what, '-printf', '%P\\0'], capture_output=True, check=True)
    return [os.fsdecode(x) for x in r.stdout.split(b'\0') if x]
def data(p): return subprocess.run(['sudo', 'cat', p], capture_output=True).stdout

print('# image | deleted | still whole | recovered exactly | with the right name | wrong contents rated good or excellent | damaged and rated so')
total = collections.Counter()
for path in sorted(glob.glob(f'{NIST}/dfr-*.dd.bz2')):
    img = os.path.basename(path)[4:-7]; case, kind = img.rsplit('-', 1); key = f'{kind}-{case}'
    s = setup[key]
    unpack(os.path.basename(path))
    listing = 'l.json'; shutil.rmtree('out', ignore_errors=True)
    tool('undelete', 'i.dd', '--all', '--json', listing, '--out', 'out')
    j = json.load(open(listing)); rep = json.load(open('out/diskwitness-report.json'))['items']
    vols = [(v['offset'], v['length']) for v in j['volumes']]
    files = [e for e in j['entries'] if not e['is_dir']]
    if len(rep) != len(files): sys.exit(f'FAIL {img}: {len(files) - len(rep)} listed file(s) not written')
    if case in ('15', '16', '17'):
        # Nothing was deleted: the listing must match what the system sees.
        want, links = {}, set()
        for i, off, d in mounted(kind, vols):
            links |= {(off, unicodedata.normalize('NFC', '/' + p)) for p in tree(d, 'l')}
            for p in tree(d):
                if not p.startswith('$'): want[off, unicodedata.normalize('NFC', '/' + p)] = hashlib.sha256(data(f'{d}/{p}')).hexdigest()
        have = collections.defaultdict(set)
        for e, r in zip(files, rep):
            if not e['deleted']: have[e['volume_offset'], unicodedata.normalize('NFC', e['path'])].add(r['hashes']['sha256'])
        good = [k for k in want if want[k] in have.get(k, ())]
        for k in want:
            if k not in good: note(img, 'listed' if k in have else 'NOT LISTED', k)
        extra = [k for k in have if k not in want and k not in links and not k[1].startswith('/$')]
        for k in extra: note(img, 'extra', k)
        print('recovery', img, len(good), len(want) - len(good) + len(extra), f'| listing: {len(want)} files on the volume, {len(good)} listed with the same contents, {len(extra)} extra')
        continue
    # What is on the image, by label.
    f = open('i.dd', 'rb'); m = mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ)
    there = collections.defaultdict(dict)
    for x in re.finditer(rb'\nDFR\n', m):
        at = x.start()
        if at % 512: continue
        l = label(m[at:at + 512])
        if l: there[max((o for o, _ in vols if o <= at), default=0), l[0]][l[1]] = at
    sizes = {os.path.basename(a): (int(z), int(n), int(t)) for a, z, n, t in re.findall(r'^\s*(\S+)\s+(\d+)\s*\((\d+)\+(\d+)\)', s, re.M)}
    count = int(re.search(r'(\d+) files? deleted', s)[1]); summ = re.search(r'Summary: (\d+) (\d+) (\d+) (\d+)', s)
    if len(sizes) in (count, count // 4): gone = {k for k in there if k[1] in sizes}
    else:
        # The long tables are shortened: leave out what the system still sees.
        live = set()
        for i, off, d in mounted(kind, vols):
            for p in tree(d):
                l = label(data(f'{d}/{p}')[:512]); 
                if l: live.add((off, l[0]))
        gone = set(there) - live
    def blocks(v): return [x for x in v if x != 'tail']
    whole = {k for k in gone if (sizes[k[1]][1] == len(blocks(there[k])) and (not sizes[k[1]][2] or 'tail' in there[k]) if k[1] in sizes
             else sorted(blocks(there[k])) == list(range(len(blocks(there[k])))))}
    exact, named, wrong, honest = set(), set(), [], []
    tests = set(sizes) | {k[1] for k in there}
    for e, r in zip(files, rep):
        if not e['deleted']: continue
        labels, other = [], 0
        size = os.path.getsize(r['output_path'])
        with open(r['output_path'], 'rb') as g:
            while b := g.read(512):
                l = label(b); labels.append(l); other += b.startswith(b'Empty Sector ') or b'not used' in b[:64]
        owners = {l[0] for l in labels if l}
        test_file = owners or other or any(same_name(e['name'], n, e['fs']) for n in sizes) or re.match(r'x?[A-F]\d+-', e['name'])
        if not test_file: continue  # made by the system, not by NIST
        if e['name'].endswith('.lnk') or e['name'].startswith('symbolic-link'):
            note(img, 'not judged, a link has no labels', e['path'], size, e['chance']); continue
        n = labels[0][0] if labels and labels[0] else None
        seq = [l[1] for l in labels if l and l[0] == n]
        right = n and len(seq) == len(labels) and seq in (list(range(len(seq))), list(range(len(seq) - 1)) + ['tail'])
        if right and n in sizes: right = size == sizes[n][0]
        k = (e['volume_offset'], n)
        # Whole, but another test file's contents: the space was used again.
        if right and not same_name(e['name'], n, e['fs']) and not e['name'].startswith('hard-link'):
            right = not any(same_name(e['name'], o, e['fs']) for o in tests if o != n)
        if right and (k in gone or k not in there):
            exact.add(k)
            if same_name(e['name'], n, e['fs']): named.add(k)
            else: note(img, 'exact but named', e['path'], 'is', n)
        else:
            (wrong if e['chance'] in ('excellent', 'good') else honest).append(e)
            note(img, 'WRONG' if e['chance'] in ('excellent', 'good') else 'damaged', e['chance'], e['fs'], e['path'], size, 'holds', sorted(collections.Counter(l[0] if l else '-' for l in labels).items())[:4], e['note'] or '')
    for k in sorted(whole - exact): note(img, 'MISSED', k)
    nist = int(summ[2]) if summ else count
    if nist != len(whole) and exact <= whole: note(img, f'labels show {len(whole)} whole files, NIST says {nist}')
    m.close(); f.close()
    total.update({'deleted': count, 'whole': nist, 'exact': len(exact), 'named': len(named), 'wrong': len(wrong)})
    print('recovery', img, len(exact), len(wrong), f'| {count} | {nist} | {len(exact)} | {len(named)} | {len(wrong)} | {len(honest)}', flush=True)
print('#', dict(total))
#=end

#=carving
# A file can only be found by content if it lies in one piece, so that is
# looked up in the image itself: the original's bytes, one after the other.
exec(open('common.py').read())
import tarfile
os.makedirs('src')
for n in os.listdir(NIST):
    if n[0] != 'L' and not n.endswith('.tbz2') and not n.endswith('.pdf') or n in ('D1.pdf', 'D2.pdf'): shutil.copy(f'{NIST}/{n}', 'src/' + n)
def untar(name, into):
    os.makedirs(into, exist_ok=True)
    subprocess.run(f'lbzip2 -dc "{NIST}/{name}" | tar xf - -C {into} --strip-components=1', shell=True, check=True)
untar('graphic-src.tbz2', 'src2'); untar('graphic-images.tbz2', 'big')
PIC = ('.png', '.jpg', '.gif', '.bmp', '.tif', '.tiff', '.pcx')
def originals(d): return {n: open(f'{d}/{n}', 'rb').read() for n in sorted(os.listdir(d)) if n[0] != '.' and not n.endswith('.txt')}
small, large = originals('src'), originals('src2')
alone = {}
for n, d in {**small, **large}.items():  # each original by itself
    open('one', 'wb').write(d + bytes(-len(d) % 512)); shutil.rmtree('out', ignore_errors=True); tool('carve', 'one', 'out')
    r = json.load(open('out/diskwitness-report.json'))['items']
    alone[n] = next((i['length'] for i in r if i['source_offset'] == 0), 0)
    note('alone', n, 'size', len(d), 'found', alone[n], [(i['source_offset'], i['length'], i['output_path'][-4:]) for i in r[:4]])
print('# image | in one piece | found exactly | found with the wrong length | other finds')
def one(img, path, src, align='512'):
    f = open(path, 'rb'); m = mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ)
    at = collections.defaultdict(list)
    for n, d in src.items():
        p = m.find(d)
        while p >= 0: at[p].append(n); p = m.find(d, p + 1)
    shutil.rmtree('out', ignore_errors=True); tool('carve', path, 'out', '--align', align)
    found = json.load(open('out/diskwitness-report.json'))['items']
    exact, length, other = [], [], []
    for i in found:
        n = at.get(i['source_offset'])
        if n and i['hashes']['sha256'] == hashlib.sha256(src[n[0]]).hexdigest(): exact.append(n[0])
        elif n: length.append(n[0]); note(img, 'WRONG LENGTH', n[0], len(src[n[0]]), 'found as', i['length'])
        else: other.append(i); note(img, 'other', i['source_offset'] // 512, i['length'], i['output_path'][-5:], m[i['source_offset']:i['source_offset'] + 12])
    hits = {i['source_offset'] for i in found}
    for p in sorted(at):
        if p not in hits: note(img, 'MISSED', at[p][0], 'at', p, '' if p % 512 == 0 else '(not on a sector boundary)')
    print('carving', img, len(exact), len(length) + len(other), f'| {len(at)} | {len(exact)} | {len(length)} | {len(other)}', flush=True)
    note(img, 'exact', exact)
for n in sorted(x for x in os.listdir(NIST) if x[0] == 'L'):
    unpack(n); one(n[:-7], 'i.dd', small)
for n in sorted(os.listdir('big')):
    if n.endswith('.dd'):
        one(n.split('_')[0], f'big/{n}', large)
        if 'shifted' in n and 'not' not in n: one('graphic-shifted-align-1', f'big/{n}', large, '1')
#=end

#=search
exec(open('common.py').read())
import csv
def search(img, *words):
    tool('search', img, *words, '--csv', 'hits.csv'); return list(csv.DictReader(open('hits.csv', encoding='utf8', newline='')))
# Containers: each holds "The capital of X is Y, not Z." (NIST, content_info-2.txt)
PLACE = dict(zip='China', rar='Spain', tar='Nigeria', tar_gzip='Ethiopia', tar_bzip2='Italy', tar_xz='Colombia', cab='Russia', wim='Argentina',
             iso='Germany', cpio='Japan', alz='India', LZH='France', dmg='Sweden', tar_uue='Angola', sitx='Mexico', lha='Brazil', tar_z=None) | {'7z': 'England'}
print('# image | right | wrong or missed | ')
for img in ('files.dd', 'nested.dd'):
    note(img, tool('undelete', f'{NIST}/{img}', '--all'))
    hits = search(f'{NIST}/{img}', 'The capital of')
    got = collections.defaultdict(set)
    for h in hits:
        c = re.search(r'capital of ([A-Z][a-z]+)', h['context'])
        f = re.search(r'archive-(\w+)\.', h['file'] or ''); note(img, h['file'], '|', h['context'])
        if f: got[f[1]].add(c[1] if c else '?')
    names = sorted({x for x in re.findall(r'/(?:nested-)?archive-(\w+)\.', tool('undelete', f'{NIST}/{img}', '--all'))})
    ok = [n for n in names if got.get(n)]
    print('search', img, len(ok), len(names) - len(ok), f'| of {len(names)} containers, text found in: {", ".join(ok)}; not in: {", ".join(n for n in names if n not in ok)}')
# The Russian Tea Room: eight sections of a menu in UTF-16, high byte first.
RU = 'ЗАКУСКИ СУП БЛИНЫ ПИРОЖКИ МЯСО СЫР НАПИТКИ СЛАДКОЕ'.split()
EN = 'Appetizers;Soup;Pancakes;Meat pies;Meat and fish;Cheese and milk;Beverages;Dessert'.split(';')
img = f'{NIST}/CFReDS001.E01'
v = tool('verify', img); note(v)
print('search', 'tea-room-image-hash', int('VERIFIED' in v), int('VERIFIED' not in v), '| E01 opened and its stored hash matches')
tool('image', img, 'r.dd'); raw = open('r.dd', 'rb').read()
for name, words in (('tea-room-english', EN), ('tea-room-russian', RU)):
    assert all(w.encode('utf-16-be') in raw for w in words), 'the menu is not where NIST says'
    hits = search(img, *words); ok = {h['word'] for h in hits}
    for h in hits: note(name, h['offset'], h['encoding'], h['word'], '|', h['context'])
    print('search', name, len(ok), len(words) - len(ok), f'| of {len(words)} headings; not found: {", ".join(w for w in words if w not in ok) or "none"}')
# The same subject in UTF-8.
img = f'{NIST}/Cfreds001A001.dd'; raw = open(img, 'rb').read(); words = ['суп', 'рыба', 'сыр']
hits = search(img, *words); found = {(int(h['offset']), h['word']) for h in hits}
for code in ('utf-8', 'utf-16-le', 'utf-16-be'):
    want = {(x.start(), w) for w in words for x in re.finditer(re.escape(w.encode(code)), raw)}
    if want: print('search', f'russian-{code}', len(want & found), len(want - found), f'| of {len(want)} places where the words are, by a plain byte search')
#=end

#=known
recovery 01-ext 0 0
recovery 01-fat 3 0
recovery 01-ntfs 1 0
recovery 01-osx 2 0
recovery 01-recycle-ext 0 0
recovery 01-recycle-fat 3 0
recovery 01-recycle-ntfs 1 0
recovery 01-xfat 1 0
recovery 02-ext 0 0
recovery 02-fat 0 0
recovery 02-ntfs 1 0
recovery 02-xfat 1 0
recovery 03-ext 0 0
recovery 03-fat 0 0
recovery 03-ntfs 1 0
recovery 03-xfat 1 0
recovery 04-ext 0 0
recovery 04-fat 36 0
recovery 04-ntfs 12 0
recovery 04-osx 24 0
recovery 04-xfat 12 0
recovery 05-braid-ext 0 0
recovery 05-braid-fat 0 6
recovery 05-braid-ntfs 2 0
recovery 05-braid-xfat 2 0
recovery 05-ext 0 0
recovery 05-fat 0 0
recovery 05-nest-ext 0 0
recovery 05-nest-fat 0 0
recovery 05-nest-ntfs 2 0
recovery 05-nest-xfat 2 0
recovery 05-ntfs 2 0
recovery 05-xfat 2 0
recovery 06-ext 2 0
recovery 06-fat 0 3
recovery 06-ntfs 1 0
recovery 06-xfat 1 0
recovery 07-ext 2 6
recovery 07-fat 6 3
recovery 07-ntfs 2 1
recovery 07-one-ext 1 2
recovery 07-one-fat 3 2
recovery 07-one-ntfs 1 1
recovery 07-one-xfat 1 0
recovery 07-two-ext 0 0
recovery 07-two-fat 0 0
recovery 07-two-ntfs 0 0
recovery 07-two-xfat 0 0
recovery 07-xfat 3 0
recovery 08-ext 4 15
recovery 08-fat 30 12
recovery 08-ntfs 10 3
recovery 08-xfat 13 0
recovery 09-ext 0 0
recovery 09-fat 780 0
recovery 09-ntfs 260 0
recovery 09-xfat 260 0
recovery 10-ext 407 0
recovery 10-fat 780 0
recovery 10-ntfs 260 0
recovery 10-xfat 260 0
recovery 11-compress-ntfs 0 3
recovery 11-ext 0 0
recovery 11-fat 9 0
recovery 11-mft-ntfs 3 0
recovery 11-ntfs 3 0
recovery 11-xfat 3 0
recovery 12-ext 0 3
recovery 12-fat 9 18
recovery 12-ntfs 9 0
recovery 12-xfat 9 0
recovery 13-ext 2 0
recovery 13-fat 57 87
recovery 13-ntfs 92 4
recovery 13-xfat 90 13
recovery 14-ext 0 0
recovery 14-fat 6 0
recovery 14-ntfs 6 0
recovery 14-xfat 0 0
recovery 15-ext 12 3
recovery 15-fat 21 0
recovery 15-ntfs 10 1
recovery 15-xfat 10 0
recovery 16-ext 3066 0
recovery 16-fat 3066 0
recovery 16-ntfs 1022 0
recovery 16-xfat 1025 0
recovery 17-ext 135 0
recovery 17-fat 135 0
recovery 17-ntfs 45 0
recovery 17-xfat 48 0
carving L0_Archive 3 1
carving L0_Audio 0 3
carving L0_Documents 5 2
carving L0_Graphic 5 0
carving L0_Video 3 0
carving L1_Archive 3 1
carving L1_Audio 0 3
carving L1_Documents 5 2
carving L1_Graphic 5 0
carving L1_Video 3 0
carving L2_Archive 0 3
carving L2_Audio 0 3
carving L2_Documents 0 3
carving L2_Graphic 0 2
carving L2_Video 0 3
carving L3_Archive 0 1
carving L3_Audio 0 3
carving L3_Documents 0 2
carving L3_Graphic 0 0
carving L3_Video 0 0
carving L4_Archive 2 1
carving L4_Audio 0 3
carving L4_Documents 2 4
carving L4_Graphic 2 1
carving L4_Video 1 3
carving L5_Archive 0 2
carving L5_Audio 0 3
carving L5_Documents 0 3
carving L5_Graphic 0 1
carving L5_Video 0 3
carving graphic-basic 40 0
carving graphic-braid 10 2
carving graphic-disorder 0 6
carving graphic-nofill 40 0
carving graphic-notshifted 40 0
carving graphic-partials 9 5
carving graphic-shifted 0 0
carving graphic-shifted-align-1 40 0
carving graphic-simple-frag 10 12
search files.dd 7 11
search nested.dd 5 10
search tea-room-image-hash 1 0
search tea-room-english 8 0
search tea-room-russian 0 8
search russian-utf-8 6 0
search russian-utf-16-be 0 4
#=end

#=hashes
# SHA-256 of what NIST served on 2026-12-23: NIST publishes no hash for these.
1f98fc96dfc8fe8ae53f51be391f47fcb08065d9f94aafbaa9d6d479382b0cea dfr-images/dfr-01-ext.dd.bz2 recovery
839508d87deb460de3e161f71a4cd9c662196aa0abdc8dbab0d40bb07451966d dfr-images/dfr-01-recycle-ext.dd.bz2 recovery
72310d50e5a5ac2e9932866ca1182fafd5e44d8b7ee76a1420c8e9113bc4919f dfr-images/dfr-02-ext.dd.bz2 recovery
6e6338a899d4f3063a09b7a45d4d0b2c63f46668178a5c0a5eb3f4062f4d2545 dfr-images/dfr-03-ext.dd.bz2 recovery
05c4fba0346909533e87887bb4d547f7d29a355c94113fcaf8038c102b0e0b0f dfr-images/dfr-04-ext.dd.bz2 recovery
68f9c19d45b7f8fff95960365e052da6f477d91c73400ec624c837cd1d4a0981 dfr-images/dfr-05-ext.dd.bz2 recovery
16a4213377f85373a6330e31fc24bf311a87352abd05f9cee352431732f640d1 dfr-images/dfr-05-braid-ext.dd.bz2 recovery
4ae15b0264264a9610f8110346578b9ea54982d2a4d27bad903a030562246e7f dfr-images/dfr-05-nest-ext.dd.bz2 recovery
90a4c5368a6ad85ff0385c5099f50039f5a2dcbe0b755bc176e1ed3042df4d9c dfr-images/dfr-06-ext.dd.bz2 recovery
5926c64afd6fed3178bcabbed77f3b88fd862e3999f5fe1da5f0124a21ea80fe dfr-images/dfr-07-ext.dd.bz2 recovery
e4cb54ad9aafcde4e9bbb6a1edba03a1e04b8c24206d75ab903a38e99a088417 dfr-images/dfr-07-one-ext.dd.bz2 recovery
cea75b9b617f16764e0df1502ca8c9279b438621f753fc906dbf855d51f9f3c0 dfr-images/dfr-07-two-ext.dd.bz2 recovery
23d3551b4915d3e7fb679d8697c2c96e9087dc5d2816d175d5dc08a4ea61080e dfr-images/dfr-08-ext.dd.bz2 recovery
7e60f3d3f5be8b1d44bbc6ea03b475c6f798255074b7ad05a8cb7e993dc515cc dfr-images/dfr-09-ext.dd.bz2 recovery
63f5f88a8b2ab030295614ebdf73163ae3e6a97d08a1ca46be6f0b0548d328c5 dfr-images/dfr-10-ext.dd.bz2 recovery
090172591101e9d1f4124c07b1ba810fa693d5d26c891bfb5561701975b12984 dfr-images/dfr-11-ext.dd.bz2 recovery
77f073a940742272a0b68ee3b9dfc04183c917cb10b7aaa7e568a091b789ddba dfr-images/dfr-12-ext.dd.bz2 recovery
9de19552a754e3dc737acc52d97279ecb29c586c716a80c10747e27aba51bb94 dfr-images/dfr-13-ext.dd.bz2 recovery
d0c5a0c604c681eced2a455692731c20447d6f0c47cd5ac3d44f0900480f36ed dfr-images/dfr-14-ext.dd.bz2 recovery
522d8c46e5875d9b18b09d9b932c9f0a2603d92b3902ff9df97859c010097ef1 dfr-images/dfr-15-ext.dd.bz2 recovery
87e1e99763192dec5d4d46f818eff338564fbc1751848ee9983ef416d56f0d52 dfr-images/dfr-16-ext.dd.bz2 recovery
fb671d6dfac2eca6d16d8bbe9d791c408746ef8c22e017090cb0cae51cad4ed9 dfr-images/dfr-17-ext.dd.bz2 recovery
4a9df428d55e5c6836f998882e36f77b595bd5bcbed077cb4cbbd25c593bce46 dfr-images/dfr-01-fat.dd.bz2 recovery
bcd7d7f606d6c75757ac030221b665843984fcc5b6a7d6ea84fa55b33e66065a dfr-images/dfr-01-recycle-fat.dd.bz2 recovery
460832716f0dc1d2817f7d2cd46a46f5f4418da6556287daa53e4d9a932dcc0a dfr-images/dfr-02-fat.dd.bz2 recovery
ec597baadd494b9e6967fd10c9a3dfeaf89991479632404627dbb3c27d4e0e4f dfr-images/dfr-03-fat.dd.bz2 recovery
362c3ebe6cbce32d23cc4d9dfdd92b9c342123b1e1a28544246f6baab8ee6e34 dfr-images/dfr-04-fat.dd.bz2 recovery
d3a08dbd39bfa6aee4326e8668f1874cf3674ea69b11e14dcd0c71838448df79 dfr-images/dfr-05-fat.dd.bz2 recovery
f3d6ba609fa31a994745dc641b0b0cf68b83eb3cadec8f2de1255975351975c7 dfr-images/dfr-05-braid-fat.dd.bz2 recovery
f521268132e9a29d30cf00e33fb09c6ff6a980f7106687ff1fffaafab304ee9d dfr-images/dfr-05-nest-fat.dd.bz2 recovery
4e3a623fc849f015300eae479de3b402e89c864d08ef65697889b6cebf900c97 dfr-images/dfr-06-fat.dd.bz2 recovery
a101b1dd8b649c76d5dbceeaade9e2c6c623553c4af0eb2bba8d14915bc02f65 dfr-images/dfr-07-fat.dd.bz2 recovery
fc28a885c227fc34f5c9d88f8c821d6d7d446bfc91adc811529ddc961a5b1552 dfr-images/dfr-07-one-fat.dd.bz2 recovery
1b3e6f7de5eb33247b7fe421902f0d4de10b2dfd5c8f2a72deee0047f770fb78 dfr-images/dfr-07-two-fat.dd.bz2 recovery
724df83258c2f9f8159c13e75bf954e000723044927095d89f8aef8f36d393f3 dfr-images/dfr-08-fat.dd.bz2 recovery
0b606e2355067eca793d712b3215facde16598ddc9a76a97e222474c96942411 dfr-images/dfr-09-fat.dd.bz2 recovery
aaf2852203c20418a6550ba3900586aff8c4ded2d6def35b6d0e2b7d67f56f85 dfr-images/dfr-10-fat.dd.bz2 recovery
c88b9a683e920a3f0c5c70614a2074e4a2042c52ba550cf83a250e5d11006c79 dfr-images/dfr-11-fat.dd.bz2 recovery
fd0ae94e204d59183629dc1147e60249c846683afe9958845de1d28020b05017 dfr-images/dfr-12-fat.dd.bz2 recovery
6a1c17288563fdb04bc25b38fde683305f4ca7935b6285ebfab9403e5edc7b22 dfr-images/dfr-13-fat.dd.bz2 recovery
67c879198ddbacc93c045c9b8a96bc513b64eef85ef1b65065aa9387b8e3a9e9 dfr-images/dfr-14-fat.dd.bz2 recovery
e4d510d519f692ae2b3ad86bd0ecddafc073a3d5fc99d49ffa1367bcc43dbb06 dfr-images/dfr-15-fat.dd.bz2 recovery
289240afd4d011a7e767b543c9477357cffd1b4cfb158c3f232ac034eb87e4b4 dfr-images/dfr-16-fat.dd.bz2 recovery
8bcaadf72bdd145b2aa635fcdf88f33155f90fd57897247a9ec117bd091101b4 dfr-images/dfr-17-fat.dd.bz2 recovery
9625d8946bc7712953d0ca7e73e4eaeff26381006951d3f7603d1797b50d19e0 dfr-images/dfr-01-ntfs.dd.bz2 recovery
ca45532085e8e9b2c6ffde2965e1442ffe4eb32cd5a0b3ef28b0b5514be41211 dfr-images/dfr-01-recycle-ntfs.dd.bz2 recovery
18ff23026ad7ed8fe6d93eca00200b0ede031c6ee4e760f52e62aee397d87844 dfr-images/dfr-02-ntfs.dd.bz2 recovery
1f836037afa45e97992f6c1e983b0f0b89de1db859ff962d43bb628813bd992e dfr-images/dfr-03-ntfs.dd.bz2 recovery
ea057626bfbd419f52b743763ad52c82c4b16bfaecc53b12dc9f0219cedae931 dfr-images/dfr-04-ntfs.dd.bz2 recovery
d425e26bcec7e9f9667ebc21e683da269e69bd1117d89afc6cce604e06c9f938 dfr-images/dfr-05-ntfs.dd.bz2 recovery
86524dd5a98d710e66905c6087c15a2c046a8fb70c3b2d327dbcb4eb6bcf17a8 dfr-images/dfr-05-braid-ntfs.dd.bz2 recovery
26a662dc84a8fd8efb84e0670b107789e26ffae6e098ad6a9116413cf8cef0aa dfr-images/dfr-05-nest-ntfs.dd.bz2 recovery
4a463ea98d14ba9c37f0e224e683df853c37082247c69c420fb732688ab9574d dfr-images/dfr-06-ntfs.dd.bz2 recovery
45ffe6dd4030d05dacb70e0147c4e73cf3a7e94bd6cf532e4f3c2ce6dcb86360 dfr-images/dfr-07-ntfs.dd.bz2 recovery
7d7ae66abc5e83cec065876612c978a5e25fc29accdf4c8056c454974850894c dfr-images/dfr-07-one-ntfs.dd.bz2 recovery
13030782980d3f64d372ef00b4575f82f804ac1c45181c0bd1d55aae1faf7ad7 dfr-images/dfr-07-two-ntfs.dd.bz2 recovery
31adfd92e56cc09b59cbe6991045546c30bf1d12e04ada5ab6aa2c5f527be6e6 dfr-images/dfr-08-ntfs.dd.bz2 recovery
bf19464bc2f6956dfa0dcf2db1d5fb9a97235a710f319265b77cd15d5d96085c dfr-images/dfr-09-ntfs.dd.bz2 recovery
965b8720b04fb5e088585ee4dba37f96ba18138f85a467e85d8ad6d81b6dd98e dfr-images/dfr-10-ntfs.dd.bz2 recovery
2490bada431f489ff5830a589f5f694a7ac18585dab127717576dba911b4e10d dfr-images/dfr-11-ntfs.dd.bz2 recovery
0645da1fcf0c8b03e16c86a67cad8c41bfbe8ee1713aaba941642b92dc88e046 dfr-images/dfr-11-mft-ntfs.dd.bz2 recovery
7f796dec9dccbc7d05c0a1d4e1415dbe2b49eb533a8e667ace68e66fab8b58b9 dfr-images/dfr-11-compress-ntfs.dd.bz2 recovery
3446b25052c57cfd4f685437debdb9c2b42577caeb9678f922c01daade1624f7 dfr-images/dfr-12-ntfs.dd.bz2 recovery
4f2bb529b7803ec89e770d0733ea393f0deb4a43c7d3d6f271fe15f26f6c6856 dfr-images/dfr-13-ntfs.dd.bz2 recovery
5517a645f5aee480aaf72c82e737b13903f57e0d78bb6a511b3eec4ac445a7de dfr-images/dfr-14-ntfs.dd.bz2 recovery
a455f05cad653297595c5b98514f80e9f97aaa8b264a115f5be497322214af07 dfr-images/dfr-15-ntfs.dd.bz2 recovery
125af41e6fc60437e268e9def2db95c952095466852863607f49082c7a57566a dfr-images/dfr-16-ntfs.dd.bz2 recovery
bc3ed47c055f4cb6d474c76f489e45e281dbcb8349d8e3c3ccbd9a803a377666 dfr-images/dfr-17-ntfs.dd.bz2 recovery
4ce2864c1ab4353fb26fc3bd7d5a2ec8fb90cfccaa14e26aef646305efb1ddc5 dfr-images/dfr-01-xfat.dd.bz2 recovery
84727f96984bcac0b61f9fa67b376a5b8884ef83e42d4a17455b4c0a1f21a951 dfr-images/dfr-02-xfat.dd.bz2 recovery
271edaa5ec7dad75bf9d5be235b164ef16acb6554c18c2c96ef35ec840bb5555 dfr-images/dfr-03-xfat.dd.bz2 recovery
b6f7ab11bce20bd02ff6c1b689ca35098cb8b8757c411bd765a9e46ad58f73c7 dfr-images/dfr-04-xfat.dd.bz2 recovery
0ce5d5dde2d351b6fc076901d9342ecec3719b93c53c8e224cebbc4f228d1f57 dfr-images/dfr-05-xfat.dd.bz2 recovery
c4f01410d6f0a7f759f867eb6ca7945d550e624cb421edd91d478c35c470b855 dfr-images/dfr-05-braid-xfat.dd.bz2 recovery
ce0472cc193d0923e787dab8cce99c5000826a06cd69efc5507097e3e25c3ec8 dfr-images/dfr-05-nest-xfat.dd.bz2 recovery
0c5b06fe0cef21f46533b214d3f0ecfe2fe1b499a7027a4389e50ca49b9ba4a9 dfr-images/dfr-06-xfat.dd.bz2 recovery
15720cdb99927ad2c333130fb308718165cb09c1404737e7c638d9d9b51ca65b dfr-images/dfr-07-xfat.dd.bz2 recovery
da47c444bb520ba1241c46cad7740dd698815bfe9b18c98b8f89521146da2f3f dfr-images/dfr-07-one-xfat.dd.bz2 recovery
f239191e0441931cbf9024c01fc1dd4db5b2e291be2e525aa663252038bebdf6 dfr-images/dfr-07-two-xfat.dd.bz2 recovery
8a5caac60b4d802dcdb1000d784eb604dddaad47abc736c5ed4558ba844c990a dfr-images/dfr-08-xfat.dd.bz2 recovery
d506e79b4aa2e62fe29fee50d543b886db19a5b895d3f1f3acb50f08536531c5 dfr-images/dfr-09-xfat.dd.bz2 recovery
2f76f3b41613ff5b5ed40608998934f5c259c0dff5ec8c68fd6a3ec870ea6daf dfr-images/dfr-10-xfat.dd.bz2 recovery
7fc36a9f1f51b7b867c6ee09e5366db071991e1d2bfb103717764c7f09326389 dfr-images/dfr-11-xfat.dd.bz2 recovery
8a84d6a8152cfe0a414a744ec47b445586ed728adbd56752f50301b8b06b6301 dfr-images/dfr-12-xfat.dd.bz2 recovery
d140b849e883747638b517426133176d1a47b8917802271fc8dd0ae678d13280 dfr-images/dfr-13-xfat.dd.bz2 recovery
aed2e8fe9d610ad7c22f6d46aba73a0a2ad3e1906d9b57f4ff881951c5c8f78d dfr-images/dfr-14-xfat.dd.bz2 recovery
4924532286809be83f269443b0d2822c0c50b493757c1cc18990de05071abfc1 dfr-images/dfr-15-xfat.dd.bz2 recovery
5661beda4b6160129ee058c4276b3cb6f2ed8e1a036fd607167dbf558516f8fa dfr-images/dfr-16-xfat.dd.bz2 recovery
3c7d1b7d170980ae26f063ae997c5a90d0335716122ee5a8c4480b003e803d19 dfr-images/dfr-17-xfat.dd.bz2 recovery
dc805d9f30538e6f8ffeed89c870e9fd2b88fd7094a922865f6ad3887e0134a5 dfr-images/dfr-01-osx.dd.bz2 recovery
a85ceda4a3f843105f652b3181870a4ee0df6426bf991ce6cb1956d3dd099dc7 dfr-images/dfr-04-osx.dd.bz2 recovery
f42400e3f2185c7765b6e9117038604adf96474559456b89cffbf7cc88270444 FileCarving/TestFiles/Archive/arc1.7z carving
fe24bdc2e723c6ebd5f060cbb23fb8b4594d38c96aece49d31e2e6d350c52174 FileCarving/TestFiles/Archive/arc2.bz2 carving
74e1deb88a4440a94b7fab27b924bffd1f2fa34ca013ac9c71f8b2a03384c5e1 FileCarving/TestFiles/Archive/arc3.gz carving
79caeca6671d7fabd011c7af0a08136430c759e16d88cf166ea38a9ec3776886 FileCarving/TestFiles/Archive/arc4.tar carving
3aaa4d44c7428b537325677db0fb24f4456df85a45cfbb298b3fc004c3fe3abc FileCarving/TestFiles/Archive/arc5.wim carving
7d5b5d98fc6a3b06cecb572313e183740174fc3d2d9362408c8e8570ac46c69a FileCarving/TestFiles/Archive/arc6.rar carving
1b61339346e0d7de4426aadbd92331fe98f9ff5a22c9e1e165aa2fc964339c7a FileCarving/TestFiles/Archive/arc7.zip carving
298e510a4c35e453d6bf4f1ddb470199a3553fd7f7911c2d45f0eeff8daa9ccd FileCarving/TestFiles/Audio/audio1.mp3 carving
85ca481bf0142f652174a4aedb830ed99ad5c0d2b19cb1fe5068b6165c1b7053 FileCarving/TestFiles/Audio/audio2.wav carving
451441c77b2163f4e4f5acb922caa149d47b2cb6acd7503d0e0cf2f4792013f1 FileCarving/TestFiles/Audio/audio3.au carving
d1248c275e574f62f7731c81f8d60c3f572dadd32fd62a716fe27a4237b9f213 FileCarving/TestFiles/Audio/audio4.wma carving
4e012ba95ef7ef34a1c6d6fec141442c774df7699b933c23c1c2fff49b6aac63 FileCarving/TestFiles/Document/D1.pdf carving
94c13c1555cd082129b723dcdd799ce0324cb026b89cfea2a925642f399c0806 FileCarving/TestFiles/Document/D2.pdf carving
1431787c5cc274b75ddf527c8c4db911fca7e9c6a7b926313d5898f71b8fd0b7 FileCarving/TestFiles/Document/D3.xlsx carving
aab0881727cb2c822e02affd9c6d44f0c2ab7a8354fecc70b193803644abd98a FileCarving/TestFiles/Document/D4.xlsx carving
9176243505743457d9ebcd9e1519582fb97dedc8be6626aaf5354be49db3ec6d FileCarving/TestFiles/Document/D5.docx carving
37228d7ad5e19850c55af5d478db2c41604530af7a7ec89f28be0b4cbf91680e FileCarving/TestFiles/Document/D6.docx carving
9cafda72f2e53ebbeb09076189e7a92224f4ca3e131ccc87ad9544a5d7957ded FileCarving/TestFiles/Document/D7.pptx carving
9779c1ee5174f00f7d4130204c506a0e65d0be02d12d54ba2800f632ff95ca5b FileCarving/TestFiles/Graphic/000_0021.png carving
2d5e6b820c9d270bfaf448ccb431b33a5544463dd576291f8fc20e0ec1bf2342 FileCarving/TestFiles/Graphic/100_0018.tif carving
5a76d672577348970c52f1b8dc107ca945070c48b753225013a595bdbb7a9373 FileCarving/TestFiles/Graphic/100_0183.gif carving
9114474b6de14e75af17dbeb986ee6d6d15eb9649466601f80fdf9fc03a61fd1 FileCarving/TestFiles/Graphic/100_0304crop.bmp carving
d9bd82fd7b26ebf90b80c5f0efe88d897c0ca25cf38380b37bd1e2244d75cf64 FileCarving/TestFiles/Graphic/02010025.pcx carving
6ae594d44bfa5e51babc212fc9b45fa020353b5e4699ad8ee0e6bf5762763f60 FileCarving/TestFiles/Graphic/02010026.jpg carving
4f99dcc33967f1739a4448e9ec61ad85e3b20b4a1e70a63a62ae69d66b42ed5a FileCarving/TestFiles/Graphic/09260002.jpg carving
0ee69d3b50e9e0fa83d4d1f022510f99d4d013fd42fa4da5804d5fe0c66ffda4 FileCarving/TestFiles/Video/vid1.mp4 carving
e0063e655acae16079cc8bae5ad1862d52b449f5aad919d311c9222f63f38693 FileCarving/TestFiles/Video/vid2.avi carving
a080ef2d7afce448e981e9eceaed709beffc073dccdea12f7b6fe08c3c891323 FileCarving/TestFiles/Video/vid3.mov carving
e846f9806e5c9f471f4be8c40f435aece8c42d64966db79960d248eed071f198 FileCarving/TestFiles/Video/vid4.flv carving
b5332c2cb5be61711e1f15efd9438e1505b94b75cb0e9980ad0cab12ec884878 FileCarving/TestFiles/Video/vid5.mpg carving
a2363a893e588db5d4456e0e8028d39abfdbadc7fe6858ec43d8665f3d29b109 FileCarving/TestFiles/Video/vid6.wmv carving
939ae4cf939937783786c7e20ffb084401c151f38933c3f7f1b3ceceb0a46a35 FileCarving/Images/L0_Graphic.dd.bz2 carving
8a36c4a914c00951d5e343e6bb282bf29b85de400cd6a2e1ef7a8f5398ffbb33 FileCarving/Images/L1_Graphic.dd.bz2 carving
50d93350a7539c4881c13710b227fc6091af317dbe602df5d388bf225160cfba FileCarving/Images/L2_Graphic.dd.bz2 carving
0f969121bf27785b5b7294947b840546a06215bb84c3735ed10c974ac70efcff FileCarving/Images/L3_Graphic.dd.bz2 carving
8287a0add771cfaa45363b4015b09483e07a3602bbb746b757d8d449ad706b6a FileCarving/Images/L4_Graphic.dd.bz2 carving
e72e82e3da8cfd5aa72e1822ec22738622c17cbce9aca9bc1de76d4d2fecdbae FileCarving/Images/L5_Graphic.dd.bz2 carving
a3bda185c710d326c172ea3b078d64eeb976efe04c244fecd10a15d4886b3500 FileCarving/Images/L0_Documents.dd.bz2 carving
a3bda185c710d326c172ea3b078d64eeb976efe04c244fecd10a15d4886b3500 FileCarving/Images/L1_Documents.dd.bz2 carving
3ed8b6c8c61c4ab36ccd2ecffd1b829fcc0892c07d57821fa33f984ac9cceb55 FileCarving/Images/L2_Documents.dd.bz2 carving
031b082f2ae9c212040e569224399b235ce37a1c746b05a5a4d810529096428e FileCarving/Images/L3_Documents.dd.bz2 carving
b0757ed0cad5ad8bb267fbd47e97ea1b738ce754a03deee838580c3977611c02 FileCarving/Images/L4_Documents.dd.bz2 carving
0bd14d39627ef117ed9f69644fbdffc5191e175bb96c22fbbde5bd31edf5117d FileCarving/Images/L5_Documents.dd.bz2 carving
0c367b6351026a08988fd56f833c08e0aa911369e09a25cfc4a4ebaea2701f8a FileCarving/Images/L0_Archive.dd.bz2 carving
0c367b6351026a08988fd56f833c08e0aa911369e09a25cfc4a4ebaea2701f8a FileCarving/Images/L1_Archive.dd.bz2 carving
c13503af1178b99287c6873d3031d72c711d530bce717ee38e82cd4dc1178055 FileCarving/Images/L2_Archive.dd.bz2 carving
119b469042d7b71ad1b21dc5a4b6fadd94a111126835c29b7655c7d52018b36a FileCarving/Images/L3_Archive.dd.bz2 carving
850fff11cbb01e697f87427bd5e2a5884a00bbe33d45b035d7e30efd8dfcafef FileCarving/Images/L4_Archive.dd.bz2 carving
e3f905e4e6813bbc3157f126097cc11b069033165b7a5fa063d984a8c91a343d FileCarving/Images/L5_Archive.dd.bz2 carving
f7ab89643698ce94f29c5e4601708712bf2597ab9139f85aec4edec4eeece5d2 FileCarving/Images/L0_Audio.dd.bz2 carving
f7ab89643698ce94f29c5e4601708712bf2597ab9139f85aec4edec4eeece5d2 FileCarving/Images/L1_Audio.dd.bz2 carving
cca1db46d45aaa27443fca764296108bb5d81abb10d0914b2ce877c26e3f9af3 FileCarving/Images/L2_Audio.dd.bz2 carving
ce87ec818b24e2d573f3a8b1c9afc89971cb02613e288a66d3f1f17f99494f16 FileCarving/Images/L3_Audio.dd.bz2 carving
b16b54fa1afd13ec12fd392d917f871affc79e37e82f151e22f318ea601fefc1 FileCarving/Images/L4_Audio.dd.bz2 carving
fb0598da464930396f0047ae5d49ac476e543f9f25bc79bfa0f970dcbe730c52 FileCarving/Images/L5_Audio.dd.bz2 carving
91f4bc9c1a7fafdc82088a1c08a457bbfb7a9df6aa520d066054ae20b2502b50 FileCarving/Images/L0_Video.dd.bz2 carving
91f4bc9c1a7fafdc82088a1c08a457bbfb7a9df6aa520d066054ae20b2502b50 FileCarving/Images/L1_Video.dd.bz2 carving
7342ffad28537da90c7e5c2284176ae891bd255effd32e6e9a9967ba85a81222 FileCarving/Images/L2_Video.dd.bz2 carving
37ee5b474d440995f2e4931e18a8a6af43054aa8bbeb19eb2842433c9a36a051 FileCarving/Images/L3_Video.dd.bz2 carving
2d4876890b293fadf5055231a5e80bfc2583bf8b74273a8f8a2d9ee0e54a09a3 FileCarving/Images/L4_Video.dd.bz2 carving
7e0855b3cfee72db35c2b7d26adefe6245d0ec8da8ba612fe370763e2f9fed4c FileCarving/Images/L5_Video.dd.bz2 carving
7cd45b67b742ca4b735d73a0fe7eb4308909faf8d9772188b2089cf32eb68f63 001/CFReDS001.E01 search
ae220d69535e1c5af57fd0e9f97b80c43c3766df80418edfbcab805fd61ceaa9 images/utf-8/Cfreds001A001.dd search
86b5a888e60f1127ac77e57929dd64bd4346af882f904ddd45ba7d90afbc803e dfr-images/setup-july-10-2012.pdf recovery
# MD5 published by NIST.
bdc3bf33f5b818ba8368bdd016db6b7b FileCarvingTestReport/graphic-images.tbz2 carving
0e9a38012b5f1a59a1e9537c6ab39ece FileCarvingTestReport/graphic-src.tbz2 carving
6782bae87146dd8bb4dc06ee7462d572 StringSearching/files.dd search
32403bb3ece71cac2a00bed4c3547544 StringSearching/nested.dd search
#=end
END_OF_PARTS
