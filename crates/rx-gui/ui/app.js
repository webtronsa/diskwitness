"use strict";
/* DiskWitness UI. Vanilla JS over Tauri commands; every engine runs in Rust. */

// ------------------------------------------------------------ platform
const T = window.__TAURI__;
const invoke = T ? T.core.invoke : mockInvoke;
const listen = T ? T.event.listen : async () => () => {};
const dialog = T ? T.dialog : { open: async () => null, save: async () => null };

// ------------------------------------------------------------ helpers
const $ = (s, r = document) => r.querySelector(s);
const $$ = (s, r = document) => [...r.querySelectorAll(s)];
const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);
function bytes(n) {
  if (!n && n !== 0) return "—";
  const u = ["B", "KB", "MB", "GB", "TB"];
  let i = 0, f = n;
  while (f >= 1000 && i < u.length - 1) { f /= 1000; i++; }
  return i === 0 ? `${n} B` : `${f.toFixed(f >= 100 ? 0 : 1)} ${u[i]}`;
}
const num = (n) => Number(n || 0).toLocaleString();
const hex = (n) => "0x" + Number(n).toString(16).toUpperCase();
function dur(s) {
  if (!isFinite(s) || s < 0) return "—";
  if (s < 60) return `${Math.round(s)}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m ${Math.round(s % 60)}s`;
  return `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`;
}
const basename = (p) => String(p).split(/[\\/]/).filter(Boolean).pop() || p;

const ICONS = {
  home: '<path d="M3 10.5 12 3l9 7.5"/><path d="M5 9.5V20h14V9.5"/><path d="M10 20v-6h4v6"/>',
  files: '<path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z"/><path d="M14 3v5h5"/><circle cx="11.5" cy="14" r="2.5"/><path d="m13.4 15.9 2.1 2.1"/>',
  shield: '<path d="M12 3 4.5 6v5.5c0 4.6 3.2 8.4 7.5 9.5 4.3-1.1 7.5-4.9 7.5-9.5V6z"/><path d="M12 8.5v4"/><path d="M12 15.5h.01"/>',
  trash: '<path d="M4 7h16"/><path d="M9 7V4.5h6V7"/><path d="M6.5 7l1 13h9l1-13"/><path d="m10 11 1.2 1.2L14 9.5" />',
  disk: '<rect x="3" y="5" width="18" height="14" rx="2.5"/><path d="M3 14h18"/><circle cx="17" cy="16.5" r=".8"/><path d="M6.5 16.5h5"/>',
  radar: '<circle cx="11" cy="11" r="7"/><path d="m20 20-3.9-3.9"/><path d="M11 7.5v7"/><path d="M7.5 11h7"/>',
  copy: '<rect x="8" y="8" width="12" height="12" rx="2"/><path d="M16 8V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h2"/>',
  folder: '<path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/>',
  file: '<path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z"/><path d="M14 3v5h5"/>',
  play: '<path d="M7 4.5v15l12-7.5z"/>',
  stop: '<rect x="6" y="6" width="12" height="12" rx="2"/>',
  check: '<path d="m5 12.5 4.5 4.5L19 7.5"/>',
  alert: '<path d="M12 3.5 2.5 20h19z"/><path d="M12 10v4.5"/><path d="M12 17.5h.01"/>',
  info: '<circle cx="12" cy="12" r="9"/><path d="M12 11v5.5"/><path d="M12 7.5h.01"/>',
  lock: '<rect x="5" y="10.5" width="14" height="10" rx="2.5"/><path d="M8 10.5V7.5a4 4 0 0 1 8 0v3"/>',
  ext: '<path d="M14 4h6v6"/><path d="m20 4-9 9"/><path d="M18 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5"/>',
  chev: '<path d="m9 5 7 7-7 7"/>',
  usb: '<path d="M8 3h8v6H8z"/><path d="M6 9h12v9a3 3 0 0 1-3 3H9a3 3 0 0 1-3-3z"/><path d="M10 5.5h.01M14 5.5h.01"/>',
  image: '<rect x="3" y="4" width="18" height="16" rx="2.5"/><circle cx="9" cy="10" r="2"/><path d="m21 16-5-5-9 9"/>',
  key: '<circle cx="8" cy="15" r="4"/><path d="m11 12 9-9"/><path d="m16 7 3 3"/><path d="m14 9 2 2"/>',
  layers: '<path d="m12 3 9 5-9 5-9-5z"/><path d="m3 13 9 5 9-5"/>',
  refresh: '<path d="M20 11a8 8 0 1 0-2.3 5.7"/><path d="M20 5v6h-6"/>',
  history: '<path d="M3 12a9 9 0 1 0 3-6.7"/><path d="M3 4v5h5"/><path d="M12 7.5V12l3 2"/>',
  spark: '<path d="M12 3.5 13.9 10l6.6 2-6.6 2L12 20.5 10.1 14l-6.6-2 6.6-2z"/><path d="M19 3v4M17 5h4"/>',
  bolt: '<path d="M13 2.5 4.5 13.5H12l-1 8 8.5-11H12z"/>',
};
const ico = (n, cls = "ico") => `<span class="${cls}"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">${ICONS[n] || ""}</svg></span>`;
function hydrateIcons(root = document) { $$("[data-ico]", root).forEach((e) => { e.outerHTML = ico(e.dataset.ico, e.className); }); }

function toast(msg, kind = "error") {
  const t = document.createElement("div");
  t.className = `toast ${kind}`;
  t.innerHTML = ico(kind === "ok" ? "check" : kind === "info" ? "info" : "alert") + `<div>${esc(msg)}</div>`;
  $("#toasts").appendChild(t);
  setTimeout(() => { t.style.opacity = "0"; t.style.transition = "opacity .3s"; setTimeout(() => t.remove(), 300); }, kind === "error" ? 7000 : 4000);
}
async function call(cmd, args) {
  try { const r = await invoke(cmd, args); aiNote(cmd, r); return r; }
  catch (e) { toast(typeof e === "string" ? e : e?.message || String(e)); throw e; }
}
async function pickFolder(title) { return dialog.open({ directory: true, title }); }
async function pickFile(title, filters) { return dialog.open({ title, filters, multiple: false }); }

// ------------------------------------------------------------ state
const S = {
  sys: { is_admin: false, version: "0.7.0" },
  sources: null,
  extraSources: [],
  selected: null,
  busy: false,
  carvers: [],
};

// ------------------------------------------------------------ progress
let progressSink = null;
listen("rx://progress", (e) => progressSink && progressSink(e.payload));
let carvedSink = null;
listen("rx://carved", (e) => carvedSink && carvedSink(e.payload));

function progressCard({ title, determinate = true, labels }) {
  const el = document.createElement("div");
  el.className = "card progress-card fade-in";
  el.innerHTML = `
    <div class="prog-top">
      <div class="spinner"></div>
      <div class="grow"><div class="card-title" style="margin:0">${esc(title)}</div>
      <div class="muted small ellipsis" data-msg>Starting…</div></div>
      <div class="prog-pct" data-pct>${determinate ? "0%" : ""}</div>
      <button class="btn danger" data-stop>${ico("stop")} Stop</button>
    </div>
    <div class="bar ${determinate ? "" : "indeterminate"}"><i data-bar></i></div>
    <div class="prog-stats">${labels.map((l, i) => `<div><span>${esc(l)}</span><b data-s${i}>—</b></div>`).join("")}</div>`;
  $("[data-stop]", el).onclick = () => { invoke("cancel"); $("[data-stop]", el).disabled = true; $("[data-msg]", el).textContent = "Stopping…"; };
  return {
    el,
    set(pct, msg, stats) {
      if (pct != null) { $("[data-bar]", el).style.width = `${Math.min(100, pct).toFixed(1)}%`; $("[data-pct]", el).textContent = `${Math.floor(pct)}%`; }
      if (msg != null) $("[data-msg]", el).textContent = msg;
      (stats || []).forEach((s, i) => { const b = $(`[data-s${i}]`, el); if (b) b.textContent = s; });
    },
    done() { $(".spinner", el)?.remove(); $("[data-stop]", el)?.remove(); },
  };
}

// ------------------------------------------------------------ sources
async function loadSources(force) {
  if (S.sources && !force) return S.sources;
  S.sources = await call("list_sources").catch(() => []);
  return S.sources;
}
function sourceIcon(s) {
  if (s.kind === "image") return "image";
  if (s.kind === "folder") return "folder";
  if (/\busb\b/i.test(s.detail) || /\busb\b|flash|\bsd card\b/i.test(s.title)) return "usb";
  return "disk";
}
/** This copy cannot read drives, and can start one that can. */
const canElevate = () => !S.sys.is_admin && ["windows", "linux"].includes(S.sys.os);

/** Renders a selectable grid of drives + "open image". Calls onPick(source). */
function drivePicker(container, { onPick, kinds = ["disk", "volume", "image"], allowImage = true, elevateNotice = true, only = () => true, none = "", preselect = true }) {
  container.innerHTML = `<div class="drives">${'<div class="skeleton"></div>'.repeat(4)}</div>`;
  const render = (list) => {
    const items = [...list.filter((s) => kinds.includes(s.kind)), ...S.extraSources.filter((s) => kinds.includes(s.kind))].filter(only);
    const needAdmin = elevateNotice && canElevate();
    container.innerHTML = `
      ${needAdmin ? `<div class="callout warn" style="margin-bottom:12px">${ico("lock")}<div><b>Reading drives needs administrator rights.</b> Disk images work without them. <a data-elev>Restart as administrator</a></div></div>` : ""}
      <div class="drives">
        ${items.map((s, i) => `
          <button class="drive ${S.selected?.path === s.path ? "on" : ""}" data-i="${i}" title="${esc(s.path)}">
            <div class="dicon">${ico(sourceIcon(s))}</div>
            <div class="grow"><div class="t ellipsis">${esc(s.title)}</div><div class="d ellipsis">${esc(s.detail)}</div></div>
            <div class="size">${s.size ? bytes(s.size) : ""}</div>
          </button>`).join("")}
        ${!items.length && none ? `<div class="muted small">${esc(none)}</div>` : ""}
        ${allowImage ? `<button class="drive add" data-add>${ico("image")} Open a disk image…</button>` : ""}
      </div>`;
    $$("[data-i]", container).forEach((b) => (b.onclick = () => { S.selected = items[+b.dataset.i]; render(list); onPick(S.selected); }));
    const add = $("[data-add]", container);
    if (add) add.onclick = async () => {
      const f = await pickFile("Open disk image", [{ name: "Disk images", extensions: ["img", "dd", "raw", "bin", "iso", "001", "vmdk", "vhd", "vhdx", "qcow2", "vdi", "E01", "e01", "dwraid"] }, { name: "All files", extensions: ["*"] }]);
      if (!f) return;
      const src = { path: f, kind: "image", title: basename(f), detail: "Disk image file", size: 0 };
      S.extraSources = [src, ...S.extraSources.filter((x) => x.path !== f)];
      S.selected = src; render(list); onPick(src);
    };
    const el = $("[data-elev]", container);
    if (el) el.onclick = () => call("relaunch_admin");
  };
  loadSources().then((list) => {
    if (!container.isConnected) return;
    render(list);
    // The drive chosen in the wizard or on another page stays chosen.
    const s = preselect && S.selected && [...list, ...S.extraSources].find((x) => x.path === S.selected.path);
    if (s && kinds.includes(s.kind) && only(s) && (allowImage || s.kind !== "image")) onPick(s);
  });
  return { refresh: () => loadSources(true).then(render) };
}

function folderField(label, placeholder, value = "") {
  const id = "f" + Math.random().toString(36).slice(2, 8);
  return {
    html: `<div class="field"><label class="label" for="${id}">${esc(label)}</label>
      <div class="input-group"><input class="input" id="${id}" placeholder="${esc(placeholder)}" value="${esc(value)}"/>
      <button class="btn" data-browse="${id}">${ico("folder")} Browse</button></div></div>`,
    bind(root, { file = false, save = false, filters, name = "disk.img" } = {}) {
      $(`[data-browse="${id}"]`, root).onclick = async () => {
        const v = save ? await dialog.save({ title: label, defaultPath: $(`#${id}`, root).value || name })
          : file ? await pickFile(label, filters) : await pickFolder(label);
        if (v) { $(`#${id}`, root).value = v; $(`#${id}`, root).dispatchEvent(new Event("input")); }
      };
      return () => $(`#${id}`, root).value.trim();
    },
  };
}

// ------------------------------------------------------------ router
const PAGES = {};
const NAV = [
  { group: "Recover" },
  { id: "home", label: "Start", icon: "home" },
  { id: "tools", label: "All tools", icon: "layers" },
  { id: "ai", label: "AI helper", icon: "spark" },
  { id: "undelete", label: "Deleted files", icon: "files" },
  { id: "carve", label: "Deep scan (carving)", icon: "radar" },
  { id: "ransom", label: "Ransomware", icon: "shield" },
  { id: "recycle", label: "Recycle Bin", icon: "trash" },
  { group: "Disk tools" },
  { id: "drives", label: "Drives & partitions", icon: "layers" },
  { id: "change", label: "Change partitions", icon: "layers" },
  { id: "lost", label: "Lost partitions", icon: "radar" },
  { id: "raid", label: "RAID arrays", icon: "layers" },
  { id: "bitlocker", label: "Locked drives", icon: "lock" },
  { id: "image", label: "Disk imaging", icon: "copy" },
  { id: "tape", label: "Backup tapes", icon: "copy" },
  { id: "vm", label: "Drive to virtual machine", icon: "layers" },
  { id: "health", label: "Drive health", icon: "bolt" },
  { id: "repair", label: "Repair", icon: "check" },
  { group: "Upkeep" },
  { id: "boot", label: "Fix Windows boot", icon: "play", os: ["windows"] },
  { id: "dupes", label: "Duplicate files", icon: "copy" },
  { id: "startup", label: "Startup & services", icon: "bolt", os: ["windows", "macos"] },
  { group: "Examine" },
  { id: "evidence", label: "Evidence tools", icon: "key" },
];
let current = null;
function go(id, opts) {
  if (S.busy && id !== current) { toast("A scan is running. Stop it before leaving this page.", "info"); return; }
  current = id;
  $$(".nav-item").forEach((b) => b.classList.toggle("active", b.dataset.id === id));
  const p = PAGES[id];
  $("#page-title").textContent = p.title;
  $("#page-sub").textContent = p.sub;
  $("#page-actions").innerHTML = "";
  const v = $("#view");
  v.innerHTML = "";
  v.scrollTop = 0;
  progressSink = null; carvedSink = null;
  const wrap = document.createElement("div");
  wrap.className = "fade-in";
  v.appendChild(wrap);
  p.render(wrap, opts || {});
}
function renderNav() {
  $("#nav").innerHTML = NAV.filter((n) => !n.os || n.os.includes(S.sys.os)).map((n) => n.group
    ? `<div class="nav-group">${esc(n.group)}</div>`
    : `<button class="nav-item" data-id="${n.id}">${ico(n.icon)}<span>${esc(n.label)}</span></button>`).join("");
  $$(".nav-item").forEach((b) => (b.onclick = () => go(b.dataset.id)));
}
function renderAdmin() {
  const a = S.sys.is_admin;
  $("#admin-box").innerHTML = `<div class="admin ${a ? "ok" : ""}">
    <b><span class="dot"></span>${a ? "Administrator" : "Standard user"}</b>
    ${a ? "Physical drives and volumes are available." : "Drive access needs elevation. Images and folders work now."}
    ${!canElevate() ? "" : `<button class="btn sm" id="elev">${ico("bolt")} Restart as administrator</button>`}
  </div>`;
  const e = $("#elev");
  if (e) e.onclick = () => call("relaunch_admin");
}
async function runTask(fn) {
  S.busy = true;
  try { return await fn(); } finally { S.busy = false; }
}

// ============================================================ HOME
/** Every way to get data back. `page` is the tool; `tab` one of its tabs. */
const WAYS = {
  undelete: { page: "undelete", icon: "files", c: "blue", t: "Deleted files", d: "I deleted files or folders, or emptied the Recycle Bin or Trash. Brings them back with names and folders." },
  carve: { page: "carve", icon: "radar", c: "blue", t: "Formatted or damaged drive", d: "The drive was formatted, or its files cannot be listed. Finds photos, documents and videos by their contents, without names." },
  lost: { page: "lost", icon: "layers", c: "amber", t: "Missing partition", d: "A drive letter or partition has disappeared. Finds it and can put it back.", disk: true },
  repair: { page: "repair", icon: "check", c: "green", t: "Drive asks to be formatted", d: "It shows as RAW or cannot be opened. Repairs the partition table or boot sector, with a preview and undo." },
  snaps: { page: "ransom", tab: "shadows", icon: "history", c: "violet", t: "Earlier versions", d: "I need files as they were on an earlier day. Opens the shadow copies Windows kept.", disk: true },
  ransom: { page: "ransom", tab: "scan", icon: "shield", c: "red", t: "Ransomware", d: "Files were encrypted or have strange endings. Finds out which kind it is and what can still be saved." },
  bitlocker: { page: "bitlocker", icon: "lock", c: "amber", t: "Locked drive", d: "Opens a BitLocker, LUKS or FileVault drive with your own password or recovery key.", disk: true },
  image: { page: "image", icon: "copy", c: "violet", t: "Copy a failing drive first", d: "It clicks, is very slow or drops out. Copies it once around the bad parts, to recover from the copy." },
  raid: { page: "raid", icon: "layers", c: "blue", t: "RAID or NAS", d: "This drive is one of several from an array. Puts the array together, even with a disk missing.", disk: true },
  boot: { page: "boot", icon: "play", c: "red", t: "Windows does not start", d: "The files are fine but Windows will not start. Finds out why and repairs it.", os: "windows" },
};

/** What can be learned about a drive in a few seconds, without writing or long scans.
 *  Returns notes to show and the ways that fit, best first. */
async function analyze(src, step) {
  const notes = [], fit = [];
  const add = (c, icon, text) => notes.push({ c, icon, text });
  const suggest = (id, why) => { if (!fit.some((f) => f.id === id)) fit.push({ id, why }); };
  if (src.kind === "disk") {
    step("Asking the drive about its health");
    const h = (await invoke("disk_health").catch(() => [])).find((d) => d.device.toLowerCase() === src.path.toLowerCase());
    if (h?.verdict === "failing") {
      // Every further read can cost data, so nothing else is looked at.
      add("bad", "alert", `This drive is failing. ${h.reasons.join(" ")}`);
      suggest("image", "Copy it before anything else, then recover from the copy.");
      return { notes, fit, failing: true };
    }
    if (h?.verdict === "caution") { add("warn", "alert", `This drive shows signs of wear. ${h.reasons.join(" ")}`); suggest("image", "The safest first step for a worn drive."); }
    else if (h?.verdict === "good") add("good", "check", "The drive reports good health.");
  }
  step("Reading the partitions and filesystems");
  let d;
  try { d = await invoke("disk_info", { path: src.path }); }
  catch (e) { return { notes, fit, error: String(e) }; }
  const kinds = [...d.partitions.map((p) => p.filesystem?.kind), d.bare_filesystem?.kind].filter(Boolean);
  const names = [...new Set(kinds)].join(", ");
  if (d.partitions.length) add("info", "layers", `${num(d.partitions.length)} partition(s) on ${bytes(d.size)}${names ? `, with ${names}` : ""}.`);
  else if (names) add("info", "layers", `One ${names} volume of ${bytes(d.size)}.`);
  d.warnings.forEach((w) => add("warn", "alert", w));
  if (src.kind !== "volume") {
    step("Looking for locked volumes");
    const locked = await invoke("bitlocker_find", { path: src.path }).catch(() => []);
    if (locked.length) {
      add("warn", "lock", `${num(locked.length)} volume(s) locked by ${[...new Set(locked.map((l) => l.kind))].join(" and ")}. Until they are unlocked, the other tools see nothing inside.`);
      suggest("bitlocker", "Unlock it with your own key, then come back here.");
    }
  }
  step("Checking for damage that can be repaired");
  const plans = await invoke("repair_check", { source: src.path }).catch(() => []);
  const bad = plans.filter((p) => p.severity === "critical");
  bad.forEach((p) => add("warn", "alert", p.problem));
  if (bad.length) suggest("repair", "The drive still has a good copy of the damaged part.");
  if (!d.partitions.length && !kinds.length) {
    add("warn", "alert", "No partition or filesystem was recognised. The drive may be empty, formatted or damaged.");
    if (src.kind !== "volume") suggest("lost", "Looks for partitions the drive no longer lists.");
    suggest("carve", "Finds files even when nothing else is left.");
  } else if (kinds.length) suggest("undelete", "The filesystem can be read, so names and folders can come back too.");
  if (src.kind !== "volume") {
    step("Looking for earlier versions");
    const snaps = await invoke("snapshots_in", { path: src.path }).catch(() => []);
    if (snaps.length) { add("good", "history", `${num(snaps.length)} earlier version(s) of a Windows drive are kept here.`); suggest("snaps", "Often the quickest way to a file as it was."); }
  }
  return { notes, fit };
}

PAGES.home = {
  title: "Get your files back",
  sub: "Choose the drive, let DiskWitness look at it, then choose the recovery. Looking never writes to the drive.",
  render(root) {
    let turn = 0;
    const steps = (n) => `<div class="wizard-steps">${["Choose the drive", "Analyze", "Choose the recovery"].map((t, i) => `<div class="${i + 1 < n ? "done" : i + 1 === n ? "on" : ""}"><span class="step-num">${i + 1 < n ? ico("check") : i + 1}</span>${t}</div>`).join("")}</div>`;
    const allTools = () => $$("[data-all]", root).forEach((b) => (b.onclick = () => go("tools")));

    function choose() {
      turn++;
      root.innerHTML = `${steps(1)}
        <div class="card card-pad mt"><div class="row"><div class="card-title grow" style="margin:0">Which drive do you want to recover from?</div><button class="btn ghost sm" data-refresh>${ico("refresh")} Refresh</button></div>
          <p class="card-sub">Pick the drive that had the files. For a USB stick or memory card, plug it in and press Refresh. If a partition is missing, pick the whole disk.</p><div data-drives></div></div>
        <div class="callout warn mt">${ico("alert")}<div><b>Stop using that drive now.</b> Every new file can overwrite what you want back. Save recovered files to a different drive.</div></div>
        <div class="row wrap mt"><button class="btn ghost" data-dead>${ico("alert")} My drive is not in the list</button><div class="grow"></div><button class="btn ghost" data-all>Skip this and show all tools ${ico("chev")}</button></div><div data-help></div>`;
      const dp = drivePicker($("[data-drives]", root), { onPick: look, preselect: false });
      $("[data-refresh]", root).onclick = () => dp.refresh();
      $("[data-dead]", root).onclick = () => { $("[data-help]", root).innerHTML = `<div class="callout info mt">${ico("info")}<div>Try another cable, USB port or computer, without a hub. If the drive still does not appear, clicks, was dropped or got wet, switch it off. Software cannot help then, but a recovery lab can.</div></div>`; };
      allTools();
    }

    async function look(src) {
      const me = ++turn;
      root.innerHTML = `${steps(2)}<div class="card card-pad mt row"><div class="spinner"></div><div class="grow"><b>Looking at ${esc(src.title)}</b><div class="muted small" data-step>Starting…</div></div><button class="btn" data-back>Choose another drive</button></div>`;
      $("[data-back]", root).onclick = choose;
      const r = await analyze(src, (t) => { const s = me === turn && $("[data-step]", root); if (s) s.textContent = t + "…"; });
      if (me === turn && root.isConnected) recovery(src, r);
    }

    function recovery(src, r) {
      const ways = Object.entries(WAYS).filter(([, w]) => !w.os || w.os === S.sys.os);
      const card = ([id, w], why) => `<button class="scenario ${why ? "suggested" : ""}" data-way="${id}"><div class="tile ${w.c}">${ico(w.icon)}</div><h3>${esc(w.t)}</h3><p>${esc(w.d)}</p>${why ? `<p class="why">${ico("check")}<span>${esc(why)}</span></p>` : ""}${w.disk && src.kind === "volume" ? `<p class="small">You pick the whole disk on the next page.</p>` : ""}${ico("chev", "ico go")}</button>`;
      const best = r.fit.map((f) => [f, ways.find(([id]) => id === f.id)]).filter(([, w]) => w);
      const rest = ways.filter(([id]) => !r.fit.some((f) => f.id === id));
      root.innerHTML = `${steps(3)}
        <div class="card card-pad mt"><div class="row"><div class="tile blue">${ico(sourceIcon(src))}</div><div class="grow"><b>${esc(src.title)}</b><div class="muted small">${esc([src.detail, src.size ? bytes(src.size) : ""].filter(Boolean).join(" · "))}</div></div><button class="btn sm" data-back>Choose another drive</button></div>
          ${r.error ? `<div class="callout bad mt">${ico("lock")}<div><b>This drive could not be opened.</b> ${esc(r.error)} ${canElevate() ? `Reading drives needs administrator rights. <a data-elev>Restart as administrator</a>` : ""}</div></div>` : ""}
          ${r.notes.length ? `<div class="wizard-notes mt">${r.notes.map((n) => `<div class="${n.c}">${ico(n.icon)}<span>${esc(n.text)}</span></div>`).join("")}</div>` : ""}</div>
        ${best.length ? `<div class="section-title"><h2>Suggested for this drive</h2></div><div class="grid-3">${best.map(([f, w]) => card(w, f.why)).join("")}</div>` : ""}
        <div class="section-title"><h2>${best.length ? "Or choose what happened" : "What happened?"}</h2></div>
        ${r.failing ? `<div class="callout bad" style="margin-bottom:12px">${ico("alert")}<div>Anything other than copying puts more strain on this drive and can lose more files.</div></div>` : ""}
        <div class="grid-3">${rest.map((w) => card(w)).join("")}</div>
        <div class="row wrap mt"><button class="btn ghost" data-ai>${ico("spark")} Not sure? Ask the AI helper</button><div class="grow"></div><button class="btn ghost" data-all>Show all tools ${ico("chev")}</button></div>`;
      $("[data-back]", root).onclick = choose;
      const el = $("[data-elev]", root); if (el) el.onclick = () => call("relaunch_admin");
      $("[data-ai]", root).onclick = () => go("ai");
      allTools();
      $$("[data-way]", root).forEach((b) => (b.onclick = () => { S.selected = src; const w = WAYS[b.dataset.way]; go(w.page, w.tab ? { tab: w.tab } : {}); }));
    }
    choose();
  },
};

