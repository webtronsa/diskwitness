#!/usr/bin/env bash
# Startup items of a real Mac: an agent and a daemon, switched off and on again.
set -euo pipefail
BIN=${BIN:-./target/debug/diskwitness}
A="$HOME/Library/LaunchAgents/org.diskwitness.testagent.plist"
B=/Library/LaunchDaemons/org.diskwitness.testdaemon.plist
trap 'rm -f "$A"; sudo rm -f "$B"' EXIT
fail=0
check() { if eval "$2"; then echo "PASS $1"; else echo "FAIL $1"; fail=1; fi; }
job() { printf '<?xml version="1.0" encoding="UTF-8"?>\n<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">\n<plist version="1.0"><dict><key>Label</key><string>%s</string><key>ProgramArguments</key><array><string>%s</string></array><key>RunAtLoad</key><true/></dict></plist>\n' "$1" "$2"; }
mkdir -p "$HOME/Library/LaunchAgents"
job org.diskwitness.testagent /usr/bin/true > "$A"
job org.diskwitness.testdaemon /no/such/program | sudo tee "$B" >/dev/null

"$BIN" startup list > out.txt; grep -v com.apple out.txt || true
check "agent listed as on" 'grep -q "^enabled  *agent:org.diskwitness.testagent" out.txt'
check "daemon with a missing program" 'grep "daemon:org.diskwitness.testdaemon" out.txt | grep -q "program is gone"'
"$BIN" startup set agent:org.diskwitness.testagent disabled
check "launchd has the agent off" 'launchctl print-disabled gui/$(id -u) | grep testagent | grep -qE "disabled|true"'
check "the file is still there" '[ -f "$A" ]'
"$BIN" startup set agent:org.diskwitness.testagent enabled
check "and on again" '"$BIN" startup list | grep -q "^enabled  *agent:org.diskwitness.testagent"'
sudo "$BIN" startup set daemon:org.diskwitness.testdaemon disabled
check "launchd has the daemon off" 'sudo launchctl print-disabled system | grep testdaemon | grep -qE "disabled|true"'
sudo "$BIN" startup set daemon:org.diskwitness.testdaemon enabled
check "unknown items are refused" '! "$BIN" startup set agent:no.such.item disabled 2>/dev/null'
rm -f out.txt
exit $fail
