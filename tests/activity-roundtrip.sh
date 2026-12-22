#!/usr/bin/env bash
# Traces on a real NTFS disk: history written by real Chrome and by SQLite in
# WAL mode, and photos tagged by ExifTool. Some files are deleted first.
set -euo pipefail
BIN=$(realpath "${BIN:-./target/debug/diskwitness}")
W=$(mktemp -d); mkdir "$W/mnt" "$W/www"
trap 'sudo umount "$W/mnt" 2>/dev/null || true; kill %1 2>/dev/null || true; rm -rf "$W"' EXIT
fail=0
has() { if grep -qE "$2" "$W/a.csv"; then echo "PASS $1"; else echo "FAIL $1"; fail=1; fi; }

truncate -s 128M "$W/d.img"; mkntfs -F -Q "$W/d.img" >/dev/null
sudo mount -t ntfs-3g -o "loop,uid=$(id -u),gid=$(id -g)" "$W/d.img" "$W/mnt"
P="$W/mnt/Users/Ann"
mkdir -p "$P/Pictures" "$P/AppData/Local/Google/Chrome/User Data/Default" "$P/AppData/Roaming/Mozilla/Firefox/Profiles/x.default" "$W/mnt/Users/Bob/Library/Safari"
python3 - "$P" "$W" <<'PY'
import sqlite3, sys, shutil, os, time
p, w = sys.argv[1:]
ch = lambda t: (t + 11644473600) * 1000000
# Chrome: two generations, the newest only in the write-ahead log.
d = sqlite3.connect(w + "/History"); d.execute("pragma journal_mode=wal"); d.execute("pragma wal_autocheckpoint=0")
d.executescript("""create table urls(id INTEGER PRIMARY KEY AUTOINCREMENT,url LONGVARCHAR,title LONGVARCHAR,visit_count INTEGER DEFAULT 0 NOT NULL,last_visit_time INTEGER NOT NULL);
create table visits(id INTEGER PRIMARY KEY AUTOINCREMENT,url INTEGER NOT NULL,visit_time INTEGER NOT NULL,from_visit INTEGER);
create table downloads (id INTEGER PRIMARY KEY,guid VARCHAR NOT NULL,current_path LONGVARCHAR NOT NULL,target_path LONGVARCHAR NOT NULL,start_time INTEGER NOT NULL,received_bytes INTEGER NOT NULL,total_bytes INTEGER NOT NULL,tab_url VARCHAR NOT NULL);""")
for i in range(3000):
    d.execute("insert into urls(url,title,last_visit_time) values(?,?,?)", (f"https://example.org/page{i}", f"Page {i}", ch(1700000000 + i)))
    d.execute("insert into visits(url,visit_time) values(?,?)", (i + 1, ch(1700000000 + i)))
d.commit(); d.execute("pragma wal_checkpoint(truncate)")
long = "https://example.org/long?" + "x" * 9000
for u, t in [("https://example.org/only-in-wal", "Fresh page"), (long, "Long")]:
    c = d.execute("insert into urls(url,title,last_visit_time) values(?,?,?)", (u, t, ch(1720000000)))
    d.execute("insert into visits(url,visit_time) values(?,?)", (c.lastrowid, ch(1720000000)))
d.execute("insert into downloads values(1,'g','C:\\Users\\Ann\\Downloads\\tool.exe','C:\\Users\\Ann\\Downloads\\tool.exe',?,5,5,'https://example.org/get')", (ch(1720000100),))
d.commit()
for s in ["", "-wal"]:
    shutil.copy(w + "/History" + s, p + "/AppData/Local/Google/Chrome/User Data/Default/History" + s)
f = sqlite3.connect(w + "/places.sqlite")
f.executescript("create table moz_places(id INTEGER PRIMARY KEY, url LONGVARCHAR, title LONGVARCHAR); create table moz_historyvisits(id INTEGER PRIMARY KEY, from_visit INTEGER, place_id INTEGER, visit_date INTEGER);")
f.execute("insert into moz_places values(7,'https://example.net/fox','Fox')"); f.execute("insert into moz_historyvisits values(1,0,7,1710000000000000)"); f.commit()
shutil.copy(w + "/places.sqlite", p + "/AppData/Roaming/Mozilla/Firefox/Profiles/x.default/places.sqlite")
s = sqlite3.connect(w + "/History.db")
s.executescript("create table history_items (id INTEGER PRIMARY KEY AUTOINCREMENT,url TEXT NOT NULL UNIQUE); create table history_visits (id INTEGER PRIMARY KEY AUTOINCREMENT,history_item INTEGER NOT NULL,visit_time REAL NOT NULL,title TEXT NULL);")
s.execute("insert into history_items values(1,'https://example.com/safari')"); s.execute("insert into history_visits values(1,1,?,'Safari')", (1715000000 - 978307200 + 0.5,)); s.commit()
shutil.copy(w + "/History.db", os.path.dirname(p) + "/Bob/Library/Safari/History.db")
from PIL import Image
for n in ["beach", "gone"]:
    Image.effect_noise((640, 480), 80).save(f"{p}/Pictures/{n}.jpg")