PAGES.tools = {
  title: "All tools",
  sub: "Go straight to a tool. Your source drive is only read; repair and upkeep tools ask before they change anything.",
  render(root) {
    const sc = [
      ["undelete", "files", "blue", "Deleted files", "Get deleted files back with their names and folders from Windows, Mac and Linux drives, USB sticks and memory cards."],
      ["carve", "radar", "blue", "Formatted or corrupted", "Find photos, documents, videos and archives by their content, even after a format."],
      ["ransom", "shield", "red", "Ransomware attack", "Identify the strain, find untouched shadow copies, salvage partly encrypted files."],
      ["recycle", "trash", "green", "Emptied Recycle Bin", "See what was deleted, from where and when, and restore with original names."],
      ["lost", "radar", "amber", "Missing partition", "Find partitions that no longer show up, and put them back into the partition table."],
      ["health", "bolt", "violet", "Is my drive failing?", "Read SMART and reliability counters and get a plain answer before you start."],
      ["image", "copy", "violet", "Failing drive", "Clone a dying disk once, skipping bad sectors, then recover from the copy."],
      ["change", "layers", "blue", "Change partitions", "Resize or move a partition, or convert a drive between MBR and GPT. Not for a drive you still want to recover files from."],
      ["tape", "copy", "slate", "Backup tapes", "List and copy the files on tar, LTFS, NTBackup and Backup Exec tapes, or images of them."],
      ["vm", "layers", "violet", "Run an old drive as a virtual machine", "Copy it to a virtual disk and start it in VMware, VirtualBox or Hyper-V."],
      ["repair", "check", "green", "Drive asks to be formatted", "Restore a damaged partition table or boot sector from its own backup. Previewed, and undoable."],
      ["raid", "layers", "blue", "Broken RAID or NAS", "Rebuild an array from its disks or their images, even with a disk missing, then recover from it."],
      ["bitlocker", "lock", "amber", "Locked by BitLocker, LUKS or FileVault", "Open a damaged locked drive with your own password, recovery key or key file."],
      ["boot", "play", "red", "Windows does not start", "Find out why, on this PC or a drive from another one, and repair it with the right Windows command."],
      ["ai", "spark", "violet", "Not sure what to do?", "Ask the AI helper. It runs on this computer, explains results and finds recovered documents by what they say."],
      ["evidence", "key", "slate", "Investigate a drive", "Search every sector, build a timeline, compare hash lists, check E01 images and keep a case log."],
      ["drives", "layers", "slate", "Inspect a drive", "Partition map, filesystem details and a sector-level hex view."],
    ];
    root.innerHTML = `
      <div class="grid-3">
        ${sc.filter(([id]) => { const n = NAV.find((x) => x.id === id); return !n?.os || n.os.includes(S.sys.os); }).map(([id, i, c, t, d]) => `<button class="scenario" data-go="${id}"><div class="tile ${c}">${ico(i)}</div><h3>${t}</h3><p>${d}</p>${ico("chev", "ico go")}</button>`).join("")}
      </div>`;
    $$("[data-go]", root).forEach((b) => (b.onclick = () => go(b.dataset.go)));
  },
};

// ============================================================ UNDELETE (filesystem)
const CHANCE = { excellent: ["green", "Excellent"], good: ["blue", "Good"], partial: ["amber", "Partial"], poor: ["red", "Poor"], unknown: ["", "Unknown"] };
PAGES.undelete = {
  title: "Recover deleted files",
  sub: "Reads the filesystem's own records (NTFS, ReFS, FAT, exFAT, ext4, XFS, Btrfs, HFS+, APFS) to bring deleted files back with their names, folders and dates.",
  render(root) {
    const out = folderField("Save recovered files to", "Choose a folder on a different drive");
    root.innerHTML = `
      <div class="card card-pad"><div class="card-title"><span class="step-num">1</span>Where were the files?</div><p class="card-sub">Choose the drive, partition or disk image. Whole disks are scanned partition by partition.</p><div data-src></div></div>
      <div class="row mt"><label class="row small muted" style="gap:6px"><input type="checkbox" data-live> Also list files that were not deleted</label><div class="grow"></div><button class="btn primary lg" data-scan disabled>${ico("play")} Find deleted files</button></div>
      <div data-run class="mt"></div>`;
    let src = null, entries = [], vols = [];
    const scanBtn = $("[data-scan]", root);
    drivePicker($("[data-src]", root), { onPick: (s) => { src = s; scanBtn.disabled = false; } });
    scanBtn.onclick = () => runTask(async () => {
      const run = $("[data-run]", root);
      run.innerHTML = "";
      scanBtn.disabled = true;
      const pc = progressCard({ title: `Reading ${src.title}`, determinate: false, labels: ["Stage", "Progress"] });
      run.appendChild(pc.el);
      progressSink = (p) => { if (p.task === "fs_scan") pc.set(null, `Reading ${p.message.toUpperCase()} records…`, [p.message.toUpperCase(), `${num(p.pos)} / ${num(p.total)}`]); };
      let r;
      try { r = await call("fs_scan", { source: src.path, includeLive: $("[data-live]", root).checked }); }
      catch { pc.done(); pc.set(null, "The scan could not run."); scanBtn.disabled = false; return; }
      pc.el.remove();
      entries = r.entries; vols = r.volumes;
      showList(run, r.cancelled);
      scanBtn.disabled = false;
    });
    function showList(run, cancelled) {
      const files = entries.filter((e) => !e.is_dir);
      const volHtml = vols.map((v) => v.error
        ? `<div class="callout warn">${ico("alert")}<div><b>${esc(v.fs)}</b> at ${bytes(v.offset)}: ${esc(v.error)}</div></div>`
        : `<div class="stat"><span>${esc(v.fs)}${v.label ? " · " + esc(v.label) : ""}</span><b>${num(v.files)}</b><span class="small muted">deleted item(s)</span></div>`).join("");
      run.innerHTML = `
        ${cancelled ? `<div class="callout warn">${ico("alert")}<div>Scan stopped early; the list may be incomplete.</div></div>` : ""}
        ${vols.length ? `<div class="grid-4">${volHtml}</div>` : `<div class="callout bad">${ico("alert")}<div><b>No supported filesystem found</b> (NTFS, ReFS, FAT, exFAT, ext2/3/4, XFS, Btrfs, HFS+ or APFS). If the drive was formatted or is damaged, use <a href="#" data-go-carve>Deep scan (carving)</a>.</div></div>`}
        ${vols.length ? `<div class="card card-pad mt"><div class="row"><input class="input grow" data-q placeholder="Filter by name or folder, e.g. .jpg or Documents">
          <div class="segmented" data-ch><button class="on" data-v="all">All</button><button data-v="ok">Good or better</button></div></div>
          <div class="table-wrap mt" style="max-height:460px;overflow:auto"><table><thead><tr><th style="width:28px"><input type="checkbox" data-all></th><th>Name</th><th>Folder</th><th class="num">Size</th><th>Modified</th><th>Chance</th></tr></thead><tbody data-body></tbody></table>
          <div class="empty hidden" data-empty>${ico("files")}<h3>Nothing matches</h3><div>No deleted files match this filter.</div></div></div>
          <div class="grid-2 mt">${out.html}<div class="field"><label class="label">&nbsp;</label><div class="row"><span class="muted small grow" data-selinfo></span><button class="btn primary" data-rec disabled>${ico("check")} Recover selected</button></div></div></div>
          <div data-recrun></div></div>` : ""}`;
      const g = $("[data-go-carve]", run); if (g) g.onclick = (e) => { e.preventDefault(); go("carve"); };
      if (!vols.length) return;
      const sel = new Set();
      let q = "", onlyOk = false;
      const getOut = out.bind(run);
      const shown = () => files.filter((e) => (!q || e.path.toLowerCase().includes(q)) && (!onlyOk || ["excellent", "good"].includes(e.chance)));
      const folder = (p) => p.slice(0, p.lastIndexOf("/")) || "/";
      const date = (t) => t ? new Date(t * 1000).toLocaleString() : "—";
      const update = () => {
        const tot = [...sel].reduce((a, id) => a + (entries[id]?.size || 0), 0);
        $("[data-selinfo]", run).textContent = sel.size ? `${num(sel.size)} file(s) selected · ${bytes(tot)}` : "Select files to recover.";
        $("[data-rec]", run).disabled = !sel.size || !getOut();
      };
      const draw = () => {
        const list = shown();
        $("[data-empty]", run).classList.toggle("hidden", list.length > 0);
        $("[data-body]", run).innerHTML = list.slice(0, 3000).map((e) => {
          const [c, l] = CHANCE[e.chance] || CHANCE.unknown;
          return `<tr><td><input type="checkbox" data-id="${e.id}" ${sel.has(e.id) ? "checked" : ""}></td><td><span class="primary-cell">${esc(e.name)}</span>${e.deleted ? "" : ' <span class="pill">live</span>'}${e.note ? `<div class="muted small">${esc(e.note)}</div>` : ""}</td><td class="muted small ellipsis" style="max-width:260px" title="${esc(folder(e.path))}">${esc(folder(e.path))}</td><td class="num">${bytes(e.size)}</td><td class="small">${date(e.modified)}</td><td><span class="pill ${c}" title="${e.intact_percent}% of its clusters are still free">${l}</span></td></tr>`;
        }).join("") + (list.length > 3000 ? `<tr><td colspan="6" class="muted small">Showing 3,000 of ${num(list.length)}. Use the filter to narrow the list.</td></tr>` : "");
        $$("[data-id]", run).forEach((b) => (b.onchange = () => { b.checked ? sel.add(+b.dataset.id) : sel.delete(+b.dataset.id); update(); }));
        update();
      };
      $("[data-q]", run).oninput = (e) => { q = e.target.value.toLowerCase(); draw(); };
      $$("[data-ch] button", run).forEach((b) => (b.onclick = () => { $$("[data-ch] button", run).forEach((x) => x.classList.remove("on")); b.classList.add("on"); onlyOk = b.dataset.v === "ok"; draw(); }));
      $("[data-all]", run).onchange = (e) => { shown().forEach((f) => (e.target.checked ? sel.add(f.id) : sel.delete(f.id))); draw(); };
      run.addEventListener("input", update);
      $("[data-rec]", run).onclick = () => runTask(async () => {
        const rr = $("[data-recrun]", run);
        rr.innerHTML = "";
        const pc = progressCard({ title: "Recovering files", labels: ["Done", "Saved"] });
        rr.appendChild(pc.el);
        progressSink = (p) => { if (p.task === "fs_recover") pc.set((p.pos / Math.max(p.total, 1)) * 100, p.message, [`${num(p.pos)} / ${num(p.total)}`, num(p.found)]); };
        try {
          const r = await call("fs_recover", { ids: [...sel], outDir: getOut() });
          pc.done();
          pc.set(100, `${r.cancelled ? "Stopped. " : ""}Saved ${num(r.saved)} file(s) to ${r.out_dir}, with an evidence report (diskwitness-report.json).`, [num(r.saved), num(r.saved)]);
          if (r.unsure) rr.insertAdjacentHTML("beforeend", `<div class="callout warn mt">${ico("alert")}<div><b>${num(r.unsure)} file(s) may not hold their old contents.</b> They come from a deleted snapshot, and their space may have been used since. They are in the folder “not-certain”. Open and check each one.</div></div>`);
          if (r.failed.length) rr.insertAdjacentHTML("beforeend", `<div class="callout warn mt">${ico("alert")}<div><b>${r.failed.length} file(s) could not be recovered.</b><div class="small">${r.failed.slice(0, 8).map(esc).join("<br>")}</div></div></div>`);
          rr.insertAdjacentHTML("beforeend", `<div class="row mt"><button class="btn" data-open>${ico("folder")} Open folder</button></div>`);
          $("[data-open]", rr).onclick = () => call("open_path", { path: r.out_dir });
        } catch { pc.done(); pc.set(null, "Recovery failed."); }
      });
      draw();
    }
  },
};

// ============================================================ DRIVE HEALTH
const VERDICT = { good: ["green", "Healthy"], caution: ["amber", "Caution"], failing: ["red", "Failing"], unknown: ["", "No data"] };
PAGES.health = {
  title: "Drive health",
  sub: "SMART and reliability counters for every drive, with a plain verdict. A failing drive should be imaged before anything else.",
  render(root) {
    root.innerHTML = `<div class="row"><div class="muted small grow">${canElevate() ? "Restart as administrator to read wear, temperature and error counters." : ""}</div><button class="btn sm" data-r>${ico("refresh")} Refresh</button></div><div data-out class="mt"></div>`;
    const load = async () => {
      const o = $("[data-out]", root);
      o.innerHTML = `<div class="card card-pad row"><div class="spinner"></div> Asking the drives…</div>`;
      let list;
      try { list = await call("disk_health"); } catch { o.innerHTML = ""; return; }
      if (!list.length) { o.innerHTML = `<div class="callout info">${ico("info")}<div><b>No health data.</b> ${S.sys.os === "windows" ? "Windows did not report any physical disks." : "Install smartmontools (<span class=\"mono\">smartctl</span>) to read SMART data."}</div></div>`; return; }
      const v = (x) => (x == null ? "—" : num(x));
      o.innerHTML = list.map((d) => {
        const [c, l] = VERDICT[d.verdict] || VERDICT.unknown;
        return `<div class="card card-pad mt"><div class="row"><div class="tile ${c === "red" ? "red" : c === "amber" ? "amber" : "green"}">${ico("disk")}</div><div class="grow"><div class="card-title" style="margin:0">${esc(d.model || d.device)}</div><div class="muted small">${esc([d.media, d.bus, d.size ? bytes(d.size) : "", d.serial ? "S/N " + d.serial : ""].filter(Boolean).join(" · "))}</div></div><span class="pill ${c}" style="font-size:14px">${l}</span></div>
          <div class="grid-4 mt"><div class="stat"><span>Reported</span><b>${esc(d.reported || "—")}</b></div><div class="stat"><span>Temperature</span><b>${d.temperature_c == null ? "—" : d.temperature_c + " °C"}</b></div><div class="stat"><span>Power-on hours</span><b>${v(d.power_on_hours)}</b></div><div class="stat"><span>SSD wear</span><b>${d.wear_percent == null ? "—" : d.wear_percent + "%"}</b></div>
          <div class="stat"><span>Remapped sectors</span><b>${v(d.reallocated_sectors)}</b></div><div class="stat"><span>Pending sectors</span><b>${v(d.pending_sectors)}</b></div><div class="stat"><span>Uncorrectable errors</span><b>${v(d.uncorrectable_errors)}</b></div><div class="stat"><span>Verdict</span><b>${l}</b></div></div><div class="muted small mt">Data from ${esc(d.source)}.</div>
          ${d.reasons.length ? `<ul class="small mt" style="margin-bottom:0">${d.reasons.map((r) => `<li>${esc(r)}</li>`).join("")}</ul>` : ""}
          ${d.verdict === "failing" || d.verdict === "caution" ? `<div class="row mt"><button class="btn primary" data-img>${ico("copy")} Image this drive</button></div>` : ""}</div>`;
      }).join("");
      $$("[data-img]", o).forEach((b) => (b.onclick = () => go("image")));
    };
    $("[data-r]", root).onclick = load;
    load();
    surfaceScan(root);
    fakeTest(root);
  },
};

function surfaceScan(root) {
  root.insertAdjacentHTML("beforeend", `
    <div class="section-title"><h2>Can every part of the drive be read?</h2></div>
    <div data-surf><div class="card card-pad"><p class="card-sub" style="margin-top:0">Reads the whole drive once, writes nothing, and maps the parts that fail or are unusually slow. A large hard disk takes hours. If the drive already clicks or drops out, skip this and image it.</p><div data-ssrc></div>
      <div class="row mt"><div class="grow"></div><button class="btn primary" data-sgo disabled>${ico("search")} Scan the surface</button></div></div>
      <div data-sres class="mt"></div></div>`);
  const box = $("[data-surf]", root), btn = $("[data-sgo]", box), res = $("[data-sres]", box);
  let src = null;
  drivePicker($("[data-ssrc]", box), { kinds: ["disk", "volume"], allowImage: false, onPick: (s) => { src = s; btn.disabled = false; } });
  const COLORS = ["var(--line)", "var(--ok)", "var(--warn)", "var(--bad)"], NAMES = ["Not read", "Good", "Slow", "Unreadable"];
  const map = (cells) => `<div class="card card-pad mt"><div role="img" aria-label="Map of the drive" style="display:grid;grid-template-columns:repeat(auto-fill,minmax(10px,1fr));gap:2px">${[...cells].map((c) => `<i style="height:10px;border-radius:2px;background:${COLORS[c]}"></i>`).join("")}</div>
    <div class="row mt small muted" style="gap:16px">${NAMES.map((n, i) => `<span><i style="display:inline-block;width:10px;height:10px;border-radius:2px;background:${COLORS[i]}"></i> ${n}</span>`).join("")}</div></div>`;
  btn.onclick = () => runTask(async () => {
    btn.disabled = true;
    res.innerHTML = "<div data-pc></div><div data-map></div>";
    const pc = progressCard({ title: `Reading ${src.title}`, labels: ["Read", "Unreadable", "Speed", "Time left"] });
    $("[data-pc]", res).appendChild(pc.el);
    const t0 = performance.now();
    progressSink = (p) => {
      if (p.task !== "surface") return;
      const rate = p.pos / Math.max((performance.now() - t0) / 1000, 0.001);
      pc.set((p.pos / p.total) * 100, `${bytes(p.pos)} of ${bytes(p.total)}`, [bytes(p.pos), bytes(p.found), `${bytes(rate)}/s`, dur((p.total - p.pos) / rate)]);
      $("[data-map]", res).innerHTML = map(p.message);
    };
    let r;
    try { r = await call("surface_scan", { source: src.path }); } catch { pc.done(); btn.disabled = false; return; }
    pc.done();
    const sum = (l) => l.reduce((a, x) => a + x[1], 0);
    const part = r.done < r.size ? ` Only the first ${bytes(r.done)} of ${bytes(r.size)} were read, because the scan was stopped.` : "";
    const img = `<div class="mt"><button class="btn primary" data-simg>${ico("copy")} Image this drive</button></div>`;
    res.innerHTML = (r.bad.length
      ? `<div class="callout bad">${ico("alert")}<div><b>${bytes(sum(r.bad))} cannot be read</b>, in ${num(r.bad.length)} place(s). The drive is failing or damaged.${part} Copy it before anything else.${img}</div></div>`
      : r.slow.length
        ? `<div class="callout warn">${ico("alert")}<div><b>Everything could be read, but ${bytes(sum(r.slow))} very slowly.</b> Often this comes before a failure.${part} Copy the drive soon.${img}</div></div>`
        : `<div class="callout good">${ico("check")}<div><b>No trouble found.</b> 1 MB takes ${r.average_ms.toFixed(1)} ms on average, ${Math.round(r.worst_ms)} ms at worst.${part}</div></div>`)
      + map(r.cells)
      + (r.bad.length + r.slow.length ? evTable("Where", ["State", "Position", "Length"], [...r.bad.map((x) => ["Unreadable", ...x]), ...r.slow.map((x) => ["Slow", ...x])].slice(0, 500).map(([s, o, n]) => [s, `<span class="mono">${num(o)}</span>`, bytes(n)]), r.bad.length + r.slow.length) : "");
    const b = $("[data-simg]", res);
    if (b) b.onclick = () => go("image");
    btn.disabled = false;
  });
}

/** Does a USB stick or memory card really have the size it claims? */
function fakeTest(root) {
  const jf = folderField("Keep the original contents in", "A folder on a different drive");
  root.insertAdjacentHTML("beforeend", `
    <div class="section-title"><h2>Is this USB stick or memory card genuine?</h2></div>
    <div data-fake><div class="callout warn">${ico("alert")}<div><b>This test writes to the drive.</b> It writes small test blocks and then puts the original contents back. If the stick holds anything important, copy it off first.</div></div>
      <div class="card card-pad mt"><p class="card-sub" style="margin-top:0">Fake sticks and cards claim more space than they have, and lose the files that do not fit. Choose the whole drive.</p><div data-fsrc></div>
        <div class="grid-2 mt">${jf.html}<div class="field"><label class="label">&nbsp;</label><label class="row small" style="gap:8px"><input type="checkbox" data-fack> Anything important on it is copied elsewhere.</label></div></div>
        <div class="row mt"><div class="muted small grow" data-fhint></div><button class="btn primary" data-fgo disabled>${ico("bolt")} Test the real size</button></div></div>
      <div data-fres class="mt"></div></div>`);
  const box = $("[data-fake]", root), btn = $("[data-fgo]", box), hint = $("[data-fhint]", box), res = $("[data-fres]", box);
  const getJ = jf.bind(box);
  let src = null;
  const check = () => {
    const ack = $("[data-fack]", box).checked;
    btn.disabled = !src || !getJ() || !ack;
    hint.textContent = !src ? "Choose the drive." : !getJ() ? "Choose a folder on a different drive." : !ack ? "Tick the box." : "Close any window or program that uses the drive.";
  };
  drivePicker($("[data-fsrc]", box), { kinds: ["disk"], allowImage: false, only: (s) => s.removable, none: "No USB stick or memory card found. Plug it in, then open this page again.", onPick: (s) => { src = s; res.innerHTML = ""; check(); } }).refresh();
  box.addEventListener("input", check); box.addEventListener("change", check);
  twoStep(btn, btn.innerHTML, "Click again to write to the drive", () => runTask(async () => {
    btn.disabled = true;
    res.innerHTML = "";
    const pc = progressCard({ title: `Testing ${src.title}`, labels: ["Round"] });
    res.appendChild(pc.el);
    progressSink = (p) => { if (p.task === "capacity") pc.set((p.pos / p.total) * 100, "Do not unplug the drive.", [`${p.pos + 1}`]); };
    let r;
    try { r = await call("capacity_test", { source: src.path, journalDir: getJ() }); } catch { pc.done(); check(); return; }
    pc.done();
    const left = r.restored ? "" : `<div class="callout bad mt">${ico("alert")}<div><b>Some original contents could not be put back.</b> Under Repair, open this journal to undo: <span class="mono">${esc(r.journal)}</span></div></div>`;
    res.innerHTML = (r.verdict === "genuine"
      ? `<div class="callout good">${ico("check")}<div><b>The size is real.</b> It claims ${bytes(r.claimed)}, and all ${num(r.tested)} places tested kept their data.</div></div>`
      : r.verdict === "fake"
        ? `<div class="callout bad">${ico("alert")}<div><b>This drive is fake.</b> It claims ${bytes(r.claimed)} but really holds about ${bytes(r.real)}. ${r.wraps ? "Files saved past that point overwrite earlier files." : "Files saved past that point are lost."} Stop saving to it.<div class="mt"><button class="btn primary" data-fimg>${ico("copy")} Copy only the real part</button></div></div></div>`
        : `<div class="callout bad">${ico("alert")}<div><b>This drive is faulty.</b> ${num(r.failed)} of ${num(r.tested)} places tested lost their data. Copy what you need off it and replace it.</div></div>`) + left;
    const b = $("[data-fimg]", res);
    if (b) b.onclick = () => { S.realSize = { path: src.path, size: r.real }; go("image"); };
    check();
  }));
  check();
}

// ============================================================ SAFE REPAIR
/** A button that needs a second click within 5 s. */
function twoStep(btn, label, confirmLabel, action) {
  let armed = false, t;
  btn.onclick = () => {
    if (!armed) { armed = true; btn.innerHTML = `${ico("alert")} ${esc(confirmLabel)}`; btn.classList.add("danger"); t = setTimeout(() => { armed = false; btn.innerHTML = label; btn.classList.remove("danger"); }, 5000); return; }
    clearTimeout(t); armed = false; btn.innerHTML = label; btn.classList.remove("danger"); action();
  };
}
function writesTable(p) {
  return `<div class="table-wrap mt"><table><thead><tr><th>Sectors to write</th><th class="num">Location</th><th class="num">Size</th><th class="num">Bytes changing</th></tr></thead><tbody>${p.writes.map((w) => `<tr><td>${esc(w.what)}</td><td class="num mono">LBA ${num(Math.floor(w.offset / 512))}</td><td class="num">${bytes(w.len)}</td><td class="num">${num(w.bytes_changed)}</td></tr>`).join("")}</tbody></table></div>`;
}
PAGES.repair = {
  title: "Safe repair",
  sub: "Fixes damaged partition tables and boot sectors from the backups the disk keeps. You see every change first, the original sectors are saved, and any repair can be undone.",
  render(root) {
    const jf = folderField("Save the undo journal to", "A folder on a different drive");
    root.innerHTML = `
      <div class="callout info">${ico("info")}<div><b>Repairs write to the drive.</b> If the drive holds irreplaceable data and may be failing, <a href="#" data-img>image it first</a> and repair the image, or recover files first.</div></div>
      <div class="card card-pad mt"><div class="card-title"><span class="step-num">1</span>Choose the drive</div><p class="card-sub">Pick the whole disk to check its partition table and every partition, or one volume.</p><div data-src></div>
        <div class="row mt"><div class="grow"></div><button class="btn primary" data-check disabled>${ico("radar")} Check for damage</button></div></div>
      <div data-out></div>
      <div class="section-title"><h2>Undo a repair</h2></div>
      <div class="card card-pad"><p class="card-sub" style="margin-top:0">Every repair saves a journal with the original sectors. Undo puts them back, but only if nothing else has changed those sectors since.</p>
        <div class="row"><button class="btn" data-pickj>${ico("file")} Open a journal…</button><div class="grow small" data-jinfo></div><button class="btn hidden" data-undo>${ico("history")} Undo this repair</button></div></div>`;
    $("[data-img]", root).onclick = (e) => { e.preventDefault(); go("image"); };
    let src = null;
    const check = $("[data-check]", root);
    drivePicker($("[data-src]", root), { onPick: (s) => { src = s; check.disabled = false; $("[data-out]", root).innerHTML = ""; } });
    check.onclick = () => runTask(async () => {
      const out = $("[data-out]", root);
      out.innerHTML = `<div class="card card-pad mt row"><div class="spinner"></div> Checking ${esc(src.title)}… (read-only)</div>`;
      let plans;
      try { plans = await call("repair_check", { source: src.path }); } catch { out.innerHTML = ""; return; }
      if (!plans.length) { out.innerHTML = `<div class="callout good mt">${ico("check")}<div><b>No repairable damage found.</b> The partition table and boot sectors of ${esc(src.title)} are intact. If files are missing, try <a href="#" data-go="undelete">Deleted files</a>.</div></div>`; $$("[data-go]", out).forEach((a) => (a.onclick = (e) => { e.preventDefault(); go(a.dataset.go); })); return; }
      out.innerHTML = `
        <div class="section-title"><h2>Found ${plans.length} problem(s)</h2><span class="muted small">Nothing has been written yet.</span></div>
        ${plans.map((p, i) => `<div class="card card-pad mt"><label class="row" style="align-items:flex-start;gap:12px;cursor:pointer"><input type="checkbox" data-pl="${i}" ${p.severity === "critical" ? "checked" : ""} style="margin-top:5px">
          <div class="grow"><div class="row"><div class="card-title grow" style="margin:0">${esc(p.title)}</div><span class="pill ${p.severity === "critical" ? "red" : "amber"}">${p.severity === "critical" ? "Data unreachable" : "Advisory"}</span></div>
          <p class="small" style="margin:8px 0 4px"><b>Problem.</b> ${esc(p.problem)}</p><p class="small" style="margin:0"><b>Fix.</b> ${esc(p.fix)}</p>
          ${writesTable(p)}</div></label></div>`).join("")}
        <div class="card card-pad mt"><div class="card-title"><span class="step-num">2</span>Apply</div>
          <div class="grid-2">${jf.html}<div class="field"><label class="label">&nbsp;</label><label class="row small" style="gap:8px"><input type="checkbox" data-ack> I understand DiskWitness will write to ${esc(src.title)}.</label></div></div>
          <div class="row mt"><div class="muted small grow" data-hint></div><button class="btn primary lg" data-apply disabled>${ico("check")} Repair selected</button></div></div>
        <div data-res></div>`;
      const getJ = jf.bind(out);
      const applyBtn = $("[data-apply]", out), hint = $("[data-hint]", out);
      const chosen = () => $$("[data-pl]", out).filter((c) => c.checked).map((c) => plans[+c.dataset.pl].id);
      const validate = () => {
        const n = chosen().length, j = getJ(), ack = $("[data-ack]", out).checked;
        applyBtn.disabled = !n || !j || !ack;
        hint.textContent = !n ? "Select at least one repair." : !j ? "Choose where to save the undo journal." : !ack ? "Tick the confirmation box." : `${n} repair(s) ready. You will be asked to click twice.`;
      };
      out.addEventListener("input", validate); out.addEventListener("change", validate);
      const label = applyBtn.innerHTML;
      twoStep(applyBtn, label, `Click again to write to ${src.title}`, () => runTask(async () => {
        applyBtn.disabled = true;
        const res = $("[data-res]", out);
        res.innerHTML = `<div class="card card-pad mt row"><div class="spinner"></div> Saving journal, writing and verifying…</div>`;
        let r;
        try { r = await call("repair_apply", { source: src.path, ids: chosen(), journalDir: getJ() }); } catch { res.innerHTML = ""; applyBtn.disabled = false; return; }
        res.innerHTML = r.map((x) => x.error
          ? `<div class="callout bad mt">${ico("alert")}<div><b>${esc(x.title)}: not repaired.</b> ${esc(x.error)}</div></div>`
          : `<div class="callout good mt">${ico("check")}<div><b>${esc(x.title)}: done and verified.</b><div class="small">Undo journal: <span class="mono">${esc(x.journal)}</span></div></div></div>`).join("")
          + `<div class="callout info mt">${ico("info")}<div>Unplug and reconnect the drive (or restart) so the system reads the repaired structures.</div></div>`;
      }));
      validate();
    });
    // ---- undo
    let jpath = null;
    const undoBtn = $("[data-undo]", root);
    $("[data-pickj]", root).onclick = async () => {
      const p = await pickFile("Open a repair journal", [{ name: "DiskWitness repair journal", extensions: ["json"] }]);
      if (!p) return;
      try {
        const j = await call("repair_journal", { path: p });
        jpath = p;
        $("[data-jinfo]", root).innerHTML = `<b>${esc(j.title)}</b> on <span class="mono">${esc(j.target)}</span> · ${new Date(j.created_unix * 1000).toLocaleString()} · <span class="pill ${j.state === "applied" ? "green" : ""}">${esc(j.state)}</span>`;
        undoBtn.classList.toggle("hidden", j.state === "undone");
      } catch { jpath = null; undoBtn.classList.add("hidden"); }
    };
    const ul = undoBtn.innerHTML;
    twoStep(undoBtn, ul, "Click again to restore the original sectors", () => runTask(async () => {
      try {
        const r = await call("repair_undo", { path: jpath });
        toast(`Undone: ${r.restored} range(s) restored${r.already_original ? `, ${r.already_original} already original` : ""}.`, "info");
        undoBtn.classList.add("hidden");
      } catch {}
    }));
  },
};

