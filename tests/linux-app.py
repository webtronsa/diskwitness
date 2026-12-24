#!/usr/bin/env python3
"""Drive the installed Linux app the way a person would, through WebKitWebDriver.

  linux-app.py user <app> <shots>            an ordinary user
  linux-app.py rights <app> <shots> <disk>   with the rights the app asks for
  linux-app.py relaunch <app> <shots>        "Restart as administrator"

Needs a display (xvfb-run) and WebKitWebDriver. For `rights`, start this script
itself through setpriv, so that the app gets the rights it would get from it.
"""
import base64, json, os, pathlib, subprocess, sys, tempfile, time, urllib.request

mode, app, shots = sys.argv[1:4]
shots = pathlib.Path(shots)
shots.mkdir(parents=True, exist_ok=True)
PORT = 4444


def ask(method, path, body=None):
    r = urllib.request.Request(
        f"http://127.0.0.1:{PORT}{path}", method=method,
        data=None if body is None else json.dumps(body).encode(),
        headers={"Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(r, timeout=90) as f:
            return json.load(f)["value"]
    except urllib.error.HTTPError as e:
        raise SystemExit(f"FAIL {method} {path}: {e.read().decode()[:600]}")


def check(ok, what):
    print("ok  " if ok else "FAIL", what, flush=True)
    if not ok:
        shot("failed")
        sys.exit(1)


env = dict(os.environ, TAURI_WEBVIEW_AUTOMATION="true")
driver = subprocess.Popen(["WebKitWebDriver", f"--port={PORT}"], env=env)
for _ in range(50):
    try:
        ask("GET", "/status")
        break
    except OSError:
        time.sleep(0.2)
s = "/session/" + ask("POST", "/session", {"capabilities": {"alwaysMatch": {
    "webkitgtk:browserOptions": {"binary": app, "args": []}}}})["sessionId"]
ask("POST", s + "/timeouts", {"script": 60000})


def js(code):
    return ask("POST", s + "/execute/sync", {"script": code, "args": []})


def call(cmd, **args):
    r = ask("POST", s + "/execute/async", {"args": [cmd, args], "script":
        "const [c, a, done] = arguments; window.__TAURI__.core.invoke(c, a)"
        ".then((v) => done({ v }), (e) => done({ e: String(e) }));"})
    return r.get("v"), r.get("e")


def shot(name):
    (shots / f"{name}.png").write_bytes(base64.b64decode(ask("GET", s + "/screenshot")))


def page(id):
    js(f"document.querySelector('.nav-item[data-id=\"{id}\"]').click()")
    time.sleep(1.5)
    return js("return document.querySelector('#view').innerText")


def running(name):
    """Processes with this program name: {pid: its status file}"""
    out = {}
    for p in pathlib.Path("/proc").glob("[0-9]*"):
        try:
            st = (p / "status").read_text()
        except OSError:
            continue
        if name.lower() in st.split("\n")[0].lower():
            out[int(p.name)] = dict(l.split(":\t", 1) for l in st.splitlines() if ":\t" in l)
    return out


for _ in range(40):
    if js("return document.querySelectorAll('.nav-item').length") > 10:
        break
    time.sleep(0.5)
time.sleep(2)
info, _ = call("system_info")
check(info["os"] == "linux", f"the app runs, version {info['version']}")
errors = js("return [...document.querySelectorAll('.toast')].map((t) => t.innerText)")
check(not errors, f"no messages at the start {errors}")
drives, _ = call("list_sources")
for d in drives:
    print("    ", d["kind"], d["path"], "|", d["title"], "|", d["detail"], "|", d["size"])
check(any(d["kind"] == "disk" and d["size"] > 1e9 for d in drives), "drives are listed with their size")
check(any(d["mount"] == "/" for d in drives), "the system's volume is listed where it is mounted")
nav = js("return document.querySelector('#nav').innerText")
check("Fix Windows boot" not in nav and "Startup" not in nav, "Windows-only pages are left out")

if mode == "user":
    check(info["is_admin"] is False, "an ordinary user has no extra rights")
    check("needs administrator rights" in page("drives"), "the drives page says rights are needed")
    shot("user-drives")
    disk = next(d["path"] for d in drives if d["kind"] == "disk")
    check(call("disk_info", path=disk)[1], f"{disk} stays closed without rights")
    for p in ["home", "tools", "undelete", "carve", "ransom", "recycle", "lost", "raid", "bitlocker",
              "image", "tape", "vm", "health", "repair", "dupes", "evidence"]:
        check(len(page(p)) > 40, f"page {p} shows")
        shot(f"page-{p}")

if mode == "rights":
    disk = sys.argv[4]
    check(info["is_admin"] is True, "the app has its rights")
    check(os.getuid() != 0, "and is not root")
    check("needs administrator rights" not in page("drives"), "nothing asks for rights")
    shot("rights-drives")
    for d in [disk] + [d["path"] for d in drives if d["kind"] == "disk"]:
        v, e = call("disk_info", path=d)
        check(v, f"{d} can be read {e or ''}")
    out = pathlib.Path(tempfile.mkdtemp(dir=pathlib.Path.home())) / "copy.img"
    v, e = call("start_image", source=disk, dest=str(out), limit=None, e01=None)
    check(v and out.exists(), f"{disk} is copied to an image {e or ''}")
    check(out.stat().st_uid == os.getuid(), "the copy belongs to the user, not root")
    web = running("WebKitWeb")
    check(web, "the web view runs")
    for pid, st in web.items():
        if st["Name"] == "WebKitWebDriver"[:15]:
            continue
        check(int(st["CapEff"], 16) == 0, f"{st['Name']} ({pid}) has no extra rights")
    page("health")
    time.sleep(3)
    shot("rights-health")

if mode == "relaunch":
    old = set(running("DiskWitness"))
    check(old, "the app runs without rights")
    js("document.querySelector('#elev').click()")
    new = {}
    for _ in range(60):
        time.sleep(0.5)
        now = running("DiskWitness")
        new = {p: st for p, st in now.items() if p not in old}
        if new and not old & set(now):
            break
    if not new:
        print("the app says:", call("relaunch_admin"))
        cmd = ["pkexec", "setpriv", f"--reuid={os.getuid()}", f"--regid={os.getgid()}", "--init-groups",
               "--inh-caps=+sys_admin", "--ambient-caps=+sys_admin", "--", "env"]
        for what in [["id"], [app, "--appimage-version"], [app]]:
            try:
                r = subprocess.run(cmd + [f"HOME={os.environ['HOME']}", f"DISPLAY={os.environ['DISPLAY']}"] + what,
                                   capture_output=True, text=True, timeout=15, env={"PATH": "/usr/bin:/bin"})
                print(what, r.returncode, r.stdout[-600:], r.stderr[-1500:])
            except subprocess.TimeoutExpired as e:
                print(what, "still runs after 15 s", (e.stderr or b"")[-600:])
        print(subprocess.run(["ps", "-eo", "pid,ppid,stat,comm,wchan:20,args", "--forest"], capture_output=True, text=True).stdout[-5000:])
    check(new, "a new copy started")
    check(not old & set(running("DiskWitness")), "the old copy closed")
    time.sleep(3)
    new = {p: st for p, st in running("DiskWitness").items() if p in new}
    check(new, "the new copy keeps running")
    check(all(st["Uid"].split()[1] == str(os.getuid()) for st in new.values()), "it runs as the user, not as root")
    check(any(int(st["CapEff"], 16) >> 21 & 1 for st in new.values()), "it has the right to read drives")
    # An AppImage also has a small program that only serves the files in it.
    apps = [st for st in new.values() if st["Name"] == "DiskWitness-App"]
    check(apps and all(int(st["CapAmb"], 16) == 0 for st in apps), "and passes it to nothing it starts")
    web = [st for st in running("WebKitWebProces").values()]
    check(web and all(int(st["CapEff"], 16) == 0 for st in web), "its web view has no extra rights")
    subprocess.run(["import", "-window", "root", str(shots / "relaunched.png")])
    for p in new:
        os.kill(p, 15)
else:
    ask("DELETE", s)
driver.terminate()
print("passed", mode)
