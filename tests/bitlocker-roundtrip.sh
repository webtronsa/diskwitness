#!/usr/bin/env bash
# Decrypt BitLocker volumes made by Windows and compare every byte with
# cryptsetup, an independent implementation.
# Usage: bitlocker-roundtrip.sh <bitlk-images.tar.xz from cryptsetup's tests>
set -euo pipefail
BIN=$(realpath "${BIN:-./target/debug/diskwitness}")
WORK=$(mktemp -d)
trap 'sudo cryptsetup close dwbl 2>/dev/null || true; rm -rf "$WORK"' EXIT
tar -C "$WORK" -xJf "$1"
cd "$WORK"/bitlk-images
ls
fail=0; opened=0
check() { if [ "$2" = "$3" ]; then echo "PASS $1"; else echo "FAIL $1"; fail=1; fi; }
for img in *.img; do
  name=${img%.img}
  echo "== $name"
  # Settings for this image: KEY=value lines under [name].
  conf=$(awk -v s="[$name]" '$0==s{f=1;next} /^\[/{f=0} f' images.conf)
  get() { sed -n "s/^$1=//p" <<<"$conf" | head -1 | sed 's/^"\(.*\)"$/\1/'; }
  "$BIN" bitlocker "$img" || true
  before=$(sha256sum < "$img")
  sum=$(get SHA256SUM)
  # No known contents: kinds cryptsetup cannot open either.
  [ -n "$sum" ] || { echo "NOTE $name: nothing to compare with"; xxd -l 512 "$img" | sed -n '1,4p;10,16p'; continue; }
  for kind in PW RP BEK; do
    if [ $kind = BEK ]; then
      # Startup key files are named after the protector they belong to.
      id=$(get SK_VMK_GUID); [ -n "$id" ] || continue
      f=$(find . -iname "*.bek" | grep -iE "$id|$name\." | head -1)
      [ -n "$f" ] || { find . -iname '*.bek'; check "$name: key file found" yes no; continue; }
    else
      key=$(get $kind); [ -n "$key" ] || continue
      printf %s "$key" > "$WORK/key"; f="$WORK/key"
    fi
    rm -f "$WORK/out"*
    if "$BIN" --unlock "$f" image "$img" "$WORK/out" > "$WORK/log" 2>&1; then
      check "$name with $kind" "$sum" "$(sha256sum < "$WORK/out" | cut -d' ' -f1)"
      opened=$((opened + 1))
    else
      tail -2 "$WORK/log"
      if sudo cryptsetup bitlkOpen -r "$img" dwbl --key-file "$f" 2>/dev/null; then
        sudo cryptsetup close dwbl; check "$name with $kind: cryptsetup opens it" yes no
      else echo "SKIP $name with $kind: cryptsetup refuses it too"; fi
    fi
  done
  echo "not the password" > "$WORK/key"
  if grep -q . <<<"$(get PW)" && "$BIN" --unlock "$WORK/key" bitlocker "$img" >/dev/null 2>&1; then
    check "$name: wrong password refused" yes no
  fi
  check "$name: image unchanged" "$before" "$(sha256sum < "$img")"
done
echo "$opened unlocks matched against known contents"
[ "$opened" -ge 26 ] || { echo "FAIL too few volumes tested"; fail=1; }
exit $fail