// ============================================================ CARVE
PAGES.carve = {
  title: "Deep scan (carving)",
  sub: "Scans every sector for known file structures. Works after deletion, formatting or a destroyed filesystem.",
  render(root) {
    const out = folderField("Save recovered files to", "Choose a folder on a different drive");
    const groups = [
      ["Photos & pictures", { jpg: "JPEG", png: "PNG", tif: "Camera RAW / TIFF", raf: "Fujifilm RAW", psd: "Photoshop", gif: "GIF", bmp: "BMP", jp2: "JPEG 2000", jxl: "JPEG XL", svg: "SVG / maps / XML books", ps: "EPS / PostScript" }],
      ["Documents & mail", { zip: "Office / ZIP", ole: "Office 97-2003 / MSG", pdf: "PDF", rtf: "Rich text", one: "OneNote", html: "Web pages", mobi: "Kindle books", djvu: "DjVu", chm: "Windows help", pst: "Outlook mailbox", eml: "E-mail messages", mbox: "Thunderbird mail", vcf: "Contacts / calendar" }],
      ["Video & audio", { mp4: "MP4 / MOV / HEIC", riff: "WAV / AVI / WEBP", mkv: "MKV / WebM", wmv: "Windows Media", m2ts: "AVCHD / Blu-ray", ts: "MPEG-TS", mpg: "MPEG / DVD", flv: "Flash video", rm: "RealMedia", mxf: "Broadcast (MXF)", mp3: "MP3", flac: "FLAC", aac: "AAC", ogg: "OGG", wav: "Long WAV", aif: "AIFF", caf: "CAF", ape: "Monkey's Audio", wv: "WavPack", amr: "Voice (AMR)", mid: "MIDI" }],
      ["Design, archives & other", { indd: "InDesign", dxf: "DXF drawings", step: "STEP", stl: "STL (text)", blend: "Blender", fbx: "FBX", glb: "glTF", ttf: "Fonts", rar: "RAR", "7z": "7-Zip", gz: "GZ / TGZ", bz2: "BZ2", xz: "XZ", zst: "Zstandard", lz4: "LZ4", tar: "TAR / OVA", cab: "CAB", wim: "WIM", deb: "DEB", rpm: "RPM", sqlite: "SQLite", kdbx: "KeePass", fit: "FIT activities", exe: "EXE / DLL", evtx: "Event logs", hive: "Registry", vmdk: "Virtual machine disks" }],
    ];
    const label = Object.assign({}, ...groups.map(([, kinds]) => kinds));
    const on = new Set(Object.keys(label));
    root.innerHTML = `
      <div class="card card-pad"><div class="card-title"><span class="step-num">1</span>Where were the files?</div><p class="card-sub">Choose the drive, partition or disk image to scan.</p><div data-src></div></div>
      <div class="card card-pad"><div class="card-title"><span class="step-num">2</span>What to look for</div><p class="card-sub">Fewer types scan faster and produce less noise.</p>
        <div class="grid-4">${groups.map(([g, kinds], i) => `<div data-group="${i}"><div class="label" style="margin-bottom:8px">${g} · <a data-flip-all>None</a></div><div class="chips">${Object.keys(kinds).map((e) => `<button class="chip on" data-ext="${e}"><span class="check"></span>${label[e]}</button>`).join("")}</div></div>`).join("")}</div>
        <div class="grid-2 mt">${out.html}
          <div class="field"><label class="label">Scan depth</label><div class="segmented" data-align><button class="on" data-v="512">Fast · sector aligned</button><button data-v="1">Thorough · every byte</button></div></div></div>
        <label class="row small mt" style="gap:8px"><input type="checkbox" data-pieces> Also put JPEG, PNG, ZIP and Office files back together when they lie in two pieces. Slower, and many photos cannot be joined.</label>
      </div>
      <div class="row mt"><div class="muted small grow" data-hint>Select a source to begin.</div><button class="btn primary lg" data-start disabled>${ico("play")} Start scan</button></div>
      <div data-run class="mt"></div>`;
    let src = null, align = 512;
    const getOut = out.bind(root);
    const hint = $("[data-hint]", root), start = $("[data-start]", root);
    const validate = () => {
      const o = getOut();
      start.disabled = !src || !o || on.size === 0;
      hint.textContent = !src ? "Select a source to begin." : !o ? "Choose where to save recovered files." : on.size === 0 ? "Select at least one file type." : `Ready to scan ${src.title}${src.size ? " (" + bytes(src.size) + ")" : ""}.`;
    };
    drivePicker($("[data-src]", root), { onPick: (s) => { src = s; validate(); } });
    const chip = (c, yes) => { c.classList.toggle("on", yes); yes ? on.add(c.dataset.ext) : on.delete(c.dataset.ext); };
    $$("[data-group]", root).forEach((g) => {
      const chips = $$("[data-ext]", g), flip = $("[data-flip-all]", g);
      const say = () => (flip.textContent = chips.some((c) => c.classList.contains("on")) ? "None" : "All");
      chips.forEach((c) => (c.onclick = () => { chip(c, !c.classList.contains("on")); say(); validate(); }));
      flip.onclick = () => { const yes = flip.textContent === "All"; chips.forEach((c) => chip(c, yes)); say(); validate(); };
    });
    $$("[data-align] button", root).forEach((b) => (b.onclick = () => { $$("[data-align] button", root).forEach((x) => x.classList.remove("on")); b.classList.add("on"); align = +b.dataset.v; }));
    root.addEventListener("input", validate);
    start.onclick = () => runTask(async () => {
      const run = $("[data-run]", root);
      run.innerHTML = "";
      start.disabled = true;
      const pc = progressCard({ title: `Scanning ${src.title}`, labels: ["Scanned", "Files found", "Speed", "Time left"] });
      run.appendChild(pc.el);
      const res = resultsTable(run, getOut());
      const t0 = performance.now();
      progressSink = (p) => {
        if (p.task === "join") { pc.set(p.total ? p.pos / p.total * 100 : 0, `Looking for second pieces: file ${num(p.pos)} of ${num(p.total)}`, [null, num(p.found), "", ""].map((x, i) => x ?? $(`[data-s${i}]`, pc.el).textContent)); return; }
        if (p.task !== "carve") return;
        const el = (performance.now() - t0) / 1000, rate = p.pos / Math.max(el, 0.001);
        pc.set(p.total ? (p.pos / p.total) * 100 : 0, `${bytes(p.pos)} of ${bytes(p.total)}`, [bytes(p.pos), num(p.found), `${bytes(rate)}/s`, dur((p.total - p.pos) / rate)]);
      };
      carvedSink = (f) => res.add(f);
      try {
        const r = await call("start_carve", { source: src.path, outDir: getOut(), types: [...on], align, pieces: $("[data-pieces]", root).checked });
        pc.set(r.cancelled ? null : 100, r.cancelled ? `Stopped after ${bytes(r.bytes_scanned)}. Files found so far are saved.` : `Finished. ${num(r.files.length)} file(s) saved to ${r.out_dir}`, [bytes(r.bytes_scanned), num(r.files.length)]);
        res.finish(r.files.length);
      } catch { pc.set(null, "The scan could not run."); }
      pc.done(); start.disabled = false;
    });
    validate();
  },
};

function resultsTable(container, outDir) {
  const el = document.createElement("div");
  el.className = "mt";
  el.innerHTML = `<div class="section-title" style="margin-top:22px"><h2>Recovered files <span class="pill blue" data-count>0</span></h2>
      <div class="row"><div class="segmented" data-filter></div><button class="btn sm" data-open>${ico("folder")} Open folder</button></div></div>
    <div class="table-wrap"><table><thead><tr><th>Type</th><th>File</th><th>Condition</th><th class="num">Size</th><th class="num">Offset</th><th>SHA-256</th></tr></thead><tbody data-body></tbody></table>
    <div class="empty" data-empty>${ico("files")}<h3>No files yet</h3><div>Recovered files appear here as they are found.</div></div></div>`;
  container.appendChild(el);
  $("[data-open]", el).onclick = () => call("open_path", { path: outDir });
  const rows = [], counts = {};
  let filter = "all";
  const color = {};
  for (const [c, exts] of [
    ["blue", "jpg png gif bmp tif cr2 cr3 nef arw dng orf rw2 pef raf psd psb heic avif webp srw 3fr rwl iiq dcr erf mef jp2 j2k jxl svg ps eps docx docm doc odt rtf one pub html mobi azw3 djvu chm fb2 epub enex indd idml odg cdr ora kra"],
    ["green", "mp4 mov m4a 3gp mkv webm wmv wma avi wav mp3 ogg opus ogv m4v f4v ts m2ts mpg vob flv rm mxf flac aac aif caf ape wv amr awb mid xlsx xlsm xlsb xls ods mpp"],
    ["red", "pdf"], ["amber", "sqlite pst ost msg pptx pptm ppt odp vcf ics eml mbox kdbx gpx kml kmz tcx fit"], ["violet", "zip rar 7z jar apk ipa gz tgz bz2 xz zst lz4 tar ova cab wim deb rpm"],
  ]) for (const e of exts.split(" ")) color[e] = c;
  const rowHtml = (f) => `<tr><td><span class="pill ${color[f.ext] || ""}">${esc(f.ext.toUpperCase())}</span></td><td><span class="primary-cell">${esc(f.name)}</span><div class="muted small">${esc(f.format)}</div></td><td>${{ complete: '<span class="pill green">Complete</span>', damaged: '<span class="pill red">Damaged</span>' }[f.verdict] || '<span class="pill">Cannot tell</span>'}${f.pieces > 1 ? ' <span class="pill blue">Joined</span>' : ""}<div class="muted small">${esc(f.reason || "")}</div></td><td class="num">${bytes(f.len)}</td><td class="num mono">${hex(f.offset)}</td><td class="mono muted ellipsis" style="max-width:220px" title="${f.sha256}">${f.sha256.slice(0, 16)}…</td></tr>`;
  const body = $("[data-body]", el);
  const renderFilter = () => {
    const keys = Object.keys(counts);
    $("[data-filter]", el).innerHTML = [`<button class="${filter === "all" ? "on" : ""}" data-f="all">All ${rows.length}</button>`, ...keys.map((k) => `<button class="${filter === k ? "on" : ""}" data-f="${k}">${k.toUpperCase()} ${counts[k]}</button>`)].join("");
    $$("[data-f]", el).forEach((b) => (b.onclick = () => { filter = b.dataset.f; renderFilter(); body.innerHTML = rows.filter((r) => filter === "all" || r.ext === filter).slice(-2000).map(rowHtml).join(""); }));
  };
  let pending = false;
  return {
    add(f) {
      rows.push(f); counts[f.ext] = (counts[f.ext] || 0) + 1;
      $("[data-empty]", el).classList.add("hidden");
      $("[data-count]", el).textContent = num(rows.length);
      if (filter === "all" || filter === f.ext) { if (body.children.length < 2000) body.insertAdjacentHTML("beforeend", rowHtml(f)); }
      if (!pending) { pending = true; requestAnimationFrame(() => { pending = false; renderFilter(); }); }
    },
    finish(n) { if (!n) $("[data-empty]", el).innerHTML = `${ico("info")}<h3>No files found</h3><div>Try “Thorough” depth or more file types. Overwritten data cannot be recovered.</div>`; },
  };
}

// ============================================================ RANSOMWARE
PAGES.ransom = {
  title: "Ransomware recovery",
  sub: "Assess the damage, identify the strain and recover everything that can honestly be recovered.",
  render(root, opts) {
    root.innerHTML = `
      <div class="row" style="margin-bottom:18px"><div class="segmented" data-tabs>
        <button class="on" data-t="scan">${ico("radar")} Scan & plan</button>
        <button data-t="shadows">${ico("history")} Shadow copies</button>
        <button data-t="salvage">${ico("layers")} Salvage</button>
        <button data-t="keystream">${ico("key")} Known-plaintext</button></div></div>
      <div data-tab></div>`;
    const tabs = { scan: ransomScan, shadows: ransomShadows, salvage: ransomSalvage, keystream: ransomKeystream };
    const show = (t, o) => { $$("[data-tabs] button", root).forEach((b) => b.classList.toggle("on", b.dataset.t === t)); const c = $("[data-tab]", root); c.innerHTML = ""; tabs[t](c, o || {}, show); };
    $$("[data-tabs] button", root).forEach((b) => (b.onclick = () => !S.busy && show(b.dataset.t)));
    show(opts.tab || "scan", opts);
  },
};

let lastRansom = null;
function ransomScan(root, _o, show) {
  const dir = folderField("Folder or drive to check", "e.g. C:\\Users or D:\\");
  root.innerHTML = `
    <div class="callout info">${ico("info")}<div><b>What to expect.</b> Modern ransomware with properly implemented encryption cannot be decrypted without the attacker's key. No honest tool says otherwise. DiskWitness finds what is recoverable: surviving shadow copies, deleted originals, unencrypted parts of files, weak crypto and families with free decryptors.</div></div>
    <div class="card card-pad mt"><div class="card-title"><span class="step-num">1</span>Scan affected files</div><p class="card-sub">Reads each file's header and samples its contents. Nothing is changed.</p>
      <div class="row" style="align-items:flex-end"><div class="grow">${dir.html}</div><button class="btn primary lg" data-start disabled>${ico("play")} Scan</button></div>
      <div class="chips mt" data-quick></div></div>
    <div data-run class="mt"></div>`;
  const get = dir.bind(root);
  const start = $("[data-start]", root);
  root.addEventListener("input", () => (start.disabled = !get()));
  loadSources().then((l) => {
    $("[data-quick]", root).innerHTML = l.filter((s) => s.mount).map((s) => `<button class="chip" data-q="${esc(s.mount)}">${ico("disk")} ${esc(s.title)}</button>`).join("");
    $$("[data-q]", root).forEach((c) => (c.onclick = () => { $("input", root).value = c.dataset.q; start.disabled = false; }));
  });
  const render = (r) => renderRansom($("[data-run]", root), r, show);
  if (lastRansom) render(lastRansom);
  start.onclick = () => runTask(async () => {
    const run = $("[data-run]", root);
    run.innerHTML = "";
    start.disabled = true;
    const pc = progressCard({ title: "Checking files", determinate: false, labels: ["Files checked", "Rate"] });
    run.appendChild(pc.el);
    const t0 = performance.now();
    progressSink = (p) => { if (p.task === "ransom") pc.set(null, p.message, [num(p.pos), `${num(Math.round(p.pos / ((performance.now() - t0) / 1000)))}/s`]); };
    try { lastRansom = await call("ransom_scan", { dir: get() }); render(lastRansom); }
    catch { pc.set(null, "Scan failed."); pc.done(); }
    start.disabled = false;
  });
}

function renderRansom(run, r, show) {
  const rep = r.report, c = rep.status_counts || {};
  const enc = c.encrypted || 0, part = c.partially_encrypted || 0, ok = c.intact || 0, unk = c.unknown || 0;
  const fam = rep.candidates?.[0];
  const actions = { "Restore from Volume Shadow Copies": "shadows", "Check Volume Shadow Copies": "shadows", "Salvage partially encrypted files": "salvage", "Try known-plaintext recovery": "keystream", "Carve deleted originals from the disk image": "carve", "Image the disk before any recovery attempt": "image" };
  run.innerHTML = `
    ${r.cancelled ? `<div class="callout warn">${ico("alert")}<div>Scan stopped early: results cover the files checked so far.</div></div>` : ""}
    <div class="grid-4 mt">
      <div class="stat"><span>Files checked</span><b>${num(rep.files_scanned)}</b></div>
      <div class="stat"><span><i style="background:var(--bad)"></i>Encrypted</span><b>${num(enc)}</b></div>
      <div class="stat"><span><i style="background:var(--warn)"></i>Partly encrypted</span><b>${num(part)}</b></div>
      <div class="stat"><span><i style="background:var(--ok)"></i>Intact</span><b>${num(ok)}</b>${unk ? `<div class="muted small">${num(unk)} undetermined</div>` : ""}</div>
    </div>
    ${enc + part === 0 ? `<div class="callout good mt">${ico("check")}<div><b>No encrypted files found here.</b> ${rep.ransom_notes.length ? "Ransom notes were found, so check other folders and drives." : "If you expected damage, scan the parent folder or the whole drive."}</div></div>` : ""}
    ${fam ? `<div class="family mt"><div class="tile red">${ico("shield")}</div><div class="grow">
        <div class="row"><h3>${esc(fam.family.name)}</h3><span class="pill red">Likely strain</span>${rep.candidates.length > 1 ? `<span class="muted small">also possible: ${rep.candidates.slice(1, 3).map((x) => esc(x.family.name)).join(", ")}</span>` : ""}</div>
        <ul class="evidence">${fam.evidence.map((e) => `<li class="pill">${esc(e)}</li>`).join("")}</ul>
        <p style="margin:12px 0 0;color:var(--text-2)">${esc(fam.family.decryptor)}</p>
        <div class="row mt"><button class="btn sm" data-url="https://www.nomoreransom.org/en/decryption-tools.html">${ico("ext")} No More Ransom decryptors</button><button class="btn ghost sm" data-url="https://id-ransomware.malwarehunterteam.com">${ico("ext")} Confirm with ID Ransomware</button></div>
      </div></div>` : ""}
    <div class="section-title"><h2>Recovery plan</h2></div>
    <div class="card card-pad"><div class="steps">${r.plan.map((s, i) => `<div class="stepper"><div class="n ${i < 2 ? "hot" : ""}">${i + 1}</div><div class="grow"><h4>${esc(s.title)}</h4><p>${esc(s.why)}</p>${s.command ? `<code>${esc(s.command)}</code>` : ""}</div>${actions[s.title] ? `<div><button class="btn sm" data-act="${actions[s.title]}">Open ${ico("chev")}</button></div>` : ""}</div>`).join("")}</div></div>
    ${rep.affected.length ? `<div class="section-title"><h2>Affected files <span class="pill red">${num(rep.affected.length)}</span></h2><button class="btn sm" data-salv>${ico("layers")} Salvage selected</button></div>
    <div class="table-wrap"><table><thead><tr><th><input type="checkbox" class="cb" data-all></th><th>Status</th><th>File</th><th>Real type</th><th>Added extension</th><th class="num">Size</th></tr></thead>
      <tbody>${rep.affected.slice(0, 3000).map((f, i) => `<tr><td><input type="checkbox" class="cb" data-f="${i}" ${f.status === "partially_encrypted" ? "checked" : ""}></td><td>${f.status === "encrypted" ? '<span class="pill red">Encrypted</span>' : '<span class="pill amber">Partly encrypted</span>'}</td><td class="ellipsis" style="max-width:420px" title="${esc(f.path)}"><span class="primary-cell">${esc(basename(f.path))}</span><div class="muted small ellipsis">${esc(f.path)}</div></td><td>${esc(f.original_ext || "—")}</td><td>${f.appended_ext ? `<span class="pill">.${esc(f.appended_ext)}</span>` : "—"}</td><td class="num">${bytes(f.size)}</td></tr>`).join("")}</tbody></table></div>` : ""}
    ${rep.ransom_notes.length ? `<div class="muted small mt">Ransom notes found: ${rep.ransom_notes.slice(0, 5).map((n) => `<span class="mono">${esc(n)}</span>`).join(", ")}</div>` : ""}`;
  $$("[data-url]", run).forEach((b) => (b.onclick = () => call("open_url", { url: b.dataset.url })));
  $$("[data-act]", run).forEach((b) => (b.onclick = () => { const a = b.dataset.act; if (a === "carve" || a === "image") go(a); else show(a); }));
  const all = $("[data-all]", run);
  if (all) all.onchange = () => $$("[data-f]", run).forEach((x) => (x.checked = all.checked));
  const sb = $("[data-salv]", run);
  if (sb) sb.onclick = () => {
    const paths = $$("[data-f]:checked", run).map((x) => rep.affected[+x.dataset.f].path);
    if (!paths.length) return toast("Select files to salvage first.", "info");
    show("salvage", { paths });
  };
}

function ransomShadows(root) {
  const dest = folderField("Copy to", "Folder on another drive");
  root.innerHTML = `
    <div class="card card-pad"><div class="row"><div class="grow"><div class="card-title">${ico("history")} Volume Shadow Copies</div><p class="card-sub" style="margin:0">Windows snapshots taken before the attack. Ransomware tries to delete them but often fails. A surviving snapshot restores files completely.</p></div><button class="btn primary" data-list>${ico("refresh")} Find snapshots</button></div></div>
    <div data-out class="mt"></div>
    <div class="card card-pad mt"><div class="card-title">Snapshots on another drive or in an image</div><p class="card-sub">For a drive taken from another computer, or an image of one. Choose a snapshot and DiskWitness shows that drive as it was on that day.</p><div data-src></div><div data-snaps class="mt"></div></div>`;
  const snaps = $("[data-snaps]", root);
  const look = async (src, deep) => {
    let l;
    snaps.innerHTML = `<div class="row small muted"><div class="spinner"></div> <span data-at>${deep ? "Reading the whole drive for deleted snapshots…" : "Looking for snapshots…"}</span></div>`;
    if (deep) progressSink = (p) => { const at = $("[data-at]", snaps); if (p.task === "snapshots" && at) at.textContent = `Reading the whole drive for deleted snapshots: ${bytes(p.pos)} of ${bytes(p.total)}`; };
    try { l = await call(deep ? "snapshots_search" : "snapshots_in", { path: src.path }); } catch { snaps.innerHTML = ""; return; }
    const more = deep || l.some((s) => s.deleted) ? "" : `<div class="row mt"><div class="muted small grow">Deleted snapshots can sometimes be brought back. Finding them means reading the whole drive once. Only this drive is read; nothing is written to it.</div><button class="btn" data-deep>${ico("refresh")} Look for deleted snapshots</button></div>`;
    const deeper = () => { const b = $("[data-deep]", snaps); if (b) b.onclick = () => look(src, true); };
    if (!l.length) { snaps.innerHTML = `<div class="callout warn">${ico("history")}<div>No ${deep ? "snapshots, not even deleted ones," : "snapshots"} on this drive. If it is locked, <a href="#" data-unlock>unlock it</a> first.</div></div>${more}`; $("[data-unlock]", snaps).onclick = (e) => { e.preventDefault(); go("bitlocker"); }; deeper(); return; }
    const shown = l.find((s) => s.shown);
    const day = (s) => s.created ? new Date(s.created * 1000).toLocaleString() : "an unknown day";
    snaps.innerHTML = `<div class="table-wrap"><table><thead><tr><th>Made on</th><th>Size of the drive</th><th></th></tr></thead><tbody>${l.map((s) => `<tr><td><span class="primary-cell">${esc(day(s))}</span>${s.deleted ? ` <span class="pill amber">Deleted, ${s.complete}% left</span>` : ""}${s.note ? `<div class="muted small">${esc(s.note)}</div>` : ""}</td><td>${bytes(s.size)}</td><td style="text-align:right">${s.shown ? `<span class="pill">Showing now</span>` : `<button class="btn" data-show="${s.number}">Show the drive as it was</button>`}</td></tr>`).join("")}</tbody></table></div>
      ${shown ? `<div class="callout good mt">${ico("check")}<div><b>Every page now reads this drive as it was on ${esc(day(shown))}.</b> <a href="#" data-files>Get files back</a> with "Also list files that were not deleted" on, or <a href="#" data-now>go back to how it is now</a>.${shown.deleted ? " <b>This snapshot was deleted.</b> Files whose space may have been used since are saved in a folder named “not-certain”. Open and check each of those." : ""}</div></div>` : ""}${deep ? `<div class="muted small mt">A deleted snapshot whose own list was overwritten cannot be found, so there may have been more.</div>` : ""}${more}`;
    deeper();
    snaps.querySelectorAll("[data-show]").forEach((b) => (b.onclick = async () => { b.disabled = true; try { await call("snapshot_show", { path: src.path, number: +b.dataset.show }); } catch { b.disabled = false; return; } look(src); }));
    if (shown) {
      $("[data-files]", snaps).onclick = (e) => { e.preventDefault(); S.selected = src; go("undelete"); };
      $("[data-now]", snaps).onclick = async (e) => { e.preventDefault(); await call("snapshot_show", { path: src.path, number: null }); look(src); };
    }
  };
  drivePicker($("[data-src]", root), { kinds: ["disk", "image"], onPick: look });
  $("[data-list]", root).onclick = async () => {
    const out = $("[data-out]", root);
    out.innerHTML = `<div class="card card-pad row"><div class="spinner"></div> Looking for snapshots…</div>`;
    let list;
    try { list = await invoke("shadows_list"); }
    catch (e) { out.innerHTML = `<div class="callout warn">${ico("lock")}<div><b>Couldn't list snapshots.</b> ${esc(e)}<br>Listing snapshots needs administrator rights.</div></div>`; return; }
    if (!list.length) { out.innerHTML = `<div class="card"><div class="empty">${ico("history")}<h3>No shadow copies on this computer</h3><div>The ransomware probably deleted them. Try carving deleted originals and salvage instead.</div></div></div>`; return; }
    out.innerHTML = `<div class="table-wrap"><table><thead><tr><th></th><th>Created</th><th>Volume</th><th>Snapshot</th></tr></thead><tbody>${list.map((s, i) => `<tr><td><input type="radio" name="sc" class="cb" value="${i}" ${i === list.length - 1 ? "checked" : ""}></td><td class="primary-cell">${esc(s.created)}</td><td>${esc(s.original_volume)}</td><td class="mono muted">${esc(s.device.split("\\").pop())}</td></tr>`).join("")}</tbody></table></div>
      <div class="card card-pad mt"><div class="card-title">Restore files from the selected snapshot</div><p class="card-sub">Enter a file or folder as it appears on the drive, e.g. <span class="mono">Users\\Ann\\Documents</span>.</p>
        <div class="grid-2"><div class="field"><label class="label">File or folder in the snapshot</label><input class="input" data-rel placeholder="Users\\Name\\Documents"></div>${dest.html}</div>
        <div class="row mt"><div class="spacer"></div><button class="btn primary" data-copy>${ico("copy")} Restore</button></div></div>`;
    const getDest = dest.bind(out);
    $("[data-copy]", out).onclick = async () => {
      const s = list[+$("input[name=sc]:checked", out).value];
      const rel = $("[data-rel]", out).value.trim();
      if (!rel || !getDest()) return toast("Enter the path to restore and a destination.", "info");
      const n = await call("shadows_copy", { device: s.device, rel, dest: getDest() });
      toast(`Restored ${num(n)} file(s).`, "ok");
      call("open_path", { path: getDest() });
    };
  };
}

