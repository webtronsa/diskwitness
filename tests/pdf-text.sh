#!/usr/bin/env bash
# PDFs from the programs people really use: the text must be read back, also
# when the end of the file is missing.
set -euo pipefail
cargo build -q -p rx-ai --example text
BIN=$(realpath target/debug/examples/text)
W=$(mktemp -d); trap 'rm -rf "$W"' EXIT; cd "$W"
fail=0
ok()  { echo "PASS $1"; }
bad() { echo "FAIL $1"; fail=1; }
cat > a.html <<'H'
<html><head><meta charset="utf-8"></head><body style="font-family:serif"><h1>Invoice 7731</h1><p>Thabo Plumbing, Cape Town. To: Ann Smith.</p>
<p>Fix the geyser and replace two valves. <b>Total due R4,250.00</b> by 30 June 2026.</p><p style="page-break-before:always">Second page: thank you for your business, Zoë.</p></body></html>
H
words=("Invoice 7731" "Thabo Plumbing" "Ann Smith" "geyser" "valves" "R4,250.00" "30 June 2026" "Second page" "business" "Zoë")
check() { # name, file
  "$BIN" "$2" > out.txt 2>err.txt || { bad "$1: stopped"; cat err.txt; return; }
  local missing=()
  for w in "${words[@]}"; do grep -qF "$w" out.txt || missing+=("$w"); done
  if [ ${#missing[@]} = 0 ]; then ok "$1"; else bad "$1: missing ${missing[*]}"; head -c 600 out.txt; echo; fi
}
google-chrome --headless --no-sandbox --disable-gpu --no-pdf-header-footer --print-to-pdf=chrome.pdf "file://$W/a.html" >/dev/null 2>&1
check "Chrome" chrome.pdf
soffice --headless --convert-to pdf:writer_web_pdf_Export --outdir lo a.html >/dev/null 2>&1; check "LibreOffice" lo/a.pdf
gs -q -dNOPAUSE -dBATCH -sDEVICE=pdfwrite -o gs.pdf chrome.pdf; check "Ghostscript" gs.pdf
qpdf --object-streams=generate chrome.pdf packed.pdf; check "packed objects" packed.pdf
python3 - <<'P'
from reportlab.pdfgen import canvas
c = canvas.Canvas("rl.pdf")
c.drawString(72, 700, "Invoice 7731"); c.drawString(72, 680, "Thabo Plumbing for Ann Smith (geyser, valves) R4,250.00 by 30 June 2026")
c.showPage(); c.drawString(72, 700, "Second page: business of Zo\u00eb"); c.save()
P
check "ReportLab" rl.pdf
for f in chrome gs rl; do head -c -250 $f.pdf > cut.pdf; check "$f without its end" cut.pdf; done
qpdf --encrypt "" owner 256 -- chrome.pdf locked.pdf
[ -z "$("$BIN" locked.pdf | tr -d '[:space:]')" ] && ok "locked file gives nothing" || bad "locked file"
for n in 100 900 3000 9000; do head -c $n chrome.pdf > cut.pdf; "$BIN" cut.pdf >/dev/null || bad "cut at $n"; done
exit $fail