Image.effect_noise((64, 64), 80).save(f"{p}/Pictures/plain.jpg")
PY
exiftool -q -overwrite_original -Make=Canon -Model="Canon EOS R5" -DateTimeOriginal="2024:07:01 12:30:00" \
  -GPSLatitude=33.918861 -GPSLatitudeRef=S -GPSLongitude=18.4233 -GPSLongitudeRef=E "$P/Pictures/beach.jpg"
exiftool -q -overwrite_original -Make=Apple -Model="iPhone 15" -GPSLatitude=51.5 -GPSLatitudeRef=N -GPSLongitude=0.1276 -GPSLongitudeRef=W "$P/Pictures/gone.jpg"

# Real Chrome, where the runner has it.
if command -v google-chrome >/dev/null; then
  echo '<title>Witness page</title>hello' > "$W/www/real.html"
  (cd "$W/www" && exec python3 -m http.server 8123 --bind 127.0.0.1 >/dev/null 2>&1) &
  sleep 1
  timeout 100 google-chrome --headless=new --no-sandbox --no-first-run --user-data-dir="$W/prof" --remote-debugging-port=9333 http://127.0.0.1:8123/real.html >/dev/null 2>&1 &
  # SQLite itself says when Chrome has saved the visit, so a slow Chrome is not
  # mistaken for a fault in the reader.
  saved=0
  for i in $(seq 40); do
    sleep 2; rm -rf "$W/peek"; mkdir "$W/peek"; cp "$W"/prof/Default/History* "$W/peek/" 2>/dev/null || continue
    saved=$(python3 -c "import sqlite3,sys; print(sqlite3.connect(sys.argv[1]).execute(\"select count(*) from visits v join urls u on u.id=v.url where u.url like '%real.html'\").fetchone()[0])" "$W/peek/History" 2>/dev/null || echo 0)
    [ "$saved" -gt 0 ] && break
  done
  pkill -TERM chrome || true; sleep 3
  [ "$saved" -gt 0 ] || { echo "FAIL Chrome itself never saved the visit"; fail=1; }
  mkdir -p "$W/mnt/Users/Cat/AppData/Local/Google/Chrome/User Data/Default"
  cp "$W"/prof/Default/History* "$W/mnt/Users/Cat/AppData/Local/Google/Chrome/User Data/Default/" || true
  real=1
fi
sync; rm "$P/Pictures/gone.jpg" "$P/AppData/Roaming/Mozilla/Firefox/Profiles/x.default/places.sqlite"; sync
sudo umount "$W/mnt"; before=$(sha256sum < "$W/d.img")

"$BIN" activity "$W/d.img" --csv "$W/a.csv" | grep -v 'example.org/page' | cut -c1-200
cut -c1-220 "$W/a.csv" | grep -v 'example.org/page'
has "Chrome visit" '2023-11-14T22:13:20Z,web,Ann,https://example.org/page0,Page 0'
has "last Chrome visit" 'example.org/page2999,Page 2999'
has "visit still in the write-ahead log" '2024-07-03T09:46:40Z,web,Ann,https://example.org/only-in-wal,Fresh page'
has "address longer than a page" 'long\?x{9000},Long'
has "Chrome download" '2024-07-03T09:48:20Z,download,Ann,.*tool.exe,5 bytes from https://example.org/get'
has "deleted Firefox history" '2024-03-09T16:00:00Z,web,Ann,https://example.net/fox,Fox,.*,deleted'
has "Safari history" '2024-05-06T12:53:20Z,web,Bob,https://example.com/safari,Safari'
has "photo time, place and camera" 'photo,Ann,beach.jpg,"taken 2024-07-01 12:30:00 \(camera clock\), at -33.918861, 18.423300, with Canon EOS R5"'
has "deleted photo" 'photo,Ann,gone.jpg,"at 51.500000, -0.127600, with Apple iPhone 15",.*,deleted'
[ -z "${real:-}" ] || has "history written by real Chrome" 'web,Cat,http://127.0.0.1:8123/real.html'
[ "$(grep -c ',web,Ann,https://example.org' "$W/a.csv")" = 3002 ] && echo "PASS every visit once" || { echo "FAIL visit count"; fail=1; }
[ "$before" = "$(sha256sum < "$W/d.img")" ] && echo "PASS image unchanged" || { echo "FAIL image changed"; fail=1; }
exit $fail