function ransomSalvage(root, opts) {
  const out = folderField("Save salvaged data to", "Folder on another drive");
  let paths = opts.paths || [];
  root.innerHTML = `
    <div class="card card-pad"><div class="card-title">${ico("layers")} Salvage partly encrypted files</div><p class="card-sub">Fast ransomware often encrypts only the start of a file, or every few megabytes. DiskWitness maps each 4 KB block, saves the untouched regions and pulls complete files out of VM disks, archives and databases.</p>
      <div class="row"><button class="btn" data-add>${ico("file")} Add files</button><button class="btn" data-addf>${ico("folder")} Add a folder</button><span class="muted small" data-n></span></div>
      <div class="mt">${out.html}</div>
      <div class="row mt"><div class="spacer"></div><button class="btn primary lg" data-start>${ico("play")} Salvage</button></div></div>
    <div data-run class="mt"></div>`;
  const getOut = out.bind(root);
  const n = () => ($("[data-n]", root).textContent = paths.length ? `${num(paths.length)} item(s) selected` : "Nothing selected yet");
  n();
  $("[data-add]", root).onclick = async () => { const f = await dialog.open({ multiple: true, title: "Encrypted files" }); if (f) { paths = [...paths, ...[].concat(f)]; n(); } };
  $("[data-addf]", root).onclick = async () => { const f = await pickFolder("Folder of encrypted files"); if (f) { paths = [...paths, f]; n(); } };
  $("[data-start]", root).onclick = () => runTask(async () => {
    if (!paths.length || !getOut()) return toast("Add files and choose an output folder.", "info");
    const run = $("[data-run]", root);
    run.innerHTML = "";
    const pc = progressCard({ title: "Salvaging", labels: ["File", "Of"] });
    run.appendChild(pc.el);
    progressSink = (p) => p.task === "salvage" && pc.set((p.pos / Math.max(p.total, 1)) * 100, p.message, [num(p.pos + 1), num(p.total)]);
    const expanded = paths; // folders are expanded on the Rust side per file
    try {
      const res = await call("ransom_salvage", { paths: expanded, outDir: getOut() });
      pc.set(100, `Done. Output in ${getOut()}`); pc.done();
      run.insertAdjacentHTML("beforeend", `<div class="table-wrap mt"><table><thead><tr><th>File</th><th>Intact</th><th class="num">Embedded files</th><th class="num">Regions</th></tr></thead><tbody>${res.map((r) => { const pct = r.size ? (r.intact_bytes / r.size) * 100 : 0; return `<tr><td class="primary-cell ellipsis" style="max-width:420px">${esc(basename(r.source))}</td><td><div class="intact"><div class="mini"><i style="width:${pct}%"></i></div><b>${pct.toFixed(0)}%</b></div></td><td class="num">${num(r.carved.length)}</td><td class="num">${num(r.regions.length)}</td></tr>`; }).join("")}</tbody></table></div><div class="row mt"><button class="btn" data-open>${ico("folder")} Open output folder</button></div>`);
      $("[data-open]", run).onclick = () => call("open_path", { path: getOut() });
    } catch { pc.done(); }
  });
}

function ransomKeystream(root) {
  const orig = folderField("Original (unencrypted) file", "From a backup, e-mail or download");
  const encr = folderField("The same file, encrypted", "e.g. invoice.pdf.locked");
  const dir = folderField("Folder of encrypted files to decrypt", "Optional");
  const out = folderField("Save decrypted files to", "Optional");
  root.innerHTML = `
    <div class="card card-pad"><div class="card-title">${ico("key")} Recover a weak key from one known file</div><p class="card-sub">Some ransomware uses a fixed XOR key or reuses the same keystream for every file. With one file you have both before and after, DiskWitness recovers the key and checks every decrypted file is valid. If the strain uses proper per-file keys, this will say so.</p>
      <div class="grid-2">${orig.html}${encr.html}${dir.html}${out.html}</div>
      <div class="row mt"><div class="spacer"></div><button class="btn primary lg" data-go>${ico("bolt")} Analyse</button></div></div>
    <div data-run class="mt"></div>`;
  const go_ = [orig.bind(root, { file: true }), encr.bind(root, { file: true }), dir.bind(root), out.bind(root)];
  $("[data-go]", root).onclick = async () => {
    const [o, e, d, ot] = go_.map((g) => g());
    if (!o || !e) return toast("Choose the original and the encrypted file.", "info");
    const run = $("[data-run]", root);
    run.innerHTML = `<div class="card card-pad row"><div class="spinner"></div> Analysing…</div>`;
    try {
      const r = await call("ransom_keystream", { original: o, encrypted: e, applyDir: d || null, outDir: ot || null });
      const k = r.keystream.kind;
      const msg = k === "not_encrypted" ? ["warn", "These two files are identical", "Pick a different pair: the 'encrypted' file must be the ransomware's copy of the original."]
        : k === "repeating_key" ? ["good", `Weak crypto: a repeating ${r.key_len}-byte key was found`, "This key decrypts every file this ransomware touched."]
        : ["info", "Non-repeating keystream recovered", `It decrypts other files only if the ransomware reused it. ${r.keystream.encrypted_prefix.toLocaleString()} bytes covered.`];
      run.innerHTML = `<div class="callout ${msg[0]}">${ico(msg[0] === "good" ? "check" : msg[0] === "warn" ? "alert" : "info")}<div><b>${msg[1]}.</b> ${msg[2]}</div></div>` +
        (d ? `<div class="grid-4 mt"><div class="stat"><span><i style="background:var(--ok)"></i>Decrypted & verified</span><b>${num(r.verified)}</b></div><div class="stat"><span><i style="background:var(--bad)"></i>Failed verification</span><b>${num(r.failed)}</b></div></div>
          ${r.verified === 0 && r.failed > 0 ? `<div class="callout warn mt">${ico("alert")}<div>No file verified, so this strain most likely uses per-file keys. Use Salvage and deleted-file recovery instead.</div></div>` : ""}` : "");
    } catch { run.innerHTML = ""; }
  };
}

// ============================================================ RECYCLE BIN
PAGES.recycle = {
  title: "Recycle Bin",
  sub: "Lists everything Windows recorded in a drive’s Recycle Bin, with original names, folders and deletion times.",
  render(root) {
    const dir = folderField("Recycle Bin folder", "The $Recycle.Bin folder of a Windows drive", S.sys.os === "windows" ? "C:\\$Recycle.Bin" : "");
    const dest = folderField("Restore to", "Folder on another drive");
    root.innerHTML = `
      <div class="card card-pad"><div class="row" style="align-items:flex-end"><div class="grow">${dir.html}</div><button class="btn primary lg" data-scan>${ico("radar")} Scan</button></div>
      <div class="chips mt" data-quick></div></div>
      <div data-out class="mt"></div>`;
    const getDir = dir.bind(root);
    loadSources().then((l) => {
      $("[data-quick]", root).innerHTML = l.filter((s) => s.mount).map((s) => `<button class="chip" data-q="${esc(s.mount.replace(/([^\\/])$/, "$1/"))}$Recycle.Bin">${ico("trash")} ${esc(s.title)}</button>`).join("");
      $$("[data-q]", root).forEach((c) => (c.onclick = () => ($("input", root).value = c.dataset.q)));
    });
    $("[data-scan]", root).onclick = async () => {
      const out = $("[data-out]", root);
      out.innerHTML = `<div class="card card-pad row"><div class="spinner"></div> Reading Recycle Bin records…</div>`;
      let items;
      try { items = await call("recycle_scan", { dir: getDir() }); } catch { out.innerHTML = ""; return; }
      if (!items.length) { out.innerHTML = `<div class="card"><div class="empty">${ico("trash")}<h3>No deleted items recorded here</h3><div>If the bin was emptied, the files may still be on the disk. Use Deleted files to scan for them.</div><div class="mt"><button class="btn" data-carve>Scan for deleted files ${ico("chev")}</button></div></div></div>`; $("[data-carve]", out).onclick = () => go("carve"); return; }
      const rec = items.filter((i) => i.r_file).length;
      out.innerHTML = `
        <div class="grid-4"><div class="stat"><span>Items recorded</span><b>${num(items.length)}</b></div><div class="stat"><span><i style="background:var(--ok)"></i>Data present</span><b>${num(rec)}</b></div><div class="stat"><span><i style="background:var(--warn)"></i>Name only</span><b>${num(items.length - rec)}</b></div></div>
        <div class="table-wrap mt"><table><thead><tr><th><input type="checkbox" class="cb" data-all checked></th><th>Status</th><th>Original location</th><th class="num">Size</th><th>Deleted</th></tr></thead><tbody>${items.map((it, i) => `<tr><td><input type="checkbox" class="cb" data-i="${i}" ${it.r_file ? "checked" : "disabled"}></td><td>${it.r_file ? '<span class="pill green">Recoverable</span>' : '<span class="pill amber">Name only</span>'}</td><td class="ellipsis" style="max-width:520px" title="${esc(it.original_path)}"><span class="primary-cell">${esc(basename(it.original_path))}</span><div class="muted small ellipsis">${esc(it.original_path)}</div></td><td class="num">${bytes(it.size)}</td><td>${new Date(it.deleted_unix * 1000).toLocaleString()}</td></tr>`).join("")}</tbody></table></div>
        <div class="card card-pad mt"><div class="row" style="align-items:flex-end"><div class="grow">${dest.html}</div><button class="btn primary lg" data-restore>${ico("copy")} Restore selected</button></div>
        <p class="muted small" style="margin:10px 0 0">“Name only” items were emptied from the bin. Their data may still be found with Deleted files.</p></div>`;
      const getDest = dest.bind(out);
      $("[data-all]", out).onchange = (e) => $$("[data-i]:not(:disabled)", out).forEach((x) => (x.checked = e.target.checked));
      $("[data-restore]", out).onclick = async () => {
        const sel = $$("[data-i]:checked", out).map((x) => items[+x.dataset.i].i_file);
        if (!sel.length || !getDest()) return toast("Select items and a destination folder.", "info");
        const n = await call("recycle_restore", { dir: getDir(), dest: getDest(), iFiles: sel });
        toast(`Restored ${num(n)} file(s).`, "ok");
        call("open_path", { path: getDest() });
      };
    };
  },
};

// ============================================================ DRIVES
const FS_COLOR = { Ntfs: "#3b82f6", Fat32: "#34c08a", Fat16: "#2aa57a", Fat12: "#21876a", ExFat: "#f0a83a" };
const TYPE_COLOR = { "EFI System": "#1769d2", "Microsoft Reserved": "#64748b", "Windows Recovery": "#ef5a54", Extended: "#64748b" };
PAGES.drives = {
  title: "Drives & partitions",
  sub: "Partition layout, filesystems and raw sectors of any drive or image. Read-only.",
  render(root) {
    root.innerHTML = `<div class="card card-pad"><div class="card-title">Select a drive</div><p class="card-sub">Physical disks show the full partition table; volumes show one filesystem.</p><div data-src></div></div><div data-out></div>`;
    drivePicker($("[data-src]", root), { onPick: (s) => showDisk($("[data-out]", root), s) });
  },
};
async function showDisk(out, src) {
  out.innerHTML = `<div class="card card-pad mt row"><div class="spinner"></div> Reading ${esc(src.title)}…</div>`;
  let d;
  try { d = await invoke("disk_info", { path: src.path }); }
  catch (e) { out.innerHTML = `<div class="callout bad mt">${ico("alert")}<div><b>Couldn't open ${esc(src.title)}.</b> ${esc(e)}${S.sys.is_admin ? "" : " Raw drive access needs administrator rights."}</div></div>`; return; }
  const parts = d.partitions;
  let segs = "", cursor = 0;
  const minW = 3;
  parts.slice().sort((a, b) => a.offset - b.offset).forEach((p) => {
    if (p.offset > cursor + d.size * 0.01) segs += `<div class="pseg" style="flex:${Math.max((p.offset - cursor) / d.size * 100, minW)};background:transparent;color:var(--muted)" title="Unallocated ${bytes(p.offset - cursor)}"><b>Free</b><span>${bytes(p.offset - cursor)}</span></div>`;
    const fs = p.filesystem?.kind;
    const col = FS_COLOR[fs] || TYPE_COLOR[p.type_name] || "#3b4a63";
    segs += `<div class="pseg" style="flex:${Math.max(p.length / d.size * 100, minW)};background:${col}" title="${esc(p.type_name)} · ${bytes(p.length)}"><b>${esc(p.name || fs || p.type_name)}</b><span>${bytes(p.length)}</span></div>`;
    cursor = p.offset + p.length;
  });
  if (d.size - cursor > d.size * 0.01) segs += `<div class="pseg" style="flex:${Math.max((d.size - cursor) / d.size * 100, minW)};background:transparent;color:var(--muted)"><b>Free</b><span>${bytes(d.size - cursor)}</span></div>`;
  const gpt = d.gpt_primary_ok != null ? `<span class="pill ${d.gpt_primary_ok ? "green" : "red"}">Primary GPT ${d.gpt_primary_ok ? "OK" : "damaged"}</span><span class="pill ${d.gpt_backup_ok ? "green" : "red"}">Backup GPT ${d.gpt_backup_ok ? "OK" : "damaged"}</span>` : "";
  out.innerHTML = `
    <div class="grid-4 mt"><div class="stat"><span>Capacity</span><b>${bytes(d.size)}</b></div><div class="stat"><span>Partition table</span><b>${d.scheme || (d.bare_filesystem ? "None" : "—")}</b></div><div class="stat"><span>Partitions</span><b>${parts.length}</b></div><div class="stat"><span>Sectors</span><b>${num(Math.floor(d.size / 512))}</b></div></div>
    ${d.warnings.map((w) => `<div class="callout warn mt">${ico("alert")}<div>${esc(w)}</div></div>`).join("")}
    ${d.bare_filesystem ? `<div class="callout info mt">${ico("info")}<div>This is a single <b>${esc(d.bare_filesystem.kind)}</b> volume (label/OEM “${esc(d.bare_filesystem.label_or_oem)}”), ${num(d.bare_filesystem.sectors_per_cluster * d.bare_filesystem.bytes_per_sector)}-byte clusters.</div></div>` : ""}
    ${parts.length ? `<div class="card card-pad mt"><div class="row" style="margin-bottom:12px"><div class="card-title grow" style="margin:0">Partition map</div>${gpt}</div><div class="pmap">${segs}</div>
      <div class="legend"><span><i style="background:#3b82f6"></i>NTFS</span><span><i style="background:#34c08a"></i>FAT</span><span><i style="background:#f0a83a"></i>exFAT</span><span><i style="background:#1769d2"></i>EFI</span><span><i style="background:#3b4a63"></i>Other / unknown</span></div></div>
    <div class="table-wrap mt"><table><thead><tr><th>#</th><th>Name / type</th><th>Filesystem</th><th class="num">Start (LBA)</th><th class="num">Size</th><th>Flags</th></tr></thead><tbody>${parts.map((p) => `<tr><td>${p.index}</td><td><span class="primary-cell">${esc(p.name || p.type_name)}</span><div class="muted small">${esc(p.type_name)} · <span class="mono">${esc(p.type_id)}</span></div></td><td>${p.filesystem ? `<span class="pill blue">${esc(p.filesystem.kind)}</span>` : '<span class="muted">—</span>'}</td><td class="num mono">${num(p.start_lba)}</td><td class="num">${bytes(p.length)}</td><td>${p.bootable ? '<span class="pill violet">Boot</span>' : ""}</td></tr>`).join("")}</tbody></table></div>` : ""}
    <div class="section-title"><h2>Sector viewer</h2><div class="row"><button class="btn sm" data-prev>‹ Prev</button><input class="input mono" data-lba style="width:150px;height:30px" value="0"><button class="btn sm" data-next>Next ›</button><button class="btn sm" data-g="0">MBR</button><button class="btn sm" data-g="1">GPT</button>${parts.slice(0, 4).map((p) => `<button class="btn sm" data-g="${p.start_lba}">P${p.index}</button>`).join("")}</div></div>
    <div class="hex" data-hex></div>`;
  const lbaIn = $("[data-lba]", out);
  const load = async () => {
    const lba = Math.max(0, parseInt(lbaIn.value, 10) || 0);
    lbaIn.value = lba;
    let b;
    try { b = await invoke("read_hex", { path: src.path, offset: lba * 512, len: 512 }); } catch (e) { $("[data-hex]", out).textContent = String(e); return; }
    let s = "";
    for (let i = 0; i < b.length; i += 16) {
      const row = b.slice(i, i + 16);
      const hx = row.map((x, j) => { const k = i + j; const cls = x === 0 ? "z" : (k === 510 || k === 511) && b[510] === 0x55 && b[511] === 0xaa ? "s" : ""; return `<span class="${cls}">${x.toString(16).padStart(2, "0")}</span>`; }).join(" ");
      const as = row.map((x) => (x >= 32 && x < 127 ? esc(String.fromCharCode(x)) : "·")).join("");
      s += `<span class="o">${(lba * 512 + i).toString(16).padStart(10, "0")}</span>  ${hx}  <span class="a">${as}</span>\n`;
    }
    $("[data-hex]", out).innerHTML = s || '<span class="muted">End of media</span>';
  };
  $("[data-prev]", out).onclick = () => { lbaIn.value = Math.max(0, +lbaIn.value - 1); load(); };
  $("[data-next]", out).onclick = () => { lbaIn.value = +lbaIn.value + 1; load(); };
  lbaIn.onkeydown = (e) => e.key === "Enter" && load();
  $$("[data-g]", out).forEach((b) => (b.onclick = () => { lbaIn.value = b.dataset.g; load(); }));
  load();
}

// ============================================================ LOST PARTITIONS
function restorePartitions(run, src, found) {
  const box = $("[data-plan]", run), prev = $("[data-prev]", run);
  const ticks = $$("[data-v]", run);
  const chosen = () => ticks.filter((c) => c.checked).map((c) => found[+c.dataset.v].offset);
  const reset = () => { box.innerHTML = ""; prev.disabled = !chosen().length; };
  ticks.forEach((c) => (c.onchange = reset));
  reset();
  prev.onclick = () => runTask(async () => {
    const offsets = chosen();
    let p;
    try { p = await call("partitions_plan", { source: src.path, offsets }); } catch { return; }
    const jf = folderField("Save the undo journal to", "A folder on a different drive");
    box.innerHTML = `<div class="card card-pad mt"><div class="card-title"><span class="step-num">2</span>${esc(p.title)}</div>
      <p class="small" style="margin:8px 0 4px">${esc(p.problem)}</p><p class="small" style="margin:0">${esc(p.fix)}</p>
      ${writesTable(p)}
      <div class="grid-2 mt">${jf.html}<div class="field"><label class="label">&nbsp;</label><label class="row small" style="gap:8px"><input type="checkbox" data-ack> I understand DiskWitness will write to ${esc(src.title)}.</label></div></div>
      <div class="row mt"><div class="muted small grow" data-hint></div><button class="btn primary lg" data-apply disabled>${ico("check")} Put back</button></div></div><div data-res></div>`;
    const getJ = jf.bind(box), btn = $("[data-apply]", box), hint = $("[data-hint]", box), ack = $("[data-ack]", box), card = box.firstElementChild;
    const validate = () => {
      btn.disabled = !getJ() || !ack.checked;
      hint.textContent = !getJ() ? "Choose where to save the undo journal." : !ack.checked ? "Tick the confirmation box." : "Ready. You will be asked to click twice.";
    };
    card.addEventListener("input", validate); card.addEventListener("change", validate);
    validate();
    twoStep(btn, btn.innerHTML, `Click again to write to ${src.title}`, () => runTask(async () => {
      btn.disabled = true;
      const res = $("[data-res]", box);
      res.innerHTML = `<div class="card card-pad mt row"><div class="spinner"></div> Saving journal, writing and verifying…</div>`;
      try {
        const j = await call("partitions_restore", { source: src.path, offsets, journalDir: getJ() });
        res.innerHTML = `<div class="callout good mt">${ico("check")}<div><b>Done and verified.</b> Unplug and reconnect the drive, or restart, so the system reads the new table.<div class="small">Undo journal: <span class="mono">${esc(j)}</span>. To undo, open it on the Repair page.</div></div></div>`;
        prev.disabled = true; ticks.forEach((c) => (c.disabled = true));
      } catch { res.innerHTML = ""; btn.disabled = false; }
    }));
    box.scrollIntoView({ behavior: "smooth", block: "start" });
  });
}
PAGES.lost = {
  title: "Find lost partitions",
  sub: "Searches a whole drive for Windows, Linux and Mac volumes the partition table no longer lists, and puts them back. Undoable.",
  render(root) {
    root.innerHTML = `<div class="card card-pad"><div class="card-title"><span class="step-num">1</span>Choose a physical disk or image</div><p class="card-sub">Scan the whole disk, not a volume: lost partitions are outside any volume.</p><div data-src></div>
      <div class="row mt"><div class="spacer"></div><button class="btn primary lg" data-start disabled>${ico("radar")} Search</button></div></div><div data-run class="mt"></div>`;
    let src = null;
    const start = $("[data-start]", root);
    drivePicker($("[data-src]", root), { kinds: ["disk", "image"], onPick: (s) => { src = s; start.disabled = false; } });
    start.onclick = () => runTask(async () => {
      const run = $("[data-run]", root);
      run.innerHTML = "";
      start.disabled = true;
      const pc = progressCard({ title: `Searching ${src.title}`, labels: ["Scanned"] });
      run.appendChild(pc.el);
      progressSink = (p) => p.task === "partitions" && pc.set((p.pos / p.total) * 100, `${bytes(p.pos)} of ${bytes(p.total)}`, [bytes(p.pos)]);
      try {
        const found = await call("find_partitions", { path: src.path });
        pc.set(100, `Finished. ${found.length} volume(s) found.`); pc.done();
        if (!found.length) {
          run.insertAdjacentHTML("beforeend", `<div class="card mt"><div class="empty">${ico("radar")}<h3>No intact volumes found</h3><div>The start of each volume may be damaged. <a href="#" data-go="repair">Repair</a> can fix boot sectors of partitions still in the table, and Deep scan can still find files.</div></div></div>`);
        } else {
          const lost = found.filter((f) => f.restorable);
          const pill = (f) => f.status === "in_table" ? `<span class="pill green">In the table</span>` : f.status === "covered" ? `<span class="pill">Space reused</span>` : `<span class="pill amber">Lost</span>`;
          run.insertAdjacentHTML("beforeend", `<div class="table-wrap mt"><table><thead><tr><th></th><th>Volume</th><th>Status</th><th class="num">Size</th><th class="num">Starts at (LBA)</th></tr></thead><tbody>${found.map((f, i) => `<tr><td>${f.restorable ? `<input type="checkbox" data-v="${i}" aria-label="Put back ${esc(f.fs)} volume at LBA ${num(f.offset / 512)}" ${f.conflict ? "" : "checked"}>` : ""}</td><td><span class="pill blue">${esc(f.fs)}</span> ${esc(f.label)}${f.note ? `<div class="muted small" style="white-space:normal;margin-top:4px">${esc(f.note)}</div>` : ""}</td><td>${pill(f)}</td><td class="num" style="white-space:nowrap">${bytes(f.len)}</td><td class="num mono">${num(f.offset / 512)}</td></tr>`).join("")}</tbody></table></div>
            ${lost.length ? `<div class="row mt"><div class="muted small grow">Tick the partitions to put back. The next step shows every change before anything is written.</div><button class="btn primary" data-prev>${ico("radar")} Preview changes</button></div><div data-plan></div>`
              : `<div class="callout good mt">${ico("check")}<div><b>No partition can be put back.</b> ${found.every((f) => f.status === "in_table") ? "Every volume found is already in the partition table." : "See the notes above."} If files are missing, try <a href="#" data-go="undelete">Deleted files</a>.</div></div>`}`);
          if (lost.length) restorePartitions(run, src, found);
        }
        $$("[data-go]", run).forEach((a) => (a.onclick = (e) => { e.preventDefault(); go(a.dataset.go); }));
      } catch { pc.done(); }
      start.disabled = false;
    });
  },
};

// ============================================================ RAID
PAGES.raid = {
  title: "Rebuild a RAID array",
  sub: "Puts an array back together from its disks or their images, in memory only. The disks are never written to.",
  render(root) {
    root.innerHTML = `<div class="card card-pad"><div class="card-title"><span class="step-num">1</span>Add every disk of the array you have</div><p class="card-sub">In any order. If a disk is failing, image it first and add the image.</p>
      <div data-src></div><div data-list class="mt"></div>
      <div class="grid-2 mt"><div class="field"><label class="label" for="raid-miss">Disks you don't have</label><select class="input" id="raid-miss"><option value="0">None, all disks are here</option><option value="1">1 missing</option><option value="2">2 missing (RAID 6 only)</option></select></div>
      <div class="field"><label class="label">&nbsp;</label><label class="row small muted" style="gap:6px"><input type="checkbox" data-raw> Ignore settings stored on the disks</label></div></div>
      <div class="row mt"><div class="muted small grow">Linux and most NAS arrays store their settings. For others, DiskWitness tries every order, up to 7 disks.</div><button class="btn primary lg" data-start disabled>${ico("radar")} Work out the array</button></div></div><div data-run class="mt"></div>`;
    const disks = [];
    const start = $("[data-start]", root);
    const list = () => {
      start.disabled = disks.length < 1;
      $("[data-list]", root).innerHTML = disks.map((d, i) => `<div class="row" style="margin-top:6px">${ico(sourceIcon(d))}<div class="grow ellipsis" title="${esc(d.path)}">${esc(d.title)} <span class="muted small">${esc(d.path)}</span></div><button class="btn sm" data-rm="${i}" aria-label="Remove ${esc(d.title)}">Remove</button></div>`).join("");
      $$("[data-rm]", root).forEach((b) => (b.onclick = () => { disks.splice(+b.dataset.rm, 1); list(); }));
    };
    drivePicker($("[data-src]", root), { kinds: ["disk", "image"], preselect: false, onPick: (s) => { if (!disks.some((d) => d.path === s.path)) disks.push(s); list(); } });
    start.onclick = () => runTask(async () => {
      const run = $("[data-run]", root);
      run.innerHTML = "";
      start.disabled = true;
      const pc = progressCard({ title: "Working out how the disks fit together", labels: ["Combinations tried"] });
      run.appendChild(pc.el);
      progressSink = (p) => p.task === "raid" && pc.set((p.pos / p.total) * 100, "Trying disk orders and layouts…", [`${num(p.pos)} / ${num(p.total)}`]);
      let r;
      try { r = await call("raid_find", { paths: disks.map((d) => d.path), missing: +$("#raid-miss", root).value, fromData: $("[data-raw]", root).checked }); } catch { r = null; }
      progressSink = null;
      pc.el.remove();
      start.disabled = false;
      if (!r) return;
      run.innerHTML = r.problems.map((p) => `<div class="callout warn">${ico("alert")}<div>${esc(p)}</div></div>`).join("")
        + (!r.options.length ? `<div class="card mt"><div class="empty">${ico("layers")}<h3>No array found</h3><div>Check that every disk is added and the number of missing disks is right. ${r.stored ? "You can also ignore the stored settings." : "This works best with Windows and Linux filesystems."}</div></div></div>`
          : `${r.stored ? "" : `<div class="callout ${r.options.length > 1 ? "warn" : "good"}">${ico(r.options.length > 1 ? "alert" : "check")}<div>${r.options.length > 1 ? `<b>${r.options.length} arrangements fit equally well.</b> Save one, look at the files, and try the next if they don't open.` : "<b>One arrangement fits the data.</b> Open a few recovered files to confirm it before relying on it."}</div></div>`}
          ${r.options.slice(0, 12).map((o, i) => `<div class="card card-pad mt"><div class="row"><div class="grow"><div class="card-title">${esc(o.title)}</div><p class="card-sub">${[bytes(o.size), o.level, o.config.chunk && o.config.level !== "1" ? `${o.config.chunk / 1024} KiB chunks` : "", o.layout].filter(Boolean).map(esc).join(" · ")}</p></div><button class="btn primary" data-use="${i}">${ico("check")} Save and use</button></div>
            ${o.config.members.map((m, k) => `<div class="small">Disk ${k + 1}: ${m ? esc(m.path) : '<span class="pill amber">missing, rebuilt from the others</span>'}</div>`).join("")}
            ${o.notes.map((n) => `<div class="muted small">${esc(n)}</div>`).join("")}</div>`).join("")}`);
      $$("[data-use]", run).forEach((b) => (b.onclick = async () => {
        const o = r.options[+b.dataset.use];
        const f = await dialog.save({ title: "Save array description", defaultPath: "array.dwraid", filters: [{ name: "DiskWitness array", extensions: ["dwraid"] }] });
        if (!f) return;
        try { await call("raid_save", { config: o.config, out: f }); } catch { return; }
        const src = { path: f, kind: "image", title: basename(f), detail: o.title, size: o.size };
        S.extraSources = [src, ...S.extraSources.filter((x) => x.path !== f)];
        S.selected = src;
        toast("Array saved. It is now listed with your drives on every page.", "ok");
        go("undelete");
      }));
    });
  },
};

// ============================================================ BITLOCKER
PAGES.bitlocker = {
  title: "Open a locked drive",
  sub: "Unlocks a BitLocker (Windows), LUKS (Linux) or FileVault (Mac) drive with your own password, recovery key or key file, so the other tools can read it. Nothing is written to the drive. The built-in drive of a Mac with a T2 or Apple chip can only be opened on that Mac.",
  render(root) {
    root.innerHTML = `<div class="card card-pad"><div class="card-title"><span class="step-num">1</span>Choose the locked drive or image</div><p class="card-sub">Pick the whole disk, not a drive letter.</p><div data-src></div></div><div data-run class="mt"></div>`;
    const run = $("[data-run]", root);
    drivePicker($("[data-src]", root), { kinds: ["disk", "image"], onPick: show });
    async function show(src) {
      run.innerHTML = "";
      let v;
      try { v = await call("bitlocker_find", { path: src.path }); } catch { return; }
      if (!v.length) { run.innerHTML = `<div class="card"><div class="empty">${ico("lock")}<h3>No BitLocker, LUKS or FileVault volume here</h3><div>If you expected one, its header may be damaged.</div></div></div>`; return; }
      const names = { suspended: "Protection is suspended, no key needed", tpm: "TPM chip (needs the original computer)", tpm_pin: "TPM chip and PIN (needs the original computer)", key_file: "Key file (.BEK)", recovery_key: v.some((x) => x.kind === "FileVault") ? "Recovery key" : "48-digit recovery key", password: "Password", passphrase: "Passphrase or key file", other: "Another method" };
      run.innerHTML = `${v.map((x) => `<div class="card card-pad mt"><div class="card-title">${esc(x.label || x.kind + " volume")}</div><p class="card-sub">${[bytes(x.length), x.method].filter(Boolean).map(esc).join(" · ")}</p>
          ${x.error ? `<div class="callout bad">${ico("alert")}<div>${esc(x.error)}</div></div>` : x.protectors.map((p) => `<span class="pill">${esc(names[p] || p)}</span> `).join("")}
          ${x.recovery_ids.map((id) => `<div class="small" style="margin-top:8px">Recovery key ID: <span class="mono" style="overflow-wrap:anywhere">${esc(id)}</span></div>`).join("")}</div>`).join("")}
        <div class="card card-pad mt"><div class="card-title"><span class="step-num">2</span>Unlock</div><p class="card-sub">Your key stays in this computer's memory until you lock the drive or close DiskWitness. Windows recovery keys are often saved at account.microsoft.com/devices/recoverykey.</p>
          <div class="field"><label class="label" for="bl-key">Password, passphrase or recovery key</label><input class="input" id="bl-key" type="password" autocomplete="off" spellcheck="false"></div>
          <div class="row mt"><label class="row small muted" style="gap:6px"><input type="checkbox" data-see> Show</label><button class="btn" data-file>${ico("key")} Use a key file…</button><button class="btn" data-lock>Lock again</button><div class="grow"></div><button class="btn primary" data-go>${ico("lock")} Unlock</button></div><div data-res class="mt"></div></div>`;
      const key = $("#bl-key", run), res = $("[data-res]", run), btn = $("[data-go]", run);
      $("[data-see]", run).onchange = (e) => (key.type = e.target.checked ? "text" : "password");
      const unlock = (keyFile) => runTask(async () => {
        btn.disabled = true;
        res.innerHTML = `<div class="muted small">Checking the key. This takes a few seconds on purpose.</div>`;
        let r;
        try { r = await call("bitlocker_unlock", { path: src.path, secret: keyFile ? "" : key.value, keyFile }); } catch { r = []; }
        btn.disabled = false;
        const ok = r.filter((x) => !x.error);
        if (ok.length) key.value = "";
        res.innerHTML = r.filter((x) => x.error).map((x) => `<div class="callout ${ok.length ? "warn" : "bad"}">${ico("alert")}<div>${esc(x.error)}</div></div>`).join("")
          + (ok.length ? `<div class="callout good">${ico("check")}<div><b>Unlocked.</b> Every page now reads this drive decrypted. <a href="#" data-next>Find deleted files</a>. Repair still works on the locked drive itself.</div></div>` : "");
        const n = $("[data-next]", res); if (n) n.onclick = (e) => { e.preventDefault(); S.selected = src; go("undelete"); };
      });
      btn.onclick = () => unlock(null);
      key.onkeydown = (e) => { if (e.key === "Enter") unlock(null); };
      $("[data-file]", run).onclick = async () => { const f = await pickFile("Key file", [{ name: "All files", extensions: ["*"] }]); if (f) unlock(f); };
      $("[data-lock]", run).onclick = async () => { const n = await call("bitlocker_lock", { path: src.path }); res.innerHTML = ""; toast(n ? "Locked. The key is forgotten." : "This drive was not unlocked.", n ? "ok" : "info"); };
    }
  },
};

// ============================================================ IMAGING
const EWF_FIELDS = [["case_number", "Case number"], ["evidence_number", "Evidence number"], ["examiner", "Examiner"], ["description", "Description"], ["notes", "Notes"]];

PAGES.image = {
  title: "Disk imaging",
  sub: "Copy a failing drive to an image file once, skipping unreadable sectors, then recover from the copy.",
  render(root) {
    const dest = folderField("Save image as", "E:\\case\\disk.img");
    root.innerHTML = `
      <div class="callout warn">${ico("alert")}<div><b>Signs a drive is failing:</b> clicking, very slow reads, files that won't open. Image it before anything else: every extra read can make it worse.</div></div>
      <div class="card card-pad mt"><div class="card-title"><span class="step-num">1</span>Drive to copy</div><p class="card-sub">Choose the whole physical disk where possible.</p><div data-src></div></div>
      <div class="card card-pad"><div class="card-title"><span class="step-num">2</span>Destination</div>
        <div class="field"><span class="label">Kind of image</span><div class="segmented" data-kind><button class="on" data-v="raw">Plain copy</button><button data-v="e01">Evidence image (.E01)</button></div></div>
        <p class="card-sub mt" data-about></p>${dest.html}
        <div data-e01 class="mt" hidden><div class="grid-2">${EWF_FIELDS.map(([k, l]) => `<div class="field"><label class="label" for="ewf-${k}">${l}</label><input class="input" id="ewf-${k}" data-ewf="${k}" placeholder="Optional"></div>`).join("")}</div></div>
        <div data-real></div>
        <div class="row mt"><div class="muted small grow" data-resume></div><button class="btn primary lg" data-start disabled>${ico("copy")} Start imaging</button></div></div>
      <div data-run class="mt"></div>`;
    let src = null, e01 = false;
    const pickDest = dest.bind(root, { save: true });
    const getDest = () => {
      const d = pickDest();
      return !d || !e01 || /\.e01$/i.test(d) ? d : d.replace(/\.(img|dd|raw|bin)$/i, "") + ".E01";
    };
    const kind = (v) => {
      e01 = v === "e01";
      $$("[data-kind] button", root).forEach((b) => b.classList.toggle("on", b.dataset.v === v));
      $("[data-e01]", root).hidden = !e01;
      $("[data-about]", root).textContent = e01
        ? "Compressed, split into files of at most 1.5 GB, with case details and hashes inside. EnCase, FTK, X-Ways and Autopsy open it. It is read back and checked when done, so it takes longer."
        : "Needs free space equal to the drive's full size, on a different, healthy drive.";
      $("[data-resume]", root).textContent = e01
        ? "An evidence image cannot be resumed: if you stop, start again. For a failing drive, make a plain copy."
        : "Imaging can be stopped and resumed: progress is saved alongside the image.";
    };
    $$("[data-kind] button", root).forEach((b) => (b.onclick = () => kind(b.dataset.v)));
    kind("raw");
    call("case_current").then((c) => {
      if (!c) return;
      $("#ewf-case_number", root).value = c.details.number;
      $("#ewf-examiner", root).value = c.details.examiner;
    }).catch(() => {});
    const start = $("[data-start]", root);
    const v = () => (start.disabled = !src || !getDest());
    drivePicker($("[data-src]", root), { kinds: ["disk", "volume"], allowImage: false, onPick: (s) => {
      src = s; v();
      const real = S.realSize?.path === s.path ? S.realSize.size : 0;
      $("[data-real]", root).innerHTML = real ? `<div class="callout info mt">${ico("info")}<div>This drive claims more space than it has. Only the real part, ${bytes(real)}, will be copied.</div></div>` : "";
    } });
    root.addEventListener("input", v);
    start.onclick = () => runTask(async () => {
      const run = $("[data-run]", root);
      run.innerHTML = "";
      start.disabled = true;
      const pc = progressCard({ title: `Imaging ${src.title}`, labels: ["Copied", "Unreadable", "Speed", "Time left"] });
      run.appendChild(pc.el);
      const t0 = performance.now();
      progressSink = (p) => {
        if (p.task !== "image") return;
        if (p.message === "check") return pc.set((p.pos / p.total) * 100, `Reading the image back to check it: ${bytes(p.pos)} of ${bytes(p.total)}`);
        const rate = p.pos / Math.max((performance.now() - t0) / 1000, 0.001);
        pc.set((p.pos / p.total) * 100, `${bytes(p.pos)} of ${bytes(p.total)}`, [bytes(p.pos), bytes(p.found), `${bytes(rate)}/s`, dur((p.total - p.pos) / rate)]);
      };
      try {
        const m = await call("start_image", { source: src.path, dest: getDest(), limit: S.realSize?.path === src.path ? S.realSize.size : null, e01: e01 ? Object.fromEntries($$("[data-ewf]", root).map((i) => [i.dataset.ewf, i.value.trim()])) : null });
        if (e01 && !m.e01) { pc.set(0, "Stopped. The unfinished files were removed."); pc.done(); start.disabled = false; return; }
        const bad = m.bad.reduce((a, r) => a + r[1], 0);
        const complete = m.next_offset >= m.size;
        pc.set((m.next_offset / m.size) * 100, complete ? "Image complete." : "Stopped. Start again with the same destination to resume.", [bytes(m.good_bytes), bytes(bad)]);
        pc.done();
        run.insertAdjacentHTML("beforeend", `<div class="callout ${bad ? "warn" : "good"} mt">${ico(bad ? "alert" : "check")}<div>${bad ? `<b>${num(m.bad.length)} unreadable region(s), ${bytes(bad)} in total</b>, were filled with zeros and are listed in the ${m.e01 ? "image" : "map file"}.` : "<b>Every sector was read successfully.</b>"} ${m.e01 ? `The image (${num(m.e01.files.length)} file(s)) was read back and matches.<br><span class="mono small">MD5 ${esc(m.e01.md5)}<br>SHA-1 ${esc(m.e01.sha1)}</span><br>` : ""}You can now scan the image under Deleted files: choose “Open a disk image…”.</div></div>`);
        S.extraSources = [{ path: getDest(), kind: "image", title: basename(getDest()), detail: "Disk image file", size: m.size }, ...S.extraSources];
      } catch { pc.done(); }
      start.disabled = false;
    });
  },
};

// ============================================================ CHANGE PARTITIONS
PAGES.change = {
  title: "Change partitions",
  sub: "Resize or move a partition, or convert the drive between MBR and GPT. You see every step first, and an undo journal is saved on another drive.",
  render(root) {
    const jf = folderField("Save the undo journal to", "A folder on a different drive");
    root.innerHTML = `
      <div class="callout warn">${ico("alert")}<div><b>Not for a drive you still want to recover files from.</b> Recover them first: moving a partition overwrites deleted files for good. Have a backup of files you cannot lose.</div></div>
      <div class="card card-pad mt"><div class="card-title"><span class="step-num">1</span>Choose the drive</div><p class="card-sub">A whole drive or an image. The drive that Windows or Linux is running from is in use and cannot be changed here. On a Mac, only images.</p><div data-src></div></div>
      <div data-out></div>
      <div class="section-title"><h2>Finish or undo a change</h2></div>
      <div class="card card-pad"><p class="card-sub" style="margin-top:0">If the power failed or DiskWitness was closed during a change, open its journal to finish it or put everything back. Undo is refused when the partition was used since, because it would lose data.</p>
        <div class="row"><button class="btn" data-pickj>${ico("file")} Open a journal…</button><div class="grow small" data-jinfo></div><button class="btn primary hidden" data-resume>${ico("check")} Finish it</button><button class="btn hidden" data-undo>${ico("history")} Undo it</button></div><div data-jres></div></div>`;
    const MIB = 1048576, out = $("[data-out]", root);
    let src = null, seen = 0;
    const work = async (box, title, cmd, args) => {
      const pc = progressCard({ title, labels: ["Copied", "Total", "Time"] });
      $("[data-stop]", pc.el).remove();
      box.innerHTML = `<div class="callout warn mt">${ico("alert")}<div><b>Keep the drive connected and the computer on.</b> Do not close DiskWitness.</div></div>`;
      box.appendChild(pc.el);
      const t0 = performance.now();
      progressSink = (p) => { if (p.task === "change") pc.set(p.total ? p.pos / p.total * 100 : 0, p.message, [bytes(p.pos), bytes(p.total), dur((performance.now() - t0) / 1000)]); };
      try {
        const r = await call(cmd, args);
        box.innerHTML = `<div class="callout good mt">${ico("check")}<div><b>Done and checked.</b>${r.restart ? " The system still uses the old partition table: reconnect the drive or restart the computer before you use it." : ""}<div class="small">Undo journal: <span class="mono">${esc(r.journal)}</span></div></div></div>`;
        return true;
      } catch (e) { box.innerHTML = `<div class="callout bad mt">${ico("alert")}<div><b>Not finished.</b> ${esc(e)}</div></div>`; return false; }
    };
    async function show(s) {
      src = s; const mine = ++seen;
      out.innerHTML = `<div class="card card-pad mt row"><div class="spinner"></div> Reading ${esc(s.title)}…</div>`;
      let d;
      try { d = await call("disk_info", { path: s.path }); } catch { if (mine === seen) out.innerHTML = ""; return; }
      if (mine !== seen || !root.isConnected) return;
      const parts = d.partitions.slice().sort((a, b) => a.offset - b.offset);
      if (!parts.length) { out.innerHTML = `<div class="callout info mt">${ico("info")}<div><b>There are no partitions to change on ${esc(s.title)}.</b></div></div>`; return; }
      const to = d.scheme === "GPT" ? "mbr" : "gpt";
      out.innerHTML = `<div class="card card-pad mt"><div class="card-title"><span class="step-num">2</span>What to change</div>
          <div class="grid-2"><div class="field"><label class="label" for="ch-kind">Change</label><select class="input" id="ch-kind"><option value="resize">Resize a partition</option><option value="move">Move a partition</option><option value="${to}">Convert the drive to ${to.toUpperCase()}</option></select></div>
          <div class="field" data-forpart><label class="label" for="ch-part">Partition</label><select class="input" id="ch-part">${parts.map((p) => `<option value="${p.index}">${p.index} · ${esc(p.name || p.filesystem?.kind || p.type_name)} · ${bytes(p.length)}</option>`).join("")}</select></div></div>
          <div class="grid-2 mt" data-forpart><div class="field"><label class="label" for="ch-to" data-tolabel></label><select class="input" id="ch-to"></select></div>
          <div class="field hidden" data-own><label class="label" for="ch-own" data-ownlabel></label><input class="input" id="ch-own" placeholder="For example 40 GB"></div></div>
          <p class="muted small mt" data-help></p>
          <div class="row mt"><div class="grow"></div><button class="btn primary" data-preview>${ico("search")} Show what would happen</button></div></div><div data-plan></div>`;
      const kind = $("#ch-kind", out), part = $("#ch-part", out), where = $("#ch-to", out), own = $("#ch-own", out), plan = $("[data-plan]", out);
      const targets = () => {
        const k = kind.value, inPart = k === "resize" || k === "move";
        $$("[data-forpart]", out).forEach((e) => e.classList.toggle("hidden", !inPart));
        $("[data-help]", out).textContent = k === "resize" ? "This moves the end of the partition only. The volume inside keeps its size: afterwards, use Extend Volume in Windows Disk Management or resize2fs on Linux to fill the new space. To make a partition smaller, shrink the volume there first."
          : k === "move" ? "Everything in the partition is copied to its new place and checked. This can take hours." : "Only the partition table changes; files stay where they are. A computer may no longer start from this drive.";
        if (!inPart) return;
        const p = parts.find((x) => x.index === +part.value), i = parts.indexOf(p);
        const from = i ? parts[i - 1].offset + parts[i - 1].length : 0, end = i + 1 < parts.length ? parts[i + 1].offset : d.size - MIB;
        const left = Math.ceil(Math.max(from, MIB) / MIB) * MIB, right = Math.floor((end - p.length) / MIB) * MIB;
        const opts = k === "resize" ? [["max", "Take all free space after it"], ["min", "As small as its volume allows"]]
          : [left < p.offset && [left, `To the start of the free space before it (at ${bytes(left)})`], right > p.offset && [right, `To the end of the free space after it (at ${bytes(right)})`]].filter(Boolean);
        $("[data-tolabel]", out).textContent = k === "resize" ? "New size" : "New place";
        $("[data-ownlabel]", out).textContent = k === "resize" ? "Size" : "Distance from the start of the drive";
        where.innerHTML = [...opts, ["own", k === "resize" ? "Another size…" : "Another place…"]].map(([v, t]) => `<option value="${v}">${esc(t)}</option>`).join("");
        ownField();
      };
      const ownField = () => $("[data-own]", out).classList.toggle("hidden", where.value !== "own");
      kind.onchange = part.onchange = targets; where.onchange = ownField; targets();
      // A preview only counts for what is chosen now.
      out.oninput = (e) => { if (!plan.contains(e.target)) plan.innerHTML = ""; };
      $("[data-preview]", out).onclick = () => runTask(async () => {
        plan.innerHTML = `<div class="card card-pad mt row"><div class="spinner"></div> Checking the partitions… (nothing is written)</div>`;
        let v;
        try { v = await call("change_preview", { source: s.path, kind: kind.value, partition: +part.value || 0, value: where.value === "own" ? own.value : where.value }); }
        catch (e) { plan.innerHTML = `<div class="callout bad mt">${ico("alert")}<div><b>This cannot be done.</b> ${esc(e)}</div></div>`; return; }
        plan.innerHTML = `<div class="card card-pad mt"><div class="card-title"><span class="step-num">3</span>${esc(v.title)}</div><p class="card-sub">Nothing has been written yet.</p>
          <ol class="small">${v.steps.map((x) => `<li>${esc(x)}</li>`).join("")}</ol>${v.warnings.map((w) => `<div class="callout warn mt">${ico("alert")}<div>${esc(w)}</div></div>`).join("")}
          <div class="mt">${jf.html}</div><label class="row small mt" style="gap:8px"><input type="checkbox" data-ack> I have a backup, and I understand DiskWitness will write to ${esc(s.title)}.</label>
          <div class="row mt"><div class="grow"></div><button class="btn primary lg" data-apply disabled>${ico("check")} Make this change</button></div></div><div data-res></div>`;
        const getJ = jf.bind(plan), apply = $("[data-apply]", plan), ack = $("[data-ack]", plan);
        plan.oninput = () => { apply.disabled = !ack.checked || !getJ(); };
        twoStep(apply, apply.innerHTML, `Click again to write to ${s.title}`, () => runTask(async () => {
          apply.disabled = true; ack.checked = false;
          await work($("[data-res]", plan), v.title, "change_apply", { source: s.path, journalDir: getJ() });
        }));
      });
    }
    drivePicker($("[data-src]", root), { kinds: ["disk", "image"], preselect: false, onPick: show });
    let jpath = null;
    const resume = $("[data-resume]", root), undo = $("[data-undo]", root), jres = $("[data-jres]", root);
    $("[data-pickj]", root).onclick = async () => {
      const p = await pickFile("Open a journal", [{ name: "DiskWitness journal", extensions: ["journal"] }, { name: "All files", extensions: ["*"] }]);
      if (!p) return;
      jpath = null; [resume, undo].forEach((b) => b.classList.add("hidden")); jres.innerHTML = "";
      let j; try { j = await call("repair_journal", { path: p }); } catch { $("[data-jinfo]", root).textContent = ""; return; }
      const info = $("[data-jinfo]", root);
      if (!j.change) { info.innerHTML = `This is the journal of a repair. Undo it on the <a href="#" data-rep>Repair</a> page.`; $("[data-rep]", info).onclick = (e) => { e.preventDefault(); go("repair"); }; return; }
      jpath = p;
      info.innerHTML = `<b>${esc(j.title)}</b> on <span class="mono">${esc(j.target)}</span> · ${new Date(j.created_unix * 1000).toLocaleString()} · <span class="pill ${j.state === "complete" ? "green" : j.state === "interrupted" ? "red" : ""}">${esc(j.state)}</span>`;
      resume.classList.toggle("hidden", j.state !== "interrupted"); undo.classList.toggle("hidden", j.state === "undone");
    };
    const cont = (b, u) => twoStep(b, b.innerHTML, "Click again to write to the drive", () => runTask(async () => {
      [resume, undo].forEach((x) => (x.disabled = true));
      const ok = await work(jres, u ? "Putting everything back" : "Finishing the change", "change_continue", { path: jpath, undo: u });
      [resume, undo].forEach((x) => { x.disabled = false; if (ok) x.classList.add("hidden"); });
    }));
    cont(resume, false); cont(undo, true);
  },
};

// ============================================================ BACKUP TAPES
PAGES.tape = {
  title: "Backup tapes",
  sub: "See what is on a backup tape or tape image and copy the files to a folder. Reads tar, LTFS, NTBackup and Backup Exec. The tape is only read.",
  render(root) {
    const dest = folderField("Copy the files to", "E:\\Recovered");
    root.innerHTML = `
      <div class="card card-pad"><div class="card-title"><span class="step-num">1</span>Tape</div>
        <p class="card-sub">Put the tape in the drive with its write-protect tab closed, or open an image (.tap, .bkf, .tar). If a backup fills several tapes, open all their images in order.</p>
        <div class="drives" data-list></div></div>
      <div class="card card-pad"><div class="card-title"><span class="step-num">2</span>What to read</div>
        <div class="field"><label class="label" for="tape-filter">Only names containing</label><input class="input" id="tape-filter" placeholder="Leave empty for everything"></div>
        <label class="row mt small"><input type="checkbox" data-older> LTFS: also files that were deleted or replaced later</label>
        <div class="mt">${dest.html}</div>
        <div class="row mt"><div class="muted small grow">A tape has to be read from start to end, so a full one can take hours, even just to list it.</div>
          <button class="btn lg" data-look disabled>List the files</button><button class="btn primary lg" data-copy disabled>${ico("copy")} Copy to the folder</button></div></div>
      <div data-run class="mt"></div>`;
    let drives = [], images = [], picked = "";
    const getDest = dest.bind(root), look = $("[data-look]", root), copy = $("[data-copy]", root);
    const sources = () => (picked === "images" ? images : picked ? [picked] : []);
    const ready = () => { look.disabled = S.busy || !sources().length; copy.disabled = look.disabled || !getDest(); };
    const list = () => {
      $("[data-list]", root).innerHTML = drives.map((d, i) => `<button class="drive ${picked === d ? "on" : ""}" data-d="${i}"><div class="dicon">${ico("disk")}</div><div class="grow"><div class="t">Tape drive ${i + 1}</div><div class="d">${esc(d)}</div></div></button>`).join("")
        + (images.length ? `<button class="drive ${picked === "images" ? "on" : ""}" data-im><div class="dicon">${ico("image")}</div><div class="grow"><div class="t ellipsis">${images.map((f) => esc(basename(f))).join(", ")}</div><div class="d">${images.length > 1 ? `${images.length} tapes of one set` : "Tape image"}</div></div></button>` : "")
        + `<button class="drive add" data-add>${ico("image")} Open tape image…</button>`;
      $$("[data-d]", root).forEach((b) => (b.onclick = () => { picked = drives[+b.dataset.d]; list(); }));
      const im = $("[data-im]", root); if (im) im.onclick = () => { picked = "images"; list(); };
      $("[data-add]", root).onclick = async () => {
        const f = await dialog.open({ title: "Open tape image", multiple: true, filters: [{ name: "Tape images", extensions: ["tap", "bkf", "tar", "bak", "img", "raw"] }, { name: "All files", extensions: ["*"] }] });
        if (!f || !f.length) return;
        images = Array.isArray(f) ? [...f].sort((a, b) => a.localeCompare(b, undefined, { numeric: true })) : [f];
        picked = "images"; list();
      };
      ready();
    };
    const go = (out) => runTask(async () => {
      ready();
      const run = $("[data-run]", root);
      run.innerHTML = "";
      const pc = progressCard({ title: out ? "Copying files from the tape" : "Reading the tape", determinate: false, labels: ["Files", "Size", "Time"] });
      run.appendChild(pc.el);
      const t0 = performance.now();
      progressSink = (p) => { if (p.task === "tape") pc.set(null, p.message, [num(p.found), bytes(p.pos), dur((performance.now() - t0) / 1000)]); };
      let r;
      try { r = await call("tape_read", { sources: sources(), out, filter: $("#tape-filter", root).value, older: $("[data-older]", root).checked }); } catch { pc.el.remove(); return; }
      pc.el.remove();
      const bad = r.error || r.problems, end = r.stopped ? "Stopped. This is what was read until then." : r.error ? `Reading ended early: ${r.error}` : "";
      run.innerHTML = `<div class="callout ${bad ? "warn" : r.files ? "good" : "info"}">${ico(bad ? "alert" : r.files ? "check" : "info")}<div><b>${r.files ? `${num(r.files)} file(s), ${bytes(r.bytes)}` : "No files were found."}</b>${out && r.files ? ` · ${num(r.saved)} copied` : ""}${r.problems ? ` · ${num(r.problems)} with problems` : ""}${end ? `<br>${esc(end)}` : ""}${r.notes.length ? `<details class="mt small"><summary>${num(r.notes.length)} note(s) about this tape</summary>${r.notes.map(esc).join("<br>")}</details>` : ""}</div>${out && r.saved ? `<button class="btn sm" data-open>${ico("folder")} Open folder</button>` : ""}</div>
        ${r.items.length ? `<div class="card mt" style="overflow:auto;max-height:480px"><table><thead><tr><th>Name</th><th>Size</th><th>Changed</th><th></th></tr></thead><tbody>${r.items.slice(0, 2000).map((i) => `<tr><td class="mono small">${esc(i.path)}${i.link ? ` → ${esc(i.link)}` : ""}</td><td>${i.kind === "file" ? bytes(i.size) : i.kind === "other" ? "device" : "link"}</td><td>${i.modified ? utc(i.modified).slice(0, 16) : ""}</td><td>${i.older != null ? '<span class="pill amber">deleted or older</span> ' : ""}${i.problem ? `<span class="pill red">${esc(i.problem)}</span>` : ""}</td></tr>`).join("")}</tbody></table></div>${r.files > 2000 ? '<p class="muted small mt">The first 2,000 are shown. Use the name filter to see others.</p>' : ""}` : ""}`;
      const o = $("[data-open]", run); if (o) o.onclick = () => call("open_path", { path: out });
    }).finally(ready);
    look.onclick = () => go(null);
    copy.onclick = () => go(getDest());
    root.addEventListener("input", ready);
    list();
    call("tape_drives").then((d) => { if (!root.isConnected) return; drives = d; if (!picked && d.length) picked = d[0]; list(); }).catch(() => {});
  },
};

// ============================================================ VIRTUAL MACHINES
PAGES.vm = {
  title: "Drive to virtual machine",
  sub: "Copy a drive or partition to a virtual disk, then start it in VMware, VirtualBox or Hyper-V. The original is only read.",
  render(root) {
    const dest = folderField("Save the virtual disk as", "E:\\VMs\\old-pc.vmdk");
    root.innerHTML = `
      <div class="card card-pad"><div class="card-title"><span class="step-num">1</span>Drive to copy</div><p class="card-sub">Choose the whole disk if the virtual machine must start from it. A single partition becomes a data disk.</p><div data-src></div></div>
      <div class="card card-pad"><div class="card-title"><span class="step-num">2</span>Program and destination</div>
        <div class="grid-3" data-apps><div class="skeleton"></div><div class="skeleton"></div><div class="skeleton"></div></div>
        <div class="field mt"><label class="label" for="vm-format">Kind of file</label><select class="input" id="vm-format"></select></div>
        ${dest.html}
        <label class="row mt small"><input type="checkbox" data-verify checked> Read the finished file back and compare it (takes longer)</label>
        <label class="row mt small"><input type="checkbox" data-decrypted> Copy volumes I unlocked under Locked drives without their encryption</label>
        <div data-check></div>
        <div class="row mt"><div class="muted small grow">Empty parts of the drive take no space. Save it on a different drive.</div><button class="btn primary lg" data-start disabled>${ico("copy")} Make virtual disk</button></div></div>
      <div data-run class="mt"></div>
      <div class="card card-pad" data-attach></div>`;
    const NAMES = { vmdk: "VMDK (VMware, VirtualBox)", vdi: "VDI (VirtualBox)", vhdx: "VHDX (Hyper-V)", vhd: "VHD (older Hyper-V, VirtualBox)" };
    let src = null, apps = [], app = null, disk = "";
    const getDest = dest.bind(root, { save: true, name: "disk.vmdk" });
    const field = $(".input-group .input", root), format = $("#vm-format", root), start = $("[data-start]", root);
    // The file name must end in the kind of file.
    const out = () => { const d = getDest(); return !d || d.toLowerCase().endsWith("." + format.value) ? d : d.replace(/\.(vmdk|vdi|vhdx?|img)$/i, "") + "." + format.value; };
    const copy = (anyway = false) => ({ source: src.path, out: out(), format: format.value, verify: $("[data-verify]", root).checked, decrypted: $("[data-decrypted]", root).checked, anyway });
    const ready = () => { start.disabled = S.busy || !src || !app || !getDest(); };

    function pickApp(a) {
      app = a;
      $$("[data-app]", root).forEach((b) => b.classList.toggle("on", b.dataset.app === a.app));
      format.innerHTML = a.formats.map((f) => `<option value="${f}">${NAMES[f]}</option>`).join("");
      if (field.value) field.value = out();
      attachCard(); ready();
    }
    async function loadApps() {
      apps = await call("vm_apps").catch(() => []);
      if (!root.isConnected) return;
      $("[data-apps]", root).innerHTML = apps.map((a) => `<button class="drive" data-app="${a.app}"><div class="dicon">${ico("layers")}</div><div class="grow"><div class="t">${esc(a.name)}</div><div class="d">${a.error ? "Found, but its machines could not be listed" : a.tool ? `${num(a.machines.length)} virtual machine(s)` : "Not found here; you can still make the file"}</div></div></button>`).join("");
      $$("[data-app]", root).forEach((b) => (b.onclick = () => pickApp(apps.find((a) => a.app === b.dataset.app))));
      const first = apps.find((a) => a.app === app?.app) || apps.find((a) => a.tool) || apps[0];
      if (first) pickApp(first);
    }

    function attachCard(after = "") {
      const el = $("[data-attach]", root);
      const list = app?.machines || [];
      el.innerHTML = `<div class="card-title"><span class="step-num">3</span>Attach it to a virtual machine</div>
        ${after}
        ${!app?.tool ? `<p class="card-sub">${esc(app?.name || "The program")} was not found on this computer. Copy the file to the computer that has it, or install it and press Refresh.</p><button class="btn sm" data-again>${ico("refresh")} Refresh</button>` : `
        <p class="card-sub">DiskWitness never starts or stops a machine, and leaves the disks it already has alone.</p>
        ${app.error ? `<div class="callout warn">${ico("alert")}<div>${esc(app.error)}${app.app === "hyperv" && !S.sys.is_admin ? " Hyper-V needs administrator rights." : ""}</div></div>` : ""}
        <div class="field mt"><span class="label">Virtual disk</span><div class="input-group"><input class="input" data-disk readonly value="${esc(disk)}" placeholder="Make one above, or choose a file"><button class="btn" data-choose>${ico("folder")} Browse</button></div></div>
        <div class="field mt"><label class="label" for="vm-to">Virtual machine</label><select class="input" id="vm-to"><option value="">New virtual machine</option>${list.map((m) => `<option value="${esc(m.id)}" ${m.state === "off" ? "" : "disabled"}>${esc(m.name)}${m.state === "off" ? "" : m.state === "running" ? " (running: shut it down first)" : " (paused or in use: shut it down first)"}</option>`).join("")}</select></div>
        <div class="grid-2 mt" data-new><div class="field"><label class="label" for="vm-name">Name</label><input class="input" id="vm-name" value="${esc(disk ? basename(disk).replace(/\.\w+$/, "") : "")}" placeholder="Old PC"></div>
          <div class="field"><label class="label" for="vm-mem">Memory</label><select class="input" id="vm-mem">${[2048, 4096, 8192, 16384].map((m) => `<option value="${m}" ${m === 4096 ? "selected" : ""}>${m / 1024} GB</option>`).join("")}</select></div></div>
        <div class="row mt"><button class="btn sm ghost" data-again>${ico("refresh")} Refresh the list</button><div class="grow"></div><button class="btn primary" data-go disabled>Attach</button></div>`}`;
      $("[data-again]", el).onclick = loadApps;
      const b = $("[data-go]", el);
      if (!b) return;
      const to = $("#vm-to", el), name = $("#vm-name", el);
      const upd = () => {
        $("[data-new]", el).hidden = !!to.value;
        b.textContent = to.value ? "Attach to this machine" : "Make the machine";
        b.disabled = S.busy || !disk || (!to.value && !name.value.trim());
      };
      to.onchange = upd; name.oninput = upd; upd();
      $("[data-choose]", el).onclick = async () => {
        const f = await pickFile("Choose a virtual disk", [{ name: "Virtual disks", extensions: app.formats }]);
        if (f) { disk = f; attachCard(); }
      };
      b.onclick = async () => {
        b.disabled = true;
        const args = { disk, app: app.app, id: to.value || null, name: to.value ? null : name.value.trim(), memoryMb: +$("#vm-mem", el).value };
        const a = await runTask(() => call("vm_attach", args)).catch(() => null);
        if (!a) return upd();
        const now = await call("vm_apps").catch(() => apps);
        app.machines = now.find((x) => x.app === app.app)?.machines || app.machines;
        attachCard(`<div class="callout good">${ico("check")}<div><b>${a.created ? "The virtual machine is ready." : "The disk is attached."}</b><br>${a.done.map(esc).join("<br>")}${a.notes.map((n) => `<br><span class="small">${esc(n)}</span>`).join("")}<details class="mt small"><summary>How to undo this</summary><div class="mono">${a.undo.map(esc).join("<br>")}</div></details></div></div>`);
        ready();
      };
    }

    async function make(anyway) {
      const run = $("[data-run]", root), box = $("[data-check]", root);
      run.innerHTML = ""; box.innerHTML = "";
      if (field.value) field.value = out();
      const c = copy(anyway);
      await runTask(async () => {
        start.disabled = true;
        let info;
        try { info = await invoke("vm_check", { copy: c }); } catch (e) {
          const tight = /may still fit/.test(e);
          box.innerHTML = `<div class="callout ${tight ? "warn" : "bad"} mt">${ico("alert")}<div>${esc(e)}${tight ? `<div class="mt"><button class="btn sm" data-anyway>Try anyway</button> <span class="small">If it does not fit, the file is removed.</span></div>` : ""}</div></div>`;
          const t = $("[data-anyway]", box); if (t) t.onclick = () => make(true);
          return;
        }
        if (info.notes.length) box.innerHTML = `<div class="callout info mt">${ico("info")}<div>${info.notes.map((n) => esc(n.text)).join("<br>")}</div></div>`;
        const pc = progressCard({ title: `Copying ${src.title}`, labels: ["Done", "Speed", "Time left"] });
        run.appendChild(pc.el);
        let t0 = performance.now(), step = "";
        progressSink = (p) => {
          if (p.task !== "vm") return;
          if (p.message !== step) { step = p.message; t0 = performance.now(); }
          const rate = p.pos / Math.max((performance.now() - t0) / 1000, 0.001);
          pc.set((p.pos / p.total) * 100, `${step === "copying" ? "Copying" : "Reading the file back to check it"}: ${bytes(p.pos)} of ${bytes(p.total)}`, [bytes(p.pos), `${bytes(rate)}/s`, dur((p.total - p.pos) / rate)]);
        };
        try {
          const r = await call("vm_convert", { copy: c });
          pc.done();
          if (!r) { pc.set(0, "Stopped. The unfinished file was removed."); return; }
          pc.set(100, "The virtual disk is ready.");
          box.innerHTML = "";
          run.insertAdjacentHTML("beforeend", `<div class="callout ${r.unreadable_bytes ? "warn" : "good"} mt">${ico(r.unreadable_bytes ? "alert" : "check")}<div><b>${esc(r.path)}</b><br>A disk of ${bytes(r.disk_size)} in a file of ${bytes(r.file_size)}.${r.verified ? " It was read back and matches what was read." : ""}${r.notes.map((n) => `<br>${esc(n.text)}`).join("")}<br><span class="mono small">SHA-256 of the disk inside: ${esc(r.sha256)}</span></div></div>`);
          disk = r.path;
        } catch { pc.done(); }
      });
      attachCard(); ready();
    }
    start.onclick = () => make(false);
    format.onchange = () => { if (field.value) field.value = out(); ready(); };
    root.addEventListener("input", ready);
    drivePicker($("[data-src]", root), { onPick: (s) => { src = s; $("[data-check]", root).innerHTML = ""; ready(); } });
    attachCard(); loadApps();
  },
};

// ============================================================ EVIDENCE TOOLS
const EV_TABS = [["search", "Keyword search"], ["activity", "Activity"], ["timeline", "Timeline"], ["hashes", "Hash lists"], ["verify", "Check E01"], ["case", "Case record"]];
const utc = (t) => new Date(t * 1000).toISOString().replace("T", " ").slice(0, 19);
const state = (d) => d ? '<span class="pill amber">deleted</span>' : '<span class="pill">live</span>';
PAGES.evidence = {
  title: "Evidence tools",
  sub: "For examinations others must be able to check: search every sector, build a timeline, compare hash lists, check E01 images and keep a case log.",
  render(root, opts) {
    root.innerHTML = `<div data-casebar></div>
      <div class="segmented mt" data-tabs>${EV_TABS.map(([id, l]) => `<button data-t="${id}">${l}</button>`).join("")}</div>
      <div data-tab class="mt"></div>`;
    const show = (id) => {
      if (S.busy) return toast("Stop the running job first.", "info");
      $$("[data-t]", root).forEach((b) => b.classList.toggle("on", b.dataset.t === id));
      const el = document.createElement("div");
      $("[data-tab]", root).replaceChildren(el);
      if (id === "case") evCase(el, bar); else evJob(el, id, bar);
    };
    const bar = async () => {
      S.case = await call("case_current").catch(() => null);
      const c = S.case;
      $("[data-casebar]", root).innerHTML = !c
        ? `<div class="callout info">${ico("info")}<div><b>No case is open.</b> You can use these tools without one, but nothing is logged. <a href="#" data-tocase>Start or open a case</a></div></div>`
        : `<div class="callout ${c.problem ? "bad" : "good"}">${ico(c.problem ? "alert" : "check")}<div><b>Case ${esc(c.details.number)}</b> · ${esc(c.details.examiner)}. ${c.problem ? `The case log has been altered: ${esc(c.problem)}.` : `Evidence tools, deleted-file recovery and imaging are being logged (${num(c.events.length)} entries).`}</div></div>`;
      const a = $("[data-tocase]", root);
      if (a) a.onclick = (e) => { e.preventDefault(); show("case"); };
    };
    $$("[data-t]", root).forEach((b) => (b.onclick = () => show(b.dataset.t)));
    bar();
    show(opts.tab || "search");
  },
};

const ACT_KINDS = { web: "Websites", download: "Downloads", usb: "USB drives", program: "Programs", file: "Opened files", photo: "Photos", system: "Computer" };

const EV_JOBS = {
  activity: {
    intro: "Shows what a computer was used for: websites and downloads (Chrome, Edge, Firefox, Safari), USB drives, programs, opened files, and where and with which camera photos were taken. Deleted traces are read too. Private browsing usually leaves nothing to find.",
    folder: true,
    fields: () => `<div class="field"><span class="label">Look for</span><div class="row" style="flex-wrap:wrap;gap:8px 18px">${Object.entries(ACT_KINDS).map(([k, l]) => `<label class="row" style="gap:7px"><input type="checkbox" data-kind="${k}" checked> ${l}</label>`).join("")}</div></div>`,
    button: "Find activity", csv: "activity.csv", cmd: "evidence_activity",
    args: (root) => {
      const kinds = $$("[data-kind]", root).filter((c) => c.checked).map((c) => c.dataset.kind);
      if (!kinds.length) throw "Choose at least one thing to look for.";
      return { kinds };
    },
    show: (r) => `<div class="grid-4">${r.counts.map(([k, n]) => `<div class="stat"><span>${ACT_KINDS[k]}</span><b>${num(n)}</b></div>`).join("")}</div>
      ${r.failed.length ? `<div class="callout warn mt">${ico("alert")}<div>${num(r.failed.length)} trace(s) could not be read: ${r.failed.slice(0, 5).map(esc).join("; ")}${r.failed.length > 5 ? "…" : ""}</div></div>` : ""}
      <div class="callout info mt">${ico("info")}<div>Times come from the examined computer and can be wrong if its clock was. A trace shows that an account was used, not who was using it.</div></div>
      ${evTable(`${num(r.total)} item(s)`, ["Time (UTC)", "Kind", "User", "What", "Found in"], r.rows.map((x) => [`<span class="mono" style="white-space:nowrap">${x.time == null ? "Not recorded" : utc(x.time)}</span>`, `<span style="white-space:nowrap">${ACT_KINDS[x.kind]}</span>`, esc(x.user), `${esc(x.what)}<div class="muted small">${esc(x.detail)}</div>`, `<span class="small">${esc(x.source)}</span> ${state(x.deleted)}`]), r.total)}`,
  },
  search: {
    intro: "Finds words anywhere on the drive, including deleted files and unused space. It reads the whole drive, so large drives take a while. Then it opens the PDFs, Office files and ZIP archives it knows of and searches inside them.",
    fields: () => `<div class="field"><label class="label" for="ev-words">Words or phrases, one per line</label><textarea class="input" id="ev-words" rows="3" style="height:auto;padding-top:10px;resize:vertical" placeholder="invoice 7731&#10;name@example.com"></textarea></div><label class="row small mt" style="gap:8px"><input type="checkbox" id="ev-inside" checked> Search inside documents and archives</label>`,
    button: "Search", csv: "keyword-search.csv", cmd: "evidence_search",
    args: (root) => {
      const words = $("#ev-words", root).value.split("\n").map((w) => w.trim()).filter(Boolean);
      if (!words.length) throw "Enter at least one word to search for.";
      return { words, inside: $("#ev-inside", root).checked };
    },
    show: (r) => `
      ${r.truncated ? `<div class="callout warn">${ico("alert")}<div>Stopped at ${num(r.hits.length)} matches; there are more. Use a more specific word.</div></div>` : ""}
      ${r.unreadable.length ? `<div class="callout warn mt">${ico("alert")}<div>${num(r.unreadable.length)} unreadable area(s), ${bytes(r.unreadable.reduce((a, x) => a + x[1], 0))} in total, could not be searched.</div></div>` : ""}
      ${r.closed.length ? `<div class="callout info mt">${ico("info")}<div>${num(r.closed.length)} document(s) or archive(s) had no readable text (locked, scanned, overwritten, or holding only other kinds of file): ${r.closed.slice(0, 5).map(esc).join("; ")}${r.closed.length > 5 ? "…" : ""}</div></div>` : ""}
      ${evTable(`${num(r.hits.length)} match(es)`, ["Word", "Text around it", "File", "Position"], r.hits.slice(0, 2000).map((h) => [esc(h.word), `<span class="mono small">${esc(h.context)}</span>`, h.file ? `${esc(h.file)} ${state(h.deleted)}` : '<span class="muted">No file: unused or system area</span>', `<span class="mono" style="white-space:nowrap">${num(h.offset)}</span>`]), r.hits.length)}`,
  },
  timeline: {
    intro: "Lists when files were created and last changed, live and deleted, newest first. Dates come from the drive and can be wrong if its computer's clock was wrong or someone changed them.",
    fields: () => `<div class="grid-2"><div class="field"><label class="label" for="ev-from">From day (optional)</label><input class="input" type="date" id="ev-from"></div><div class="field"><label class="label" for="ev-to">To day (optional)</label><input class="input" type="date" id="ev-to"></div></div>`,
    button: "Build timeline", csv: "timeline.csv", cmd: "evidence_timeline",
    args: (root) => ({ from: $("#ev-from", root).value || null, to: $("#ev-to", root).value || null }),
    show: (r) => `${r.rows.some((e) => e.fs.startsWith("FAT")) ? `<div class="callout info">${ico("info")}<div>FAT drives store local time, so their times are not true UTC.</div></div>` : ""}
      ${evTable(`${num(r.total)} event(s)`, ["Time (UTC)", "Event", "File", "Size"], r.rows.map((e) => [`<span class="mono" style="white-space:nowrap">${utc(e.time)}</span>`, e.what === "created" ? "Created" : "Changed", `${esc(e.path)} ${state(e.deleted)}`, bytes(e.size)]), r.total)}`,
  },
  hashes: {
    intro: "Compares every file, live and deleted, with lists of known files. A match means identical content, whatever the file is called. Lists can be text or CSV with MD5, SHA-1 or SHA-256 values.",
    folder: true,
    fields: (f) => `<div class="grid-2">${f.bad.html}${f.good.html}</div>`,
    button: "Compare files", csv: "hash-check.csv", cmd: "evidence_hashes",
    args: (root, f) => {
      const a = { flagList: f.getBad() || null, ignoreList: f.getGood() || null };
      if (!a.flagList && !a.ignoreList) throw "Choose at least one hash list.";
      return a;
    },
    show: (r) => `<div class="grid-4"><div class="stat"><span><i style="background:var(--bad)"></i>Flagged</span><b>${num(r.flagged)}</b></div><div class="stat"><span><i style="background:var(--ok)"></i>Known good, left out</span><b>${num(r.known)}</b></div><div class="stat"><span><i style="background:var(--warn)"></i>Could not be read</span><b>${num(r.failed.length)}</b></div></div>
      ${evTable("Files to look at", ["Result", "File", "SHA-256"], r.rows.map((x) => [x.flagged ? '<span class="pill red">Flagged</span>' : '<span class="pill">Unknown</span>', `${esc(x.path)} ${state(x.deleted)}`, `<span class="mono small">${esc(x.sha256)}</span>`]), r.rows.length)}`,
  },
  verify: {
    intro: "E01 is the evidence format of EnCase and FTK. This reads the whole image and compares it with the hashes stored when it was made. Choose the first file (.E01); the rest of a split set is found by itself. E01 images also open on every other page.",
    images: true, fields: () => "", button: "Check image", cmd: "evidence_verify", args: () => ({}),
    show: (r) => {
      const v = r.result, i = r.info;
      const head = v.matches === true ? ["good", "check", "Verified.", "The data matches the hashes stored when the image was made."]
        : v.matches === false ? ["bad", "alert", "Not verified.", "The data does not match the stored hashes. The image has changed or is damaged."]
        : ["warn", "info", "Nothing to compare with.", "This image holds no stored hash."];
      const rows = [["Case number", i.case_number], ["Evidence number", i.evidence_number], ["Description", i.description], ["Examiner", i.examiner], ["Notes", i.notes], ["Size", `${bytes(r.size)} in ${num(i.segments)} file(s)`], ["MD5 now", v.md5], ["MD5 stored", i.stored_md5 || "none"], ["SHA-1 now", v.sha1], ["SHA-1 stored", i.stored_sha1 || "none"]].filter((x) => x[1]);
      return `<div class="callout ${head[0]}">${ico(head[1])}<div><b>${head[2]}</b> ${head[3]}${v.damaged.length ? ` ${num(v.damaged.length)} damaged area(s) found.` : ""}</div></div>
        ${evTable("Image details", ["", ""], rows.map(([k, x]) => [`<b>${k}</b>`, esc(x)]), rows.length)}`;
    },
  },
};

function evTable(title, heads, rows, total) {
  return `<div class="card card-pad mt"><div class="card-title">${title}</div>${rows.length ? `
    <div class="table-wrap" style="max-height:480px;overflow:auto"><table>${heads.some(Boolean) ? `<thead><tr>${heads.map((h) => `<th>${h}</th>`).join("")}</tr></thead>` : ""}<tbody>${rows.map((r) => `<tr>${r.map((c) => `<td style="overflow-wrap:anywhere">${c}</td>`).join("")}</tr>`).join("")}</tbody></table></div>
    ${total > rows.length ? `<p class="muted small">Showing ${num(rows.length)} of ${num(total)}. Save as CSV to get them all.</p>` : ""}` : `<div class="empty">${ico("files")}<h3>Nothing found</h3></div>`}</div>`;
}

function evJob(root, id, refresh) {
  const J = EV_JOBS[id];
  const lists = [{ name: "Hash lists", extensions: ["txt", "csv", "tsv", "md5", "sha1", "sha256"] }, { name: "All files", extensions: ["*"] }];
  const f = { bad: folderField("Files to flag (hash list)", "Optional"), good: folderField("Known good files to leave out (hash list)", "Optional") };
  const out = J.csv ? folderField("Save all results as CSV", "Optional: choose a file on a different drive") : null;
  root.innerHTML = `
    <div class="card card-pad"><p class="card-sub">${J.intro}</p>${J.fields(f)}
      <div class="mt" data-src></div>
      ${J.folder ? `<div class="row mt"><button class="btn" data-folder>${ico("folder")} Use a folder instead…</button><span class="muted small" data-fname></span></div>` : ""}
      ${out ? `<div class="mt">${out.html}</div>` : ""}
      <div class="row mt"><div class="grow"></div><button class="btn primary lg" data-go disabled>${ico("play")} ${J.button}</button></div></div>
    <div data-run class="mt"></div>`;
  if (id === "hashes") { f.getBad = f.bad.bind(root, { file: true, filters: lists }); f.getGood = f.good.bind(root, { file: true, filters: lists }); }
  const getOut = out ? out.bind(root, { save: true, name: J.csv }) : null;
  const start = $("[data-go]", root);
  let src = null;
  const pick = (s) => { src = s; start.disabled = false; const n = $("[data-fname]", root); if (n) n.textContent = s.kind === "folder" ? s.path : ""; };
  const kinds = J.images ? ["image"] : ["disk", "volume", "image"];
  drivePicker($("[data-src]", root), { onPick: pick, kinds, elevateNotice: !J.images, preselect: false });
  // The picker shows the drive chosen earlier as selected, so use it.
  if (S.selected && kinds.includes(S.selected.kind)) pick(S.selected);
  const fb = $("[data-folder]", root);
  if (fb) fb.onclick = async () => { const p = await pickFolder("Folder to check"); if (p) pick({ path: p, kind: "folder", title: basename(p) }); };
  start.onclick = () => runTask(async () => {
    let args;
    try { args = J.args(root, f); } catch (e) { return toast(e, "info"); }
    if (getOut) args.out = getOut() || null;
    const run = $("[data-run]", root);
    run.innerHTML = "";
    start.disabled = true;
    const pc = progressCard({ title: src.title, labels: ["Stage", "Progress"] });
    run.appendChild(pc.el);
    let stopped = false;
    $("[data-stop]", pc.el).addEventListener("click", () => (stopped = true));
    progressSink = (p) => { if (p.task === "evidence") pc.set(p.total ? (p.pos / p.total) * 100 : null, `${p.message}…`, [p.message, p.total ? `${num(p.pos)} / ${num(p.total)}` : num(p.pos)]); };
    try {
      const r = await call(J.cmd, { source: src.path, ...args });
      run.innerHTML = (stopped ? `<div class="callout warn">${ico("alert")}<div>Stopped early, so these results are incomplete.</div></div>` : "") + J.show(r);
      if (args.out) toast("Results saved.", "ok");
    } catch { run.innerHTML = ""; }
    progressSink = null;
    start.disabled = false;
    refresh();
  });
}

async function evCase(root, refresh) {
  await refresh();
  const c = S.case;
  const again = async () => { root.innerHTML = ""; await evCase(root, refresh); };
  if (!c) {
    const dir = folderField("Case folder", "An empty folder to keep the case record in");
    root.innerHTML = `<div class="card card-pad"><div class="card-title">Start a case</div><p class="card-sub">A case records who did what and when. Each log entry is locked to the one before it, so later changes show up.</p>
      <div class="grid-2">${[["number", "Case number"], ["examiner", "Examiner"], ["agency", "Organisation (optional)"], ["description", "Description (optional)"]].map(([k, l]) => `<div class="field"><label class="label" for="ev-${k}">${l}</label><input class="input" id="ev-${k}"></div>`).join("")}</div>
      <div class="mt">${dir.html}</div>
      <div class="row mt"><button class="btn" data-openc>${ico("folder")} Open an existing case…</button><div class="grow"></div><button class="btn primary" data-new>${ico("check")} Start case</button></div></div>`;
    const getDir = dir.bind(root);
    const v = (k) => $(`#ev-${k}`, root).value.trim();
    $("[data-new]", root).onclick = async () => {
      if (!v("number") || !v("examiner") || !getDir()) return toast("Enter a case number, an examiner and a folder.", "info");
      try { await call("case_new", { dir: getDir(), details: { number: v("number"), examiner: v("examiner"), agency: v("agency"), description: v("description"), created: "" } }); again(); } catch {}
    };
    $("[data-openc]", root).onclick = async () => { const d = await pickFolder("Case folder"); if (d) try { await call("case_open", { dir: d }); again(); } catch {} };
    return;
  }
  const d = c.details;
  root.innerHTML = `<div class="card card-pad"><div class="row"><div class="grow"><div class="card-title">Case ${esc(d.number)}</div><p class="card-sub">${[d.examiner, d.agency, d.description].filter(Boolean).map(esc).join(" · ")}</p></div>
      <button class="btn" data-rep>${ico("file")} Save report</button><button class="btn" data-close>Close case</button></div>
      <div class="field"><label class="label">Seal</label><div class="mono small" style="overflow-wrap:anywhere">${esc(c.seal)}</div><p class="muted small">Write this down outside this computer. If the log is ever rewritten, its seal will no longer match your copy. It changes with every new entry.</p></div>
      <div class="field"><label class="label" for="ev-note">Add a note</label><div class="input-group"><input class="input" id="ev-note" placeholder="e.g. Received disk ITEM-1 from J. Smith, seal intact"><button class="btn" data-note>Add</button></div></div></div>
    ${evTable("Log", ["#", "Time (UTC)", "Action", "Detail"], c.events.slice().reverse().map((e) => [e.seq, `<span class="mono small">${esc(e.time.replace("T", " ").replace("Z", ""))}</span>`, esc(e.action), esc(e.detail)]), c.events.length)}`;
  $("[data-note]", root).onclick = async () => { const t = $("#ev-note", root).value.trim(); if (t) try { await call("case_note", { text: t }); again(); } catch {} };
  $("[data-close]", root).onclick = async () => { await call("case_close"); again(); };
  $("[data-rep]", root).onclick = async () => {
    const o = await dialog.save({ title: "Save case report", defaultPath: "case-report.html" });
    if (o) try { await call("case_report", { out: o }); toast("Report saved. Open it in a browser to print it.", "ok"); } catch {}
  };
}

// ============================================================ DUPLICATE FILES
const DUPE_STAGE = { listing: "Listing files", comparing: "Comparing", checking: "Checking full contents", removing: "Moving" };
const binName = () => (S.sys.os === "windows" ? "Recycle Bin" : "Trash");
const when = (t) => (t ? new Date(t * 1000).toLocaleString() : "—");
PAGES.dupes = {
  title: "Duplicate files",
  sub: "Finds files that are stored more than once, by their full contents and not their names. You choose which copies go, and one always stays.",
  render(root) {
    const bin = binName();
    root.innerHTML = `
      <div class="callout warn">${ico("alert")}<div><b>Still missing files on this drive?</b> Recover them first. Tidying up writes to the drive and can overwrite what you want back.</div></div>
      <div class="card card-pad mt"><div class="card-title"><span class="step-num">1</span>Where to look</div><p class="card-sub">Choose folders with your own files, such as Pictures or Downloads. Program and system folders, app libraries and code projects are left out.</p>
        <div class="chips" data-folders></div>
        <div class="row wrap mt"><button class="btn" data-add>${ico("folder")} Add folder…</button><div class="grow"></div>
          <label class="row small muted" style="gap:8px">Leave out files under <select class="input" data-min style="width:120px;height:32px"><option value="1">no limit</option><option value="100000" selected>100 KB</option><option value="1000000">1 MB</option><option value="10000000">10 MB</option><option value="100000000">100 MB</option></select></label>
          <button class="btn primary lg" data-scan disabled>${ico("play")} Find duplicates</button></div></div>
      <div data-run class="mt"></div>`;
    let folders = [];
    const scan = $("[data-scan]", root), run = $("[data-run]", root);
    const drawFolders = () => {
      $("[data-folders]", root).innerHTML = folders.map((f, i) => `<button class="chip on" data-x="${i}" title="Click to take out">${ico("folder")} ${esc(f)} ×</button>`).join("");
      $$("[data-x]", root).forEach((b) => (b.onclick = () => { if (S.busy) return; folders.splice(+b.dataset.x, 1); drawFolders(); }));
      scan.disabled = S.busy || !folders.length;
    };
    $("[data-add]", root).onclick = async () => {
      const f = await pickFolder("Folder to look in");
      if (f && !folders.includes(f)) { folders.push(f); drawFolders(); }
    };
    const sink = (pc) => (p) => {
      if (p.task !== "dupes") return;
      const cut = p.message.indexOf("|"), stage = p.message.slice(0, cut);
      const checking = stage === "checking";
      pc.set(p.total ? (p.pos / p.total) * 100 : 0, p.message.slice(cut + 1), [DUPE_STAGE[stage] || stage, p.total ? `${checking ? bytes(p.pos) : num(p.pos)} / ${checking ? bytes(p.total) : num(p.total)}` : num(p.pos)]);
    };
    scan.onclick = () => S.busy ? toast("Wait for the running job.", "info") : runTask(async () => {
      run.innerHTML = "";
      scan.disabled = true;
      const pc = progressCard({ title: "Looking for duplicates", labels: ["Stage", "Progress"] });
      run.appendChild(pc.el);
      progressSink = sink(pc);
      try { show(await call("dupes_find", { folders, minSize: +$("[data-min]", root).value })); }
      catch { run.innerHTML = ""; }
      scan.disabled = false;
    });

    function show(r) {
      const extra = r.groups.reduce((a, g) => a + g.size * (g.files.length - 1), 0);
      const notes = [
        r.cancelled && "The search was stopped early, so the list may be incomplete.",
        r.online_only && `${num(r.online_only)} item(s) kept online only (OneDrive, iCloud) were left out, because reading them would download them.`,
        r.unreadable && `${num(r.unreadable)} file(s) or folder(s) could not be read.`,
      ].filter(Boolean);
      const noteHtml = notes.length ? `<div class="callout info mt">${ico("info")}<div>${notes.map(esc).join("<br>")}</div></div>` : "";
      if (!r.groups.length) {
        run.innerHTML = `<div class="card"><div class="empty">${ico("check")}<h3>No duplicates found</h3><div>${num(r.files_seen)} file(s) looked at.</div></div></div>${noteHtml}`;
        return;
      }
      // The paths that are to go, group by group. Nothing is chosen at first.
      const gone = r.groups.map(() => new Set());
      const LIMIT = 200;
      run.innerHTML = `
        <div class="grid-4"><div class="stat"><span>Files looked at</span><b>${num(r.files_seen)}</b></div><div class="stat"><span>Stored more than once</span><b>${num(r.groups.length)}</b></div><div class="stat"><span>Could be freed</span><b>${bytes(extra)}</b></div><div class="stat"><span>Chosen</span><b data-sel>0 B</b></div></div>${noteHtml}
        <div class="card card-pad mt"><div class="row wrap"><span class="muted small">Choose extra copies:</span>
          <button class="btn sm" data-keep="oldest">Keep the oldest</button><button class="btn sm" data-keep="newest">Keep the newest</button><button class="btn sm ghost" data-keep="">Clear</button>
          <div class="grow"></div><span class="muted small" data-info></span><button class="btn primary" data-go disabled></button></div>
        <div class="table-wrap mt" style="max-height:520px"><table><thead><tr><th style="width:28px"></th><th>File</th><th>Folder</th><th>Changed</th><th></th></tr></thead><tbody data-rows></tbody></table></div>
        ${r.groups.length > LIMIT ? `<p class="muted small">The ${num(LIMIT)} groups that take most space are shown. “Keep the oldest” and “Keep the newest” choose in all ${num(r.groups.length)}.</p>` : ""}</div>`;
      const goBtn = $("[data-go]", run), label = `${ico("trash")} Move to ${bin}`;
      const update = () => {
        const n = gone.reduce((a, s) => a + s.size, 0), b = gone.reduce((a, s, i) => a + s.size * r.groups[i].size, 0);
        $("[data-sel]", run).textContent = bytes(b);
        $("[data-info]", run).textContent = n ? `${num(n)} file(s), ${bytes(b)}` : "Nothing chosen.";
        goBtn.disabled = !n;
      };
      const draw = () => {
        $("[data-rows]", run).innerHTML = r.groups.slice(0, LIMIT).map((g, i) => `
          <tr><td></td><td colspan="4"><b>${num(g.files.length)} copies</b> · ${bytes(g.size)} each</td></tr>
          ${g.files.map((f, k) => {
            const cut = Math.max(f.path.lastIndexOf("/"), f.path.lastIndexOf("\\"));
            return `<tr><td><input type="checkbox" class="cb" data-g="${i}" data-f="${k}" ${gone[i].has(k) ? "checked" : ""}></td><td class="ellipsis" style="max-width:300px" title="${esc(f.path)}"><span class="primary-cell">${esc(f.path.slice(cut + 1))}</span></td><td class="ellipsis" style="max-width:380px" title="${esc(f.path)}">${esc(f.path.slice(0, cut) || "/")}</td><td>${when(f.modified)}</td><td><button class="btn sm ghost" data-open="${i},${k}">Open folder</button></td></tr>`;
          }).join("")}`).join("");
        $$("[data-f]", run).forEach((c) => (c.onchange = () => {
          const s = gone[+c.dataset.g], k = +c.dataset.f;
          if (c.checked && s.size === r.groups[+c.dataset.g].files.length - 1) { c.checked = false; return toast("One copy has to stay.", "info"); }
          c.checked ? s.add(k) : s.delete(k);
          update();
        }));
        $$("[data-open]", run).forEach((b) => (b.onclick = () => {
          const [i, k] = b.dataset.open.split(",").map(Number), p = r.groups[i].files[k].path;
          call("open_path", { path: p.slice(0, Math.max(p.lastIndexOf("/"), p.lastIndexOf("\\")) + 1) });
        }));
        update();
      };
      $$("[data-keep]", run).forEach((b) => (b.onclick = () => {
        r.groups.forEach((g, i) => {
          gone[i].clear();
          const stay = b.dataset.keep === "oldest" ? 0 : g.files.length - 1;
          if (b.dataset.keep) g.files.forEach((_, k) => k !== stay && gone[i].add(k));
        });
        draw();
      }));
      goBtn.innerHTML = label;
      twoStep(goBtn, label, "Click again to move them", () => runTask(async () => {
        const jobs = r.groups.map((g, i) => ({ keep: g.files.find((_, k) => !gone[i].has(k)).path, remove: g.files.filter((_, k) => gone[i].has(k)).map((f) => f.path) })).filter((j) => j.remove.length);
        run.innerHTML = "";
        const pc = progressCard({ title: `Moving extra copies to the ${bin}`, labels: ["Stage", "Progress"] });
        run.appendChild(pc.el);
        progressSink = sink(pc);
        let d;
        try { d = await call("dupes_remove", { jobs }); } catch { run.innerHTML = ""; return; }
        run.innerHTML = `<div class="callout good">${ico("check")}<div><b>${num(d.files)} extra copies moved to the ${bin}, ${bytes(d.bytes)}.</b> Each was compared with the copy that stays just before it went. The space is free once you empty the ${bin}.${d.cancelled ? " You stopped it before the end." : ""}</div></div>
          ${d.failed.length ? `<div class="card card-pad mt"><div class="card-title">${num(d.failed.length)} file(s) were left alone</div><div class="table-wrap mt"><table><tbody>${d.failed.slice(0, 200).map(([p, why]) => `<tr><td class="ellipsis" style="max-width:460px" title="${esc(p)}">${esc(p)}</td><td>${esc(why)}</td></tr>`).join("")}</tbody></table></div></div>` : ""}`;
      }));
      draw();
    }
  },
};

// ============================================================ STARTUP ITEMS AND SERVICES
const START_KINDS = { run: "Program", folder: "Startup folder", app: "Store app", task: "Scheduled task", service: "Service", login: "Login item", agent: "Agent", daemon: "Background service" };
const START_MODES = { automatic: "Automatic", delayed: "Automatic (delayed)", manual: "Manual", disabled: "Disabled" };
PAGES.startup = {
  title: "Startup & services",
  get sub() { return S.sys.os === "macos" ? "What your Mac starts by itself: login items, agents and background services." : "What Windows starts by itself: programs, Store apps, scheduled tasks and services."; },
  render(root) {
    const mac = S.sys.os === "macos";
    const isService = (i) => i.kind === "service" || i.kind === "daemon";
    let items = [], tab = "programs", q = "", all = false;
    root.innerHTML = `
      <div class="callout info">${ico("info")}<div><b>Items are switched off, not deleted,</b> so you can switch them on again here. A change counts from the next start; a program that is running now keeps running. Leave security and backup programs on.</div></div>
      <div data-problems></div>
      <div class="row wrap mt"><div class="segmented" data-tabs><button class="on" data-t="programs">Startup items</button><button data-t="services">${mac ? "Background services" : "Services"}</button></div>
        <input class="input" style="flex:1;min-width:180px" data-q placeholder="Filter by name or company">
        <label class="row small muted" style="gap:6px"><input type="checkbox" data-all> Show ${mac ? "macOS" : "Windows"}’ own</label>
        <button class="btn" data-refresh>${ico("refresh")} Refresh</button></div>
      <div data-list class="mt"></div>`;
    const list = $("[data-list]", root);
    const load = async () => {
      list.innerHTML = `<div class="card card-pad row"><div class="spinner"></div> Reading what starts by itself. This can take up to half a minute…</div>`;
      let r;
      try { r = await call("startup_list"); } catch { list.innerHTML = ""; return; }
      items = r.items;
      $("[data-problems]", root).innerHTML = r.problems.length ? `<div class="callout warn mt">${ico("alert")}<div>${r.problems.map(esc).join("<br>")}</div></div>` : "";
      draw();
    };
    const control = (i, n) => {
      if (i.kind === "login") return `<button class="btn sm" data-login>Open settings</button>`;
      if (i.system) return `<span class="pill" title="Shown for information. DiskWitness does not change it.">${ico("lock")} ${esc(START_MODES[i.mode] || (i.enabled ? "On" : "Off"))}</span>`;
      if (i.kind === "service") return `<select class="input" style="height:30px;width:170px" data-mode="${n}" aria-label="Start type of ${esc(i.name)}">${Object.entries(START_MODES).map(([k, t]) => `<option value="${k}" ${i.mode === k ? "selected" : ""}>${t}</option>`).join("")}</select>`;
      return `<button class="btn sm ${i.enabled ? "" : "ghost"}" data-flip="${n}">${i.enabled ? "Switch off" : "Switch on"}</button>`;
    };
    const change = async (n, mode) => {
      const i = items[n];
      if (S.busy) return draw();
      await runTask(async () => {
        try {
          items[n] = await call("startup_set", { id: i.id, mode });
          toast(`${i.name}: ${mode === "disabled" ? "will no longer start by itself" : "changed"}.`, "ok");
        } catch { /* shown already */ }
      });
      draw();
    };
    function draw() {
      const mine = items.map((i, n) => [i, n]).filter(([i]) => isService(i) === (tab === "services"));
      const rows = mine.filter(([i]) => (all || !i.system) && (!q || `${i.name} ${i.company} ${i.about}`.toLowerCase().includes(q)));
      const admin = !mac && !S.sys.is_admin && rows.some(([i]) => i.machine && !i.system);
      list.innerHTML = `
        ${admin ? `<div class="callout warn" style="margin-bottom:12px">${ico("lock")}<div><b>Some changes need administrator rights,</b> such as services and items for every user. <a data-elev>Restart as administrator</a></div></div>` : ""}
        <div class="table-wrap" style="max-height:560px"><table><thead><tr><th>Name</th><th>Made by</th><th>Kind</th><th>State</th><th style="width:180px">At start</th></tr></thead><tbody>
        ${rows.map(([i, n]) => `<tr><td style="max-width:420px"><span class="primary-cell">${esc(i.name)}</span><div class="small muted ellipsis" title="${esc(i.about + "\n" + i.command)}">${esc(i.about || i.command)}</div></td><td>${esc(i.company || "—")}</td><td>${START_KINDS[i.kind] || esc(i.kind)}${i.machine ? "" : ' <span class="muted small">(you)</span>'}</td><td>${i.missing ? '<span class="pill amber" title="The program it starts is no longer there">Program is gone</span>' : i.running ? '<span class="pill green">Running</span>' : i.enabled ? '<span class="pill blue">On</span>' : '<span class="pill">Off</span>'}</td><td>${control(i, n)}</td></tr>`).join("")}
        </tbody></table>${rows.length ? "" : `<div class="empty">${ico("check")}<h3>Nothing to show</h3><div>${q ? "Nothing matches this filter." : "Nothing here starts by itself, apart from the system’s own."}</div></div>`}</div>
        <p class="muted small">${num(rows.length)} of ${num(mine.length)} shown.</p>`;
      const e = $("[data-elev]", list); if (e) e.onclick = () => call("relaunch_admin");
      $$("[data-login]", list).forEach((b) => (b.onclick = () => call("open_login_items")));
      $$("[data-flip]", list).forEach((b) => (b.onclick = () => { b.disabled = true; change(+b.dataset.flip, items[+b.dataset.flip].enabled ? "disabled" : "enabled"); }));
      $$("[data-mode]", list).forEach((s) => (s.onchange = () => { s.disabled = true; change(+s.dataset.mode, s.value); }));
    }
    $$("[data-t]", root).forEach((b) => (b.onclick = () => { tab = b.dataset.t; $$("[data-t]", root).forEach((x) => x.classList.toggle("on", x === b)); if (items.length) draw(); }));
    $("[data-q]", root).oninput = (e) => { q = e.target.value.trim().toLowerCase(); if (items.length) draw(); };
    $("[data-all]", root).onchange = (e) => { all = e.target.checked; if (items.length) draw(); };
    $("[data-refresh]", root).onclick = load;
    load();
  },
};

// ============================================================ FIX WINDOWS BOOT
PAGES.boot = {
  title: "Fix Windows boot",
  sub: "Checks why a Windows does not start and repairs it with Windows’ own commands. Works on this PC, or on a drive from another PC connected to this one.",
  render(root) {
    root.innerHTML = `
      <div class="grid-2"><div class="callout info">${ico("info")}<div><b>PC does not start at all?</b> Connect its drive to this PC and check it here, or print the command sheet and type the steps in Windows’ recovery tools, where <code>bootrec</code> is. <a data-sheet>Show the command sheet</a></div></div>
      <div class="callout warn">${ico("alert")}<div><b>Files come first.</b> If that drive holds files you cannot lose, recover or copy them before repairing. Repairs write to the drive.</div></div></div>
      <div data-sheet-box></div>
      ${S.sys.is_admin ? "" : `<div class="callout warn mt">${ico("lock")}<div><b>This needs administrator rights.</b> <a data-elev>Restart as administrator</a></div></div>`}
      <div class="row mt"><button class="btn primary lg" data-check>${ico("play")} Check what Windows needs to start</button></div>
      <div data-out class="mt"></div>`;
    const el = $("[data-elev]", root); if (el) el.onclick = () => call("relaunch_admin");
    $("[data-sheet]", root).onclick = async () => {
      const box = $("[data-sheet-box]", root);
      if (box.innerHTML) { box.innerHTML = ""; return; }
      const text = await call("boot_sheet", { out: null });
      box.innerHTML = `<div class="card card-pad mt"><div class="row"><div class="card-title grow">What to type when Windows does not start</div><button class="btn sm" data-save>${ico("file")} Save to print…</button></div><pre class="mono selectable" style="white-space:pre-wrap;max-height:420px;overflow:auto">${esc(text)}</pre></div>`;
      $("[data-save]", box).onclick = async () => {
        const out = await dialog.save({ title: "Save the command sheet", defaultPath: "Windows does not start.txt" });
        if (out) { await call("boot_sheet", { out }); toast("Saved.", "ok"); }
      };
    };
    const out = $("[data-out]", root);
    const check = () => S.busy ? toast("Wait for the running job.", "info") : runTask(async () => {
      out.innerHTML = `<div class="card card-pad row"><div class="spinner"></div> Looking at the drives. Nothing is changed…</div>`;
      let r;
      try { r = await call("boot_check"); } catch { out.innerHTML = ""; return; }
      out.innerHTML = `${r.locked.length ? `<div class="callout warn">${ico("lock")}<div>${r.locked.map(esc).join(", ")} cannot be read. If BitLocker protects it, unlock it in Windows first.</div></div>` : ""}
        ${r.installs.length ? "" : `<div class="card"><div class="empty">${ico("disk")}<h3>No Windows found</h3><div>Connect the drive of the PC that does not start, then check again.</div></div></div>`}`;
      r.installs.forEach((i) => { const d = document.createElement("div"); d.className = "card card-pad mt"; out.appendChild(d); install(d, i); });
    });
    $("[data-check]", root).onclick = check;

    function install(box, i) {
      const step = (s, why) => `<div class="stepper"><div class="n ${s.suggested || why ? "hot" : ""}">${ico(s.changes ? "check" : "radar")}</div><div class="grow"><h4>${esc(s.title)}</h4><p>${esc(why || s.about)}</p><code class="selectable">${esc(s.command)}</code></div><button class="btn sm ${s.changes ? "" : "primary"}" data-fix="${s.fix}">${s.changes ? "Run…" : "Run"}</button></div>`;
      const best = i.steps.filter((s) => s.suggested), rest = i.steps.filter((s) => !s.suggested);
      box.innerHTML = `
        <div class="card-title">${ico("disk")} Windows on ${esc(i.letter)}: <span class="pill ${i.this_pc ? "blue" : "violet"}">${i.this_pc ? "This PC" : "Another drive"}</span></div>
        <p class="card-sub">${esc(i.disk.name)} · starts through ${i.uefi ? "UEFI" : "BIOS"}</p>
        ${i.findings.length ? i.findings.map((f) => `<div class="callout ${["disk_failing", "registry_missing"].includes(f.problem) ? "bad" : "warn"}" style="margin-bottom:8px">${ico("alert")}<div>${esc(f.text)}</div></div>`).join("") : `<div class="callout good">${ico("check")}<div><b>The files Windows needs to start are all there.</b> If it still does not start, describe what happens below.</div></div>`}
        ${best.length ? `<div class="section-title"><h2>Suggested, in this order</h2></div><div class="steps">${best.map((s) => step(s)).join("")}</div>` : ""}
        <div class="section-title"><h2>Ask the AI helper</h2></div>
        <div class="input-group"><input class="input" data-ask placeholder="What do you see when it starts? For example: blue screen, error 0xc000000f"><button class="btn" data-ask-go>${ico("spark")} Ask</button></div>
        <div data-ai class="mt"></div>
        <details class="mt"><summary class="muted">All commands for this Windows (${num(rest.length)} more)</summary><div class="steps">${rest.map((s) => step(s)).join("")}</div></details>
        <div data-res></div>`;
      const wire = (r) => $$("[data-fix]", r).forEach((b) => {
        const s = i.steps.find((x) => x.fix === b.dataset.fix), label = b.innerHTML;
        if (s.changes) twoStep(b, label, "Click again to run", () => run(s)); else b.onclick = () => run(s);
      });
      wire(box);
      const ask = async () => {
        const question = $("[data-ask]", box).value.trim(), slot = $("[data-ai]", box);
        if (!question) return toast("Say what happens when the PC starts.", "info");
        if (S.busy) return toast("Wait for the running job.", "info");
        const st = await call("ai_status");
        if (!st.supported) return toast("The AI helper does not run on this computer. The suggestions above work without it.", "info");
        if (!st.ready) { slot.innerHTML = `<div class="callout info">${ico("spark")}<div>The AI helper is not set up yet. It is an optional download. <a data-setup>Set it up</a></div></div>`; $("[data-setup]", slot).onclick = () => go("ai"); return; }
        const r = await runTask(() => aiRun(slot, "Asking the AI helper", "boot_ask", { letter: i.letter, question }));
        if (!r) return;
        const picks = r.value.commands.map((p) => [i.steps.find((s) => s.fix === p.id), p.why]).filter(([s]) => s);
        slot.innerHTML = `<div class="callout info">${ico("spark")}<div style="white-space:pre-wrap">${esc(r.value.answer)}</div></div>${picks.length ? `<div class="steps">${picks.map(([s, why]) => step(s, why)).join("")}</div>` : ""}<p class="muted small">AI can be wrong. It can only point to the commands on this page, and nothing runs until you confirm it.</p>`;
        wire(slot);
      };
      $("[data-ask-go]", box).onclick = ask;
      $("[data-ask]", box).onkeydown = (e) => { if (e.key === "Enter") ask(); };

      function run(s) {
        if (S.busy) return toast("Wait for the running job.", "info");
        runTask(async () => {
          const res = $("[data-res]", box);
          res.innerHTML = "";
          const pc = progressCard({ title: s.title, determinate: false, labels: [] });
          $("[data-stop]", pc.el).remove();
          pc.set(null, "Running. Do not switch off the PC…");
          pc.el.classList.add("mt");
          res.appendChild(pc.el);
          pc.el.scrollIntoView({ block: "nearest" });
          progressSink = (p) => { if (p.task === "boot") pc.set(null, p.message); };
          let r;
          try { r = await call("boot_run", { letter: i.letter, fix: s.fix }); } catch { res.innerHTML = ""; return; } finally { progressSink = null; }
          res.innerHTML = `<div class="callout ${r.ok ? "good" : "bad"} mt">${ico(r.ok ? "check" : "alert")}<div><b>${esc(s.title)}:</b> ${esc(r.text)}${r.backup ? `<br>The earlier startup records are kept in <span class="mono selectable" style="overflow-wrap:anywhere">${esc(r.backup)}</span>` : ""}</div></div>
            <pre class="hex selectable mt" style="white-space:pre-wrap">${esc(r.output.join("\n"))}</pre><button class="btn sm mt" data-again>${ico("refresh")} Check again</button>`;
          $("[data-again]", res).onclick = check;
        });
      }
    }
  },
};

// ============================================================ AI HELPER
// The last results, shortened, so the helper can explain them. They stay in
// this app and the engine it starts on this computer.
const AI_SOURCES = {
  fs_scan: "Deleted files scan", disk_health: "Drive health check", ransom_scan: "Ransomware scan", find_partitions: "Lost partitions scan",
  repair_check: "Repair check", raid_find: "RAID search", bitlocker_find: "Locked drive search", disk_info: "Drive details", recycle_scan: "Recycle Bin scan",
};
function aiSlim(v, depth = 0) {
  if (Array.isArray(v)) return v.length > 8 ? { total: v.length, first: v.slice(0, 6).map((x) => aiSlim(x, depth + 1)) } : v.map((x) => aiSlim(x, depth + 1));
  if (v && typeof v === "object") return depth > 5 ? "…" : Object.fromEntries(Object.entries(v).filter(([k, x]) => x != null && x !== "" && !/^(hash|sha256|md5|serial|extents|id)$/.test(k)).map(([k, x]) => [k, aiSlim(x, depth + 1)]));
  return typeof v === "string" ? v.slice(0, 200) : v;
}
function aiNote(cmd, r) {
  if (!AI_SOURCES[cmd] || !r) return;
  const facts = { page: AI_SOURCES[cmd], result: aiSlim(r) };
  if (cmd === "fs_scan") {
    const c = {};
    r.entries.filter((e) => e.deleted && !e.is_dir).forEach((e) => (c[e.chance] = (c[e.chance] || 0) + 1));
    facts.deleted_files_by_chance_of_recovery = c;
  }
  S.aiFacts = { name: AI_SOURCES[cmd], text: JSON.stringify(facts).slice(0, 9000) };
}

PAGES.ai = {
  title: "AI helper",
  sub: "Explains results in plain language, suggests what to do next, and finds recovered documents by what they say. It runs on this computer and never changes a drive.",
  async render(root, opts) {
    const st = await call("ai_status").catch(() => null);
    if (!st) return;
    if (!st.supported) {
      root.innerHTML = `<div class="callout warn">${ico("alert")}<div><b>Not available on this computer.</b> The AI helper needs Windows, Linux or a Mac with an Apple chip. Everything else in DiskWitness works without it.</div></div>`;
      return;
    }
    if (!st.ready) return aiSetup(root, st);
    root.innerHTML = `<div class="segmented" data-tabs><button data-t="ask">Ask</button><button data-t="docs">Sort and find documents</button></div><div data-tab class="mt"></div>`;
    const show = (id) => {
      if (S.busy) return toast("Stop the running job first.", "info");
      $$("[data-t]", root).forEach((b) => b.classList.toggle("on", b.dataset.t === id));
      const el = document.createElement("div");
      $("[data-tab]", root).replaceChildren(el);
      (id === "docs" ? aiDocs : aiAsk)(el);
    };
    $$("[data-t]", root).forEach((b) => (b.onclick = () => show(b.dataset.t)));
    show(opts.tab || "ask");
  },
};

/** Runs an AI command with a progress card in `run`; null if it failed or was stopped. */
async function aiRun(run, title, cmd, args) {
  run.innerHTML = "";
  const pc = progressCard({ title, determinate: false, labels: [] });
  run.appendChild(pc.el);
  progressSink = (p) => { if (p.task === "ai") pc.set(null, p.total ? `${p.message} · ${cmd === "ai_setup" ? `${bytes(p.pos)} of ${bytes(p.total)}` : `${num(p.pos)} of ${num(p.total)}`}` : `${p.message}…`); };
  try { return { value: await invoke(cmd, args) }; }
  catch (e) { const m = String(e?.message || e); toast(m === "stopped" ? "Stopped." : m, m === "stopped" ? "info" : "error"); return null; }
  finally { progressSink = null; pc.el.remove(); }
}

function aiSetup(root, st) {
  const dir = folderField("Where to keep it", "Choose a folder", st.folder);
  root.innerHTML = `
    <div class="card card-pad"><div class="card-title">Set up the AI helper</div>
      <p class="card-sub">This is optional: a one-time download of ${bytes(st.missing)}. It needs about 5 GB of free memory while in use. After that it works without the internet, and nothing about your drives or files is ever sent anywhere.</p>
      <div class="callout warn">${ico("alert")}<div><b>Do not save it on a drive you want files back from.</b> The download could overwrite them. If you lost files on this computer's own drive, choose a folder on a different drive, or skip this.</div></div>
      <div class="mt">${dir.html}</div>
      <div class="row mt"><div class="muted small grow">Uses llama.cpp (MIT licence) and Google's Gemma 4 E2B (Apache 2.0). Downloaded from GitHub and Hugging Face, and checked before use.</div><button class="btn primary lg" data-get>${ico("check")} Download</button></div></div>
    <div data-run class="mt"></div>`;
  const getDir = dir.bind(root);
  $("[data-get]", root).onclick = async (e) => {
    if (!getDir()) return toast("Choose a folder first.", "info");
    e.target.closest("button").disabled = true;
    const r = await runTask(() => aiRun($("[data-run]", root), "Setting up the AI helper", "ai_setup", { folder: getDir() }));
    if (r) toast("The AI helper is ready.", "ok");
    if (current === "ai") go("ai");
  };
}

function aiAsk(root) {
  const f = S.aiFacts;
  const ideas = f ? ["What does this mean?", "What should I do next?", "What are my chances?"] : ["I deleted files by accident. What now?", "My drive asks to be formatted. What now?", "My files were encrypted by ransomware. What now?"];
  root.innerHTML = `
    <div class="card card-pad">
      <div class="callout info">${ico("info")}<div>${f ? `The helper can see your last result: <b>${esc(f.name)}</b>.` : "Nothing has been scanned yet. Run a scan first and the helper can explain the result, or just describe what happened."}</div></div>
      <div class="field mt"><label class="label" for="ai-q">Your question</label><textarea class="input" id="ai-q" rows="3" style="height:auto;padding-top:10px;resize:vertical" maxlength="1500"></textarea></div>
      <div class="row" style="flex-wrap:wrap;gap:8px">${ideas.map((t) => `<button class="btn sm" data-idea>${esc(t)}</button>`).join("")}<div class="grow"></div><button class="btn primary" data-ask>${ico("spark")} Ask</button></div></div>
    <div data-run class="mt"></div>`;
  const q = $("#ai-q", root), run = $("[data-run]", root);
  const ask = () => runTask(async () => {
    const question = q.value.trim();
    if (!question) return toast("Type a question first.", "info");
    $("[data-ask]", root).disabled = true;
    const r = await aiRun(run, "The AI helper is thinking", "ai_ask", { facts: f?.text || "Nothing has been scanned yet.", question });
    $("[data-ask]", root).disabled = false;
    if (!r) return;
    const steps = r.value.next_steps.map((s) => [NAV.find((n) => n.id === s.tool), s.why]).filter((s) => s[0]);
    run.innerHTML = `<div class="card card-pad"><div class="card-title">Answer</div>${r.value.safety ? `<div class="callout bad mt">${ico("alert")}<div>${esc(r.value.safety)}</div></div>` : ""}<p style="white-space:pre-wrap;line-height:1.6">${esc(r.value.answer)}</p>
      ${steps.length ? `<div class="card-title mt">Next</div>${steps.map(([n, why]) => `<div class="row mt"><button class="btn" data-goto="${n.id}">${ico(n.icon)} ${esc(n.label)}</button><span class="muted small grow">${esc(why)}</span></div>`).join("")}` : ""}
      <p class="muted small mt">Written by AI, so it can be wrong. The scan results themselves are not made by AI.</p></div>`;
    $$("[data-goto]", run).forEach((b) => (b.onclick = () => go(b.dataset.goto)));
  });
  $("[data-ask]", root).onclick = ask;
  $$("[data-idea]", root).forEach((b) => (b.onclick = () => { q.value = b.textContent; ask(); }));
}

function aiDocs(root) {
  const dir = folderField("Folder with recovered files", "The folder you recovered files to");
  root.innerHTML = `
    <div class="card card-pad"><p class="card-sub">Reads the start of each document and says what it is, which helps when a deep scan brought files back without their names. Reads text, web pages, email, Word, Excel, PowerPoint and OpenDocument files; PDFs, scans and photos are not read yet. Files are not moved or changed. Expect several seconds for each document.</p>
      ${dir.html}<div class="row mt"><div class="grow"></div><button class="btn primary" data-sort>${ico("spark")} Sort documents</button></div></div>
    <div data-run class="mt"></div><div data-out></div>`;
  const getDir = dir.bind(root), run = $("[data-run]", root), out = $("[data-out]", root);
  let r = S.aiDocs || null;
  const table = (idx) => evTable(`${num(idx.length)} file(s)`, ["What it is", "File", "About (by AI)"], idx.slice(0, 2000).map((i) => { const f = r.files[i]; return [`<span class="pill">${esc(f.kind)}</span>`, esc(f.path), f.summary ? esc(f.summary) : '<span class="muted">Not read</span>']; }), idx.length).replace(" Save as CSV to get them all.", "");
  const draw = () => {
    if (!r) return;
    const all = r.files.map((_, i) => i).sort((a, b) => !r.files[a].summary - !r.files[b].summary || r.files[a].kind.localeCompare(r.files[b].kind));
    out.innerHTML = `${r.cancelled ? `<div class="callout warn">${ico("alert")}<div>Stopped early; not every file was looked at.</div></div>` : ""}
      ${r.failed ? `<div class="callout warn mt">${ico("alert")}<div>${num(r.failed)} document(s) could not be described.</div></div>` : ""}
      <div class="row mt"><input class="input grow" data-w aria-label="What are you looking for?" placeholder="What are you looking for? e.g. the plumber's invoice"><button class="btn primary" data-find>${ico("radar")} Find</button><button class="btn" data-all>Show all</button></div>
      <div data-list>${table(all)}</div>`;
    const find = () => runTask(async () => {
      const wanted = $("[data-w]", out).value.trim();
      if (!wanted) return;
      const h = await aiRun(run, "Looking for documents that fit", "ai_find", { files: r.files, wanted });
      if (h) $("[data-list]", out).innerHTML = table(h.value);
    });
    $("[data-find]", out).onclick = find;
    $("[data-w]", out).onkeydown = (e) => { if (e.key === "Enter") find(); };
    $("[data-all]", out).onclick = () => { $("[data-list]", out).innerHTML = table(all); };
  };
  $("[data-sort]", root).onclick = () => runTask(async () => {
    if (!getDir()) return toast("Choose the folder first.", "info");
    out.innerHTML = "";
    $("[data-sort]", root).disabled = true;
    const x = await aiRun(run, "Reading documents", "ai_sort", { folder: getDir() });
    $("[data-sort]", root).disabled = false;
    if (x) { r = S.aiDocs = x.value; }
    draw();
  });
  draw();
}

// ------------------------------------------------------------ boot
(async function boot() {
  hydrateIcons();
  renderNav();
  try { S.sys = await invoke("system_info"); } catch {}
  try { S.carvers = await invoke("list_carvers"); } catch {}
  renderNav();
  $("#version").textContent = `Version ${S.sys.version}`;
  renderAdmin();
  go("home");
})();

// ------------------------------------------------------------ browser preview (no Tauri)
async function mockInvoke(cmd) {
  await new Promise((r) => setTimeout(r, 250));
  const M = {
    system_info: { is_admin: false, os: "windows", version: "0.7.0" },
    dupes_find: { files_seen: 48210, online_only: 12, unreadable: 1, folders_skipped: 9, cancelled: false, groups: [
      { size: 734003200, hash: "a", files: [ { path: "C:\\Users\\Ann\\Videos\\Holiday.mp4", modified: 1780000000 }, { path: "C:\\Users\\Ann\\Downloads\\Holiday (1).mp4", modified: 1790000000 } ] },
      { size: 5242880, hash: "b", files: [ { path: "C:\\Users\\Ann\\Pictures\\2026\\IMG_0042.jpg", modified: 1770000000 }, { path: "D:\\Phone\\IMG_0042.jpg", modified: 1770000100 }, { path: "D:\\Old\\beach.jpg", modified: 1775000000 } ] } ] },
    dupes_remove: { files: 3, bytes: 744488960, failed: [["D:\\Old\\beach.jpg", "it is no longer the same as the copy to keep"]], cancelled: false },
    startup_list: { problems: [], items: [
      { id: "run:HKCU:Player", kind: "run", name: "Example Player", command: "C:\\Program Files\\Player\\player.exe --tray", path: "", company: "Example Ltd", about: "Example Player helper", enabled: true, mode: null, running: null, machine: false, system: false, missing: false },
      { id: "run:HKLM:Printer", kind: "run", name: "Printer Monitor", command: "C:\\Old\\monitor.exe", path: "", company: "", about: "", enabled: true, mode: null, running: null, machine: true, system: false, missing: true },
      { id: "task:\\Updater", kind: "task", name: "Updater", command: "C:\\Program Files\\Updater\\u.exe", path: "", company: "Example Ltd", about: "Keeps programs up to date", enabled: false, mode: null, running: false, machine: true, system: false, missing: false },
      { id: "service:ExampleSync", kind: "service", name: "Example Sync Service", command: "", path: "", company: "Example Ltd", about: "Keeps files in step", enabled: true, mode: "delayed", running: true, machine: true, system: false, missing: false },
      { id: "service:EventLog", kind: "service", name: "Windows Event Log", command: "", path: "", company: "Microsoft Corporation", about: "Keeps the event logs", enabled: true, mode: "automatic", running: true, machine: true, system: true, missing: false } ] },
    startup_set: { id: "run:HKCU:Player", kind: "run", name: "Example Player", command: "", path: "", company: "Example Ltd", about: "Example Player helper", enabled: false, mode: null, running: null, machine: false, system: false, missing: false },
    boot_sheet: "WINDOWS DOES NOT START: WHAT TO TYPE\n\n1. OPEN THE RECOVERY TOOLS\n   …",
    boot_check: { locked: ["F:"], installs: [ { letter: "E", this_pc: false, uefi: true, disk: { number: 1, name: "Samsung SSD 870 (USB)", style: "GPT", health: "Healthy" }, findings: [ { problem: "boot_files_missing", text: "The program that starts Windows (boot manager) is missing." }, { problem: "boot_records_missing", text: "The list of what to start (BCD) is missing." } ], steps: [
      { fix: "rebuild_boot", title: "Rebuild the startup files", about: "Copies fresh startup files from Windows and rebuilds the list of what to start. Does the work of bootrec /rebuildbcd.", command: "bcdboot E:\\Windows /s S: /f UEFI /v", changes: true, suggested: true },
      { fix: "check_disk", title: "Check the drive for errors", about: "Reads the filesystem and lists errors. Changes nothing.", command: "chkdsk E:", changes: false, suggested: false },
      { fix: "check_files", title: "Check and repair Windows files", about: "Compares Windows' own files with the originals and replaces damaged ones.", command: "sfc /scannow /offbootdir=E:\\ /offwindir=E:\\Windows", changes: true, suggested: false } ] } ] },
    boot_run: { ok: true, text: "Done.", output: ["Boot files successfully created."], backup: "C:\\Users\\Ann\\AppData\\Local\\DiskWitness\\startup-backups\\E-1798000000" },
    boot_ask: { answer: "The files that start Windows are missing, which fits the error you see. Rebuilding them is the usual repair.", commands: [ { id: "rebuild_boot", why: "It puts the missing startup files back." } ] },
    list_carvers: new Array(25).fill(0),
    start_carve: { out_dir: "E:\\Recovered", files: [{}, {}, {}], cancelled: false, bytes_scanned: 1.2e9 },
    change_preview: { title: "Resize partition 2 (NTFS “Data”, 999.90 GB)", steps: ["Move the end of the partition from 1000022683648 to 1000203091968 bytes on the drive"], warnings: ["Have a backup of files you cannot lose. Keep the drive connected and the computer powered until this is finished."] },
    change_apply: { journal: "E:\\Journals\\diskwitness-resize.journal", restart: true },
    change_continue: { journal: "E:\\Journals\\diskwitness-resize.journal", restart: false },
    tape_drives: ["\\\\.\\Tape0"],
    tape_read: { files: 3, bytes: 73400320, problems: 1, saved: 3, stopped: false, error: null, notes: ["Set 1 of 1, written by Example Backup"], items: [
      { path: "Office/Accounts/2019.xls", kind: "file", size: 2097152, modified: 1560000000, link: null, format: "MTF", older: null, problem: null, saved: "E:\\x" },
      { path: "Office/Letters/old letter.doc", kind: "file", size: 65536, modified: 1550000000, link: null, format: "LTFS", older: 4, problem: null, saved: "E:\\y" },
      { path: "Office/Photos/team <2018>.jpg", kind: "file", size: 71237632, modified: null, link: null, format: "MTF", older: null, problem: "part of it could not be read", saved: "E:\\z" } ] },
    vm_apps: [
      { app: "virtualbox", name: "VirtualBox", tool: "C:\\Program Files\\Oracle\\VirtualBox\\VBoxManage.exe", formats: ["vdi", "vmdk", "vhd"], error: null, machines: [ { app: "virtualbox", name: "Test PC", id: "11aa", state: "off" }, { app: "virtualbox", name: "Office", id: "22bb", state: "running" } ] },
      { app: "vmware", name: "VMware", tool: null, formats: ["vmdk"], error: null, machines: [] },
      { app: "hyperv", name: "Hyper-V", tool: "powershell.exe", formats: ["vhdx", "vhd"], error: "You do not have the required permission.", machines: [] } ],
    vm_check: { disk_size: 5e11, largest_file: 5e11, free: 9e11, gpt: true, bootable: true, notes: [ { about: "in_use", text: "This drive is in use, so files that change while it is copied may be damaged in the copy." } ] },
    vm_convert: { path: "E:\\VMs\\old-pc.vdi", format: "vdi", disk_size: 5e11, file_size: 1.8e11, sha256: "9f2c".repeat(16), verified: true, gpt: true, bootable: true, unreadable_bytes: 0, unreadable: [], unreadable_ranges: 0, notes: [] },
    vm_attach: { machine: { app: "virtualbox", name: "old-pc", id: "33cc", state: "off" }, created: true, done: ["made the virtual machine \"old-pc\" with E:\\VMs\\old-pc.vdi as its disk"], undo: ["VBoxManage unregistervm 33cc"], notes: ["The new machine has its network cable unplugged."] },
    find_partitions: [
      { offset: 1048576, len: 104857600, fs: "FAT32", label: "SYSTEM", status: "in_table", conflict: false, restorable: false, note: "" },
      { offset: 122683392, len: 499900000256, fs: "NTFS", label: "", status: "lost", conflict: false, restorable: true, note: "" },
      { offset: 500100000768, len: 250000000000, fs: "ext4", label: "home", status: "lost", conflict: true, restorable: true, note: "Overlaps another volume found here, so only one of them can be current. Check which holds your files before choosing." },
      { offset: 760000000000, len: 9000000000, fs: "exFAT", label: "", status: "covered", conflict: false, restorable: false, note: "Its space now belongs to partition 3 (Linux filesystem). Recover its files instead." } ],
    partitions_plan: { id: "lost-partitions", title: "Put back 1 lost partition(s)", problem: "The partition table does not list: NTFS, 499.9 GB. The volume(s) are still on the drive.", fix: "Add the volume(s) to the existing GPT. Only the partition table is written; the volumes and their files are not touched.", severity: "critical", writes: [{ offset: 1024, what: "primary GPT partition list", len: 16384, bytes_changed: 71 }, { offset: 512, what: "primary GPT header (LBA 1)", len: 512, bytes_changed: 8 }] },
    partitions_restore: "D:\\Undo\\diskwitness-repair-1782000000-lost-partitions.json",
    raid_find: { stored: true, problems: [], options: [ { title: 'RAID 5 "nas:2"', level: "RAID 5", layout: "left-symmetric", size: 8001000000000, notes: ["disk 3 of 3 is missing"], config: { diskwitness_raid: 1, level: "5", chunk: 65536, layout: "left-symmetric", members: [ { path: "\\\\.\\PhysicalDrive1", offset: 0, size: 4000500000000 }, { path: "D:\\nas\\disk2.img", offset: 0, size: 4000500000000 }, null ] } } ] },
    raid_save: null,
    bitlocker_find: [ { kind: "BitLocker", offset: 122683392, length: 499900000256, label: "OFFICE-PC C: 2026/03/02", method: "XTS-AES-128", protectors: ["tpm", "recovery_key"], recovery_ids: ["1A2B3C4D-0000-4000-8000-1234567890AB"], error: null } ],
    bitlocker_unlock: [ { offset: 122683392, error: null } ],
    bitlocker_lock: 1, snapshot_show: null,
    snapshots_in: [ { number: 1, volume: 1048576, id: "1", created: 1790000000, size: 499900000256, shown: false }, { number: 2, volume: 1048576, id: "2", created: 1791000000, size: 499900000256, shown: true } ],
    snapshots_search: [ { number: 1, volume: 1048576, id: "1", created: 1790000000, size: 499900000256, shown: false, complete: 100 }, { number: 2, volume: 1048576, id: "3", created: 1789000000, size: 499900000256, shown: true, deleted: true, complete: 83, note: "some of it was overwritten after it was deleted" } ],
    surface_scan: { size: 5e11, done: 5e11, bad: [[2.1e11, 1048576], [2.2e11, 4096]], slow: [[2.3e11, 5242880]], average_ms: 7.4, worst_ms: 2210, cells: Array.from({ length: 600 }, (_, i) => (i === 252 || i === 264 ? 3 : i === 276 ? 2 : 1)) },
    capacity_test: { verdict: "fake", claimed: 2e12, real: 32e9, wraps: true, tested: 512, failed: 470, restored: true, journal: "D:\\Journals\\diskwitness-repair-1-capacity.json" },
    repair_check: [
      { id: "gpt-primary", title: "Restore the primary GPT from its backup", problem: "The primary GPT partition table at the start of the disk is missing or damaged, so Windows and macOS may show the disk as empty or uninitialised.", fix: "Rebuild it from the intact backup copy at the end of the disk (128 partition slot(s)). Partitions and files are not touched.", severity: "critical", writes: [{ offset: 512, what: "primary GPT header (LBA 1)", len: 512, bytes_changed: 92 }] },
      { id: "boot-ntfs@1048576", title: "Restore the NTFS boot sector of partition 2 “Data”", problem: "The NTFS boot sector of partition 2 “Data” (999.0 GB) is damaged, so Windows shows it as RAW and offers to format it. Do not format it.", fix: "Copy NTFS's own backup boot sector (the last sector of the volume) over the damaged one. The MFT and files are not touched.", severity: "critical", writes: [{ offset: 1048576, what: "NTFS boot sector of partition 2 “Data”", len: 512, bytes_changed: 498 }] },
      { id: "gpt-backup", title: "Rebuild the backup GPT", problem: "The backup GPT at the end of the disk is missing or damaged.", fix: "Write a fresh backup copy from the intact primary table.", severity: "advisory", writes: [{ offset: 1000204885504, what: "backup GPT header (LBA 1953525167)", len: 512, bytes_changed: 92 }] },
    ],
    case_current: { dir: "D:\\Cases\\0042", problem: null, seal: "c09d97678ed59b52b8fa97052d126faf73de5b72d150a9a25706a7cc88e645f5", details: { number: "2026/0042", examiner: "A. Example", agency: "Example Unit", description: "Sample data", created: "2026-12-22T09:00:00Z" }, events: [
      { seq: 1, time: "2026-12-22T09:00:00Z", action: "case opened", detail: "case.json SHA-256 5b1f…", hash: "" }, { seq: 2, time: "2026-12-22T09:04:10Z", action: "keyword search finished", detail: "2 match(es)", hash: "" } ] },
    evidence_search: { truncated: false, unreadable: [], opened: 212, closed: ["/scans/old-contract.pdf"], hits: [
      { offset: 73400320, word: "account-7731", encoding: "text", context: "….transfer to ACCOUNT-7731 tonight….", file: "/office/letter.txt", deleted: true },
      { offset: 98112004, word: "account-7731", encoding: "utf-16", context: "ref account-7731 paid", file: null, deleted: false } ] },
    ai_status: { supported: true, ready: !/ai-setup/.test(location.hash), folder: "C:\\Users\\Ann\\AppData\\Local\\DiskWitness\\ai", missing: 3377266127 },
    ai_ask: { safety: "Stop using the drive that lost files: anything new written to it can destroy them. Save recovered files to a different drive.", answer: "Your drive is starting to fail. It has already replaced 1,840 damaged areas and has more it cannot read.\n\nStop using it now. Make a full copy first, then recover your files from the copy.", next_steps: [{ tool: "image", why: "Copy the drive once, before it gets worse." }, { tool: "undelete", why: "Then look for your files in the copy." }] },
    ai_sort: { cancelled: false, failed: 0, files: [ { path: "D:\\Recovered\\file0001.docx", kind: "invoice or receipt", summary: "Invoice 7731 from Thabo Plumbing to Ann Smith for R4,250, due 30 June 2026." }, { path: "D:\\Recovered\\file0002.txt", kind: "medical", summary: "Blood test results for Ann Smith, sent to Dr Naidoo." }, { path: "D:\\Recovered\\img01.jpg", kind: "photo or picture", summary: "" } ] },
    ai_find: [0],
    evidence_activity: { total: 3, failed: [], cancelled: false, counts: [["web", 1], ["download", 0], ["usb", 1], ["program", 0], ["file", 0], ["photo", 1], ["system", 0]], rows: [
      { kind: "web", time: 1782000000, user: "Ann", what: "https://example.org/page", detail: "Example page", source: "/Users/Ann/AppData/Local/Google/Chrome/User Data/Default/History", deleted: false },
      { kind: "usb", time: 1781990000, user: "", what: "SanDisk Ultra USB Device", detail: "last connected, serial 4C530001", source: "/Windows/System32/config/SYSTEM", deleted: false },
      { kind: "photo", time: null, user: "Ann", what: "beach.jpg", detail: "taken 2026-07-01 12:30:00 (camera clock), at -33.918861, 18.423300, with Canon EOS R5", source: "/Users/Ann/Pictures/beach.jpg", deleted: true } ] },
    evidence_timeline: { total: 2, cancelled: false, rows: [ { time: 1782000000, what: "modified", path: "/office/letter.txt", size: 18032, deleted: true, fs: "NTFS" }, { time: 1781990000, what: "created", path: "/office/normal.docx", size: 50000, deleted: false, fs: "NTFS" } ] },
    evidence_hashes: { flagged: 1, known: 214, failed: [], cancelled: false, rows: [ { flagged: true, path: "/office/tool.exe", deleted: true, sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad" } ] },
    evidence_verify: { size: 67108864, info: { case_number: "CASE-9", evidence_number: "ITEM-1", description: "disk", examiner: "Tester", notes: "", segments: 4, stored_md5: "900150983cd24fb0d6963f7d28e17f72", stored_sha1: null }, result: { md5: "900150983cd24fb0d6963f7d28e17f72", sha1: "a9993e364706816aba3e25717850c26c9cd0d89d", matches: true, damaged: [] } },
    disk_info: { source: "", size: 1000204886016, scheme: "GPT", warnings: [], bare_filesystem: null, gpt_primary_ok: true, gpt_backup_ok: true, partitions: [ { index: 1, type_name: "EFI System", name: "", offset: 1048576, length: 104857600, filesystem: { kind: "FAT32" } }, { index: 2, type_name: "Microsoft basic data", name: "Data", offset: 122683392, length: 999900000256, filesystem: { kind: "NTFS" } } ] },
    disk_health: [
      { device: "\\\\.\\PhysicalDrive0", model: "Samsung SSD 990 PRO 1TB", serial: "S6Z1NJ0W", media: "SSD", bus: "NVMe", size: 1000204886016, reported: "Healthy", temperature_c: 41, power_on_hours: 2210, wear_percent: 2, reallocated_sectors: null, pending_sectors: null, uncorrectable_errors: 0, verdict: "good", reasons: [], source: "Windows storage reliability counters" },
      { device: "\\\\.\\PhysicalDrive1", model: "WDC WD10EZEX", serial: "WCC6Y0", media: "HDD", bus: "SATA", size: 1000204886016, reported: "Warning", temperature_c: 47, power_on_hours: 38120, wear_percent: null, reallocated_sectors: 14, pending_sectors: 3, uncorrectable_errors: 2, verdict: "failing", reasons: ["The drive reports \"Warning\".", "3 sector(s) are waiting to be remapped (unstable).", "Image this disk to another drive now and recover from the image. Every extra read can make it worse."], source: "Windows storage reliability counters" },
    ],
    fs_scan: { cancelled: false, volumes: [{ offset: 1048576, fs: "NTFS", label: "Data", files: 4, error: null }], entries: [
      { id: 0, fs: "NTFS", volume_offset: 1048576, path: "/Users/Anna/Pictures/Holiday 2024/IMG_2041.jpg", name: "IMG_2041.jpg", size: 4211002, is_dir: false, deleted: true, modified: 1719832200, created: 1719832200, intact_percent: 100, chance: "excellent", note: null },
      { id: 1, fs: "NTFS", volume_offset: 1048576, path: "/Users/Anna/Documents/Budget 2025.xlsx", name: "Budget 2025.xlsx", size: 88210, is_dir: false, deleted: true, modified: 1730000000, created: 1729000000, intact_percent: 100, chance: "excellent", note: null },
      { id: 2, fs: "NTFS", volume_offset: 1048576, path: "/Users/Anna/Videos/birthday.mp4", name: "birthday.mp4", size: 512000000, is_dir: false, deleted: true, modified: 1700000000, created: 1700000000, intact_percent: 62, chance: "partial", note: "some clusters are now used by other files" },
      { id: 3, fs: "NTFS", volume_offset: 1048576, path: "/$Orphan/report-final.docx", name: "report-final.docx", size: 30122, is_dir: false, deleted: true, modified: 1712000000, created: 1712000000, intact_percent: 100, chance: "good", note: null },
    ] },
    list_sources: [
      { path: "\\\\.\\PhysicalDrive0", kind: "disk", title: "Samsung SSD 990 PRO 1TB", detail: "Disk 0 · SCSI · 3 partition(s)", size: 1000204886016 },
      { path: "\\\\.\\PhysicalDrive1", kind: "disk", title: "SanDisk Ultra USB 3.0", removable: true, detail: "Disk 1 · USB · 1 partition(s)", size: 30752000000 },
      { path: "\\\\.\\C:", mount: "C:\\", kind: "volume", title: "Local Disk (C:)", detail: "NTFS · 212.4 GB free", size: 998000000000 },
      { path: "\\\\.\\E:", mount: "E:\\", kind: "volume", title: "BACKUP (E:)", detail: "exFAT · 18.2 GB free", size: 30700000000 },
    ],
  };
  if (cmd in M) return M[cmd];
  throw "Preview mode: run inside the DiskWitness app to use this.";
}
