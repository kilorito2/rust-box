const KEY = "rustbox-panel";
const main = document.getElementById("main");
const side = document.getElementById("side");
const dialog = document.getElementById("dialog");
let state = null;   // last response from /api/state
let shown = "";     // what was drawn, to avoid redrawing if nothing changed
let folder = "";    // folder open in Files
let search = "";
let wizard = "";    // role chosen in the wizard
let lastDir = "";   // the folder of a device that is being linked again
let history14 = null; // changes per day, for the chart
let backTo = 0;      // moment chosen in Go back; 0 = none yet
let backFolder = "";
let wentBack = null; // what was just done there, to be able to undo it

// --- Utilities

// Names come from other devices: all text goes in as text, never as HTML.
function h(tag, props = {}, ...children) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) {
    if (k === "class") el.className = v;
    else if (k.startsWith("on")) el.addEventListener(k.slice(2), v);
    else if (k in el && k !== "list") el[k] = v;
    else el.setAttribute(k, v);
  }
  el.append(...children.flat(3).filter((c) => c !== null && c !== undefined && c !== false));
  return el;
}

// Like h, for drawings.
function s(tag, props = {}, ...children) {
  const el = document.createElementNS("http://www.w3.org/2000/svg", tag);
  for (const [k, v] of Object.entries(props)) el.setAttribute(k, v);
  el.append(...children.flat(3).filter(Boolean));
  return el;
}
const drawings = {
  home: "M4 4h6v6H4zM14 4h6v6h-6zM4 14h6v6H4zM14 14h6v6h-6z",
  files: "M3.5 7a2 2 0 0 1 2-2h3.7l2 2.2h7.3a2 2 0 0 1 2 2V17a2 2 0 0 1-2 2h-13a2 2 0 0 1-2-2z",
  back: "M4.500 12a7.500 7.500 0 1 0 2.300-5.400M4.500 4.500v3.700h3.700M12 8v4.300l3 1.800",
  phone: "M8 3.500h8a1.500 1.500 0 0 1 1.500 1.500v14a1.500 1.500 0 0 1-1.500 1.500H8A1.500 1.500 0 0 1 6.500 19V5A1.500 1.500 0 0 1 8 3.500zM11 17.500h2",
  trash: "M4.5 7h15M10 11v5.5M14 11v5.5M6.5 7l.8 11.2a1.5 1.5 0 0 0 1.5 1.3h6.4a1.5 1.5 0 0 0 1.5-1.3L17.5 7M9 7V4.500h6V7",
  devices: "M4.5 5h15a1 1 0 0 1 1 1v9a1 1 0 0 1-1 1h-15a1 1 0 0 1-1-1V6a1 1 0 0 1 1-1zM9 20h6M12 16v4",
  settings: "M4 8h8M16.5 8H20M4 16h3.500M12 16h8M14.2 5.800a2.2 2.2 0 1 0 0 4.4 2.2 2.2 0 0 0 0-4.400zM9.8 13.800a2.2 2.2 0 1 0 0 4.4 2.2 2.2 0 0 0 0-4.400z",
  search: "M10.8 4.500a6.3 6.3 0 1 0 0 12.6 6.3 6.3 0 0 0 0-12.600zM15.4 15.400l4.1 4.1",
  menu: "M5.5 5h13a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2h-13a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2zM9.5 5v14",
  sheet: "M7 3.500h6.500L18 8v11a1.5 1.5 0 0 1-1.5 1.500H7A1.5 1.5 0 0 1 5.5 19V5A1.5 1.5 0 0 1 7 3.500zM13.5 3.500V8H18",
  auto: "M12 4a8 8 0 1 0 0 16 8 8 0 0 0 0-16zM12 4v16M12 8h6.500M12 12h8M12 16h6.5",
  light: "M12 8a4 4 0 1 0 0 8 4 4 0 0 0 0-8zM12 2.800v1.700M12 19.500v1.700M2.8 12h1.700M19.5 12h1.700M5.5 5.500l1.2 1.200M17.3 17.300l1.2 1.200M5.5 18.500l1.2-1.200M17.3 6.700l1.2-1.2",
  dark: "M20 14.300A8.3 8.3 0 0 1 9.7 4 8.3 8.3 0 1 0 20 14.300z",
  glass: "M12 3.500c3.3 3.6 5.8 6.9 5.8 10.200a5.8 5.8 0 0 1-11.6 0c0-3.3 2.5-6.6 5.8-10.200zM9.3 14.200a2.8 2.8 0 0 0 2.5 2.7",
};
const icon = (name) => s("svg", { class: "icon", viewBox: "0 0 24 24", "aria-hidden": "true" }, s("path", { d: drawings[name] }));

const dateFormat = new Intl.DateTimeFormat("en-US", { dateStyle: "medium", timeStyle: "short" });
const when = (v) => dateFormat.format(new Date(v));
const plural = (n, one, many) => `${n.toLocaleString("en-US")} ${n === 1 ? one : many}`;
function size(n) {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 1024 && i < units.length - 1) { n /= 1024; i++; }
  return n.toLocaleString("en-US", { maximumFractionDigits: i ? 1 : 0 }) + " " + units[i];
}
const base = (p) => p.slice(p.lastIndexOf("/") + 1);

let noticeTimer;
function notice(text, bad = false) {
  clearTimeout(noticeTimer);
  document.getElementById("notice").replaceChildren(h("p", { class: bad ? "bad" : "" }, text));
  noticeTimer = setTimeout(() => document.getElementById("notice").replaceChildren(), bad ? 9000 : 4000);
}

class Closed extends Error {}
class Locked extends Error {}

async function api(method, route, body) {
  let res;
  try {
    res = await fetch(route, { method, headers: { "X-Rustbox-Panel": localStorage.getItem(KEY) ?? "" }, body: body && JSON.stringify(body) });
  } catch {
    throw new Closed("The program is closed. Open it again from the Start menu.");
  }
  const data = await res.json().catch(() => ({ error: "Unexpected response from the program." }));
  if (res.status === 401) throw new Locked(data.error);
  if (!res.ok) throw new Error(data.error);
  return data;
}
const get = (route, params) => api("GET", route + (params ? "?" + new URLSearchParams(params) : ""));
const post = (route, body = {}) => api("POST", route, body);
const sentence = (t) => t ? t[0].toUpperCase() + t.slice(1) + (/[.?!]$/.test(t) ? "" : ".") : "";

// act disables the button while it works and shows the error if something fails.
const act = (fn) => async (ev) => {
  const btn = ev?.currentTarget;
  if (btn) btn.disabled = true;
  try {
    await fn(ev);
  } catch (err) {
    notice(sentence(err.message), true);
  } finally {
    if (btn) btn.disabled = false;
  }
};
const button = (text, fn, cls = "") => h("button", { type: "button", class: cls, onclick: act(fn) }, text);

function confirmBox(title, text, yes, fn, danger = true) {
  dialog.replaceChildren(h("h2", {}, title), h("p", {}, text), h("div", { class: "actions" },
    h("button", { type: "button", onclick: () => dialog.close() }, "Cancel"),
    button(yes, async () => { await fn(); dialog.close(); }, danger ? "danger" : "main")));
  dialog.showModal();
}

// Where the files are encrypted end to end the server is nobody's computer, so any device
// can link others, unlink them and empty the trash.
const manages = () => Boolean(state.host || state.vault);

// The recovery key, to write it down. It's only shown when asked for.
async function showKey() {
  const { key } = await post("/api/recovery-key");
  const box = h("textarea", { readOnly: true, value: key, "aria-label": "Recovery key" });
  dialog.replaceChildren(h("h2", {}, "Recovery key"),
    h("p", {}, state.vault
      ? "Your files leave this device already encrypted with this key, and the server never gets it. Your linked devices have it. If you lose them all, only this key can open what is on the server."
      : "Earlier versions and deleted files are stored encrypted, and this computer opens them on its own. If Windows is reinstalled or you move the main copy to another computer, only this key can open them."),
    h("div", { class: "code" }, box),
    h("p", { class: "hint" }, `Print it or keep it in a password manager, not only on this computer. Nobody can recover it for you, and anyone who has it can read ${state.vault ? "your files" : "the main copy"}.`),
    h("div", { class: "actions" }, button("Copy the key", async () => { await navigator.clipboard.writeText(key); notice("Key copied."); }),
      button("I saved it", async () => { await post("/api/settings", { keySaved: true }); dialog.close(); notice("Setting saved."); await refresh(); }, "main")));
  dialog.showModal();
}

let typedKey = ""; // survives a redraw
function lockedStore() {
  const vault = Boolean(state.vault);
  const key = h("textarea", { id: "recovery", value: typedKey, spellcheck: false, autocomplete: "off", oninput: () => { typedKey = key.value; } });
  return h("section", { class: "warning" },
    h("h2", {}, "The recovery key is needed"),
    h("p", {}, vault
      ? "This computer can't read the key of your files anymore. It can happen after reinstalling Windows or resetting its password. The files in your folder are still there, but they don't sync until you type it."
      : "This computer can't open the main copy, which is encrypted. It happens after reinstalling Windows or copying the folder from another computer. The files in your folder are still there and work as usual."),
    h("label", { htmlFor: "recovery" }, "Recovery key"), key,
    h("div", { class: "actions" }, button(vault ? "Use this key" : "Open the main copy", async () => { await post("/api/recover", { code: key.value }); typedKey = ""; notice(vault ? "Your files sync again." : "The main copy is open again."); await refresh(); }, "main")),
    h("p", { class: "soft small" }, vault
      ? "Any of your other devices shows it in Settings. You can also disconnect this one in Settings and link it again with a code created on another device."
      : "If you don't have it, disconnect this device in Settings and set it up again, choosing another place for the main copy. Your current files are kept, but not the earlier versions or the trash."));
}

const open = (what, path = "") => post("/api/open", { what, path });
const download = async (path, version = 0) => { location.href = (await post("/api/download", { path, version })).url; };

// Two-tone title: the important part and, muted, what completes it.
const title = (text, extra, cls = "") => h("h1", { class: cls }, text, extra && h("span", {}, " " + extra));

// Each device always has the same color, in the list and in the chart.
const devices = () => [...(state.server?.devices ?? [])].sort((a, b) => a.id - b.id);
const tone = (name) => { const i = devices().findIndex((d) => d.name === name); return i < 0 ? "tone-x" : "tone-" + i % 6; };
const dot = (name, on = true) => h("span", { class: `dot ${tone(name)} ${on ? "" : "off"}` });

// --- Wizard

function folderField(id, label, value, hint) {
  const input = h("input", { type: "text", id, value, required: true, spellcheck: false });
  return [h("label", { htmlFor: id }, label),
    h("div", { class: "with-button" }, input, state.canPickFolder && button("Choose…", async () => {
      const { path } = await post("/api/pick-folder", { start: input.value });
      if (path) input.value = path;
    })),
    h("p", { class: "hint" }, hint)];
}
const keepOptions = [[0, "Forever"], [30, "30 days"], [90, "90 days"], [365, "1 year"]];
const keepSelect = (id, value) => h("select", { id }, keepOptions.some(([d]) => d === value) ? [] : h("option", { value }, `${value} days`),
  keepOptions.map(([d, t]) => h("option", { value: d, selected: d === value }, t)));

function setupView() {
  const s = state.suggest;
  if (!wizard) {
    return [h("h1", {}, "Where will your files live?"),
      h("p", {}, "Rust Box keeps one folder identical on all your devices. One of them stores the main copy, and the others connect to it."),
      h("div", { class: "choice" },
        h("button", { type: "button", onclick: () => { wizard = "host"; draw(true); } },
          h("strong", {}, "On this device"), "It's the first one you're setting up. Pick the one that stays on the longest: the others sync while it's on."),
        h("button", { type: "button", onclick: () => { wizard = "member"; draw(true); } },
          h("strong", {}, "On another device I already have"), "You already installed Rust Box on another computer, or set up a server, and want to add this one. You'll need a code.")),
    ];
  }
  const isHost = wizard === "host";
  const failure = h("div", { role: "alert" });
  const form = h("form", { onsubmit: act(async (ev) => {
    ev.preventDefault();
    const v = (id) => form.querySelector("#" + id)?.value ?? "";
    const submit = form.querySelector("button.main");
    submit.disabled = true;
    submit.textContent = isHost ? "Getting ready…" : "Connecting…";
    failure.replaceChildren();
    try {
      await post("/api/setup", { role: wizard, dir: v("dir"), name: v("name").trim(), dataDir: v("data"), code: v(isHost ? "key" : "code"), key: v("secret"), keepDays: Number(v("keep")) });
      wizard = "";
      location.hash = "#home";
      await refresh();
    } catch (err) { // stays visible: it explains what to check
      failure.replaceChildren(h("p", { class: "warning" }, sentence(err.message)));
      if (!isHost && err.message.includes("recovery key")) form.querySelector("details").open = true;
      failure.scrollIntoView({ block: "nearest" });
    } finally {
      submit.disabled = false;
      submit.textContent = isHost ? "Start" : "Connect";
    }
  }) });
  form.append(...[
    !isHost && [h("label", { htmlFor: "code" }, "Link code"),
      h("textarea", { id: "code", required: true, spellcheck: false, autocomplete: "off" }),
      h("p", { class: "hint" }, "On the device that stores the files, go to Devices and choose \"Link another device\". Both have to be on the same network. If it's a server, it shows the code when it starts.")],
    folderField("dir", "Folder to sync", lastDir || s.dir, "If it doesn't exist, it's created. If it already has files, they join the others: nothing is deleted."),
    h("label", { htmlFor: "name" }, "Name of this device"),
    h("input", { type: "text", id: "name", value: s.name, required: true, maxLength: 40 }),
    isHost && [h("label", { htmlFor: "keep" }, "Keep deleted files and earlier versions"), keepSelect("keep", 0),
      h("p", { class: "hint" }, "After that time they are removed automatically to free up space. You can change this later."),
      h("details", {}, h("summary", {}, "Advanced options"),
        folderField("data", "Where to store the main copy", s.dataDir, "It usually takes a bit less than your files, plus what changes in each version. Choose another disk if this one is short on space."),
        h("label", { htmlFor: "key" }, "Recovery key"),
        h("textarea", { id: "key", spellcheck: false, autocomplete: "off" }),
        h("p", { class: "hint" }, "Only if you chose a main copy that already exists and comes from another computer."))],
    !isHost && h("details", {}, h("summary", {}, "I have a recovery key"),
      h("label", { htmlFor: "secret" }, "Recovery key"),
      h("textarea", { id: "secret", spellcheck: false, autocomplete: "off" }),
      h("p", { class: "hint" }, "Only for files that are encrypted end to end, when the code comes from the server and not from one of your devices.")),
    h("div", { class: "actions" }, h("button", { class: "main" }, isHost ? "Start" : "Connect"),
      h("button", { type: "button", onclick: () => { wizard = ""; draw(true); } }, "Back")),
    failure,
  ].flat(3).filter(Boolean));
  return [title(isHost ? "Store the files on this device" : "Add this device"), form];
}

// --- Home

function headline() {
  const { sync } = state;
  if (state.paused) return ["Paused", "Changes on this device aren't sent or received until you resume."];
  switch (sync.phase) {
    case "ok": return [sync.problems.length ? "Almost up to date" : "Up to date", "This device has the latest changes."];
    case "syncing": return ["Syncing", sync.total ? `${sync.done.toLocaleString("en-US")} of ${sync.total.toLocaleString("en-US")}. ${sync.current}` : ""];
    case "offline": return ["Offline", "Can't reach the device that stores the files. Check that it's on and connected to the network. You can keep working: changes are sent when it comes back."];
    case "held": return ["Waiting for your answer", "Many files changed at once on this device, so nothing is sent or received until you decide."];
    case "unlinked": return ["This device was unlinked", "Your files are still here, but they no longer sync. To add it back, get a new code from the device that stores the files."];
    case "error": return ["Syncing stopped", sentence(sync.error)];
    default: return ["Checking the folder", sync.total ? `${sync.done.toLocaleString("en-US")} of ${sync.total.toLocaleString("en-US")}. ${sync.current}` : "The first time can take a while if there are many files."];
  }
}

const seen = (d) => d.name === state.device ? "this device" : d.isConnected ? "connected" : "last seen " + when(d.lastSeen);

const verb = (e) => e.isDeleted ? "deleted" : e.version === 1 ? "added" : "changed";

function homeView() {
  const { sync, server, host, vault } = state;
  const [head, text] = headline();
  const busy = !state.paused && ["syncing", "starting"].includes(sync.phase);
  return [
    title(head, "", ["error", "unlinked", "held"].includes(sync.phase) && !state.paused ? "alarm" : ""),
    text && h("p", { class: "soft" }, text),
    busy && sync.total > 0 && h("progress", { max: sync.total, value: sync.done, "aria-label": "Progress" }),
    state.isFolderMissing && !state.paused && missingFolder(),
    sync.held && !state.paused && heldBox(sync.held),
    h("div", { class: "actions" },
      !state.isFolderMissing && button("Open the folder", () => open("sync"), "main"),
      sync.phase === "unlinked" ? button("Link it again", async () => {
        lastDir = state.dir;
        await post("/api/disconnect");
        wizard = "member";
        await refresh();
      }) : button(state.paused ? "Resume" : "Pause", async () => { await post("/api/pause", { paused: !state.paused }); await refresh(); }),
      !state.paused && sync.phase !== "unlinked" && button("Sync now", async () => { await post("/api/sync"); notice("Looking for changes."); })),
    blockedBox(),
    sync.problems.length > 0 && h("section", { class: "warning" },
      h("h2", {}, plural(sync.problems.length, "file not synced", "files not synced")),
      h("ul", { class: "plain-list" }, sync.problems.slice(0, 20).map((p) => h("li", {}, h("strong", {}, p.path), ": " + p.reason))),
      h("p", { class: "soft small" }, "It will be retried automatically.")),
    (host ?? vault)?.needsKey && lockedStore(),
    (vault ? !vault.needsKey && !vault.isKeySaved : host?.storedBytes > 0 && !host.isKeySaved) && h("section", { class: "callout" },
      h("h2", {}, "Save your recovery key"),
      h("p", {}, vault
        ? "Your files are encrypted before they leave your devices, and the server can't read them. Keep their key somewhere safe: if you lose all your devices, nobody can recover the files without it."
        : "The main copy is encrypted. Keep its key somewhere safe, in case you ever have to reinstall Windows."),
      h("div", { class: "actions" }, button("See the key", showKey))),
    host && host.freeBytes >= 0 && host.freeBytes < 5 * 1024 ** 3 && h("section", { class: "warning" },
      h("h2", {}, "Running out of space"),
      h("p", {}, `The disk that stores the files has ${size(host.freeBytes)} free. Empty the trash, or go to Settings and keep versions for less time.`)),
    server && [
      server.activity.length > 0 && h("div", { class: "cards" }, cards()),
      chart(),
      h("h2", {}, "Latest changes"),
      server.activity.length
        ? h("div", { class: "table" }, h("table", {}, h("tbody", {}, server.activity.slice(0, 12).map((e) =>
            h("tr", {}, h("td", { class: "path event" }, dot(e.client), `${e.client} ${verb(e)} `, h("strong", {}, e.path)), h("td", { class: "date" }, when(e.modifiedAt)))))))
        : h("p", { class: "empty" }, "No files yet. Open the folder and put something in it: it shows up on all your devices."),
    ],
  ];
}

function cards() {
  const { server, host } = state;
  const list = devices(), on = list.filter((d) => d.isConnected || d.name === state.device).length;
  const away = list.length - on;
  const day = (n) => (history14?.rows ?? []).filter((r) => r.day === today() - n).reduce((t, r) => t + r.changed + r.deleted, 0);
  const now = day(0), before = day(1);
  const number = (n) => n.toLocaleString("en-US");
  const card = (name, value, note, good, ...more) => h("section", { class: "card" }, h("h2", {}, name), h("p", { class: "figure" }, value), h("p", { class: "note" + (good ? " good" : "") }, note), more);
  return [
    card("Files in your folder", number(server.fileCount), size(server.totalBytes) + (host?.freeBytes >= 0 ? `, ${size(host.freeBytes)} left` : ""), false, folderArt()),
    card("Connected devices", h("span", {}, String(on), h("small", {}, ` of ${list.length}`)), away ? plural(away, "off or offline", "off or offline") : list.length > 1 ? "all connected" : "link another one", !away && list.length > 1),
    history14 && card("Changes today", number(now), before ? `${number(before)} yesterday` : "none yesterday", false),
  ];
}

const folderArt = () => s("svg", { class: "art", viewBox: "0 0 200 150", "aria-hidden": "true" },
  s("g", { transform: "rotate(-9 90 90)" }, s("rect", { class: "art-back", x: 52, y: 22, width: 84, height: 104, rx: 9 }), s("path", { class: "art-line", d: "M66 44h44M66 58h56M66 72h36" })),
  s("g", { transform: "rotate(5 120 90)" }, s("rect", { class: "art-mid", x: 82, y: 18, width: 84, height: 104, rx: 9 }), s("path", { class: "art-line", d: "M96 40h52M96 54h38" })),
  s("path", { class: "art-front", d: "M34 70a9 9 0 0 1 9-9h38l12 13h76a9 9 0 0 1 9 10l-7 57a9 9 0 0 1-9 8H50a9 9 0 0 1-9-8z" }),
  s("path", { class: "art-cloud", d: "M93 124a11 11 0 0 1 1-22 16 16 0 0 1 30-3 12.5 12.5 0 0 1 2 25z" }));

// --- Chart: added and changed files go up, deleted ones go down

const DAYS = 14;
const zone = () => -new Date().getTimezoneOffset();
const today = () => Math.floor((Date.now() + zone() * 60000) / 86400000);
const dayName = new Intl.DateTimeFormat("en-US", { day: "numeric", month: "short", timeZone: "UTC" });

// Smooth curve through every point that never invents peaks or dips below zero
// between two days (Fritsch-Carlson monotone interpolation).
function curve(p) {
  const n = p.length, slope = [], m = [];
  for (let i = 0; i < n - 1; i++) slope.push((p[i + 1][1] - p[i][1]) / (p[i + 1][0] - p[i][0]));
  for (let i = 0; i < n; i++) {
    const a = slope[i - 1], b = slope[i];
    m.push(a === undefined || b === undefined || a * b <= 0 ? 0 : 2 * a * b / (a + b));
  }
  let d = `M${p[0]}`;
  for (let i = 0; i < n - 1; i++) {
    const w = (p[i + 1][0] - p[i][0]) / 3;
    d += `C${p[i][0] + w},${p[i][1] + m[i] * w} ${p[i + 1][0] - w},${p[i + 1][1] - m[i + 1] * w} ${p[i + 1]}`;
  }
  return d;
}

function step(top) { // round spacing that gives two to four lines
  const unit = 10 ** Math.floor(Math.log10(Math.max(top, 1)));
  return Math.max(1, [0.25, 0.5, 1, 2].map((k) => k * unit).find((k) => top / k <= 4) ?? 5 * unit);
}

let chartDrawn = false;
function chart() {
  const rows = history14?.rows ?? [];
  if (!rows.length) return null;
  const first = today() - DAYS + 1, days = Array.from({ length: DAYS }, (_, i) => first + i);
  const name = (d) => dayName.format(d * 86400000);
  const known = devices().map((d) => d.name), order = (c) => (known.indexOf(c) + 1) || Infinity;
  const lines = [...new Set(rows.map((r) => r.client))].sort((a, b) => order(a) === order(b) ? 0 : order(a) - order(b)).map((client) => {
    const of = (key) => days.map((d) => rows.find((r) => r.client === client && r.day === d)?.[key] ?? 0);
    return { client, tone: tone(client), up: of("changed"), down: of("deleted") };
  });
  const sum = (key) => lines.reduce((t, l) => t + l[key].reduce((a, b) => a + b, 0), 0);
  const ups = sum("up"), downs = sum("down");
  const peak = (key) => Math.max(...lines.flatMap((l) => l[key]));

  // Both halves share a scale: a deletion measures the same as a change.
  const gap = step(Math.max(peak("up"), peak("down")));
  const above = Math.max(1, Math.ceil(peak("up") / gap)), below = Math.ceil(peak("down") / gap);
  const width = Math.max(280, Math.min(main.clientWidth - 2 * parseFloat(getComputedStyle(main).paddingLeft), 1120) - 42); // 42: card border and padding
  const left = 52, right = 14, row = 46, band = 34, top = 12;
  const zero = top + above * row, mirror = zero + band, height = mirror + (below ? below * row + 8 : 0);
  const x = (i) => left + i * (width - left - right) / (DAYS - 1);
  const y = (v) => zero - v / gap * row, z = (v) => mirror + v / gap * row;
  const tick = (py, v) => [s("line", { class: "grid", x1: left, x2: width - right, y1: py, y2: py }), s("text", { class: "tick", x: left - 12, y: py + 4, "text-anchor": "end" }, v.toLocaleString("en-US"))];
  const every = width < 560 ? 4 : 2;

  const guide = s("line", { class: "guide", y1: top, y2: height, visibility: "hidden" });
  const marks = s("g");
  const svg = s("svg", { class: "chart" + (chartDrawn ? "" : " fresh"), viewBox: `0 0 ${width} ${height}`, role: "img",
    "aria-label": `Changes per day and device over the last ${DAYS} days. The details are in the table that follows.` },
    Array.from({ length: above + 1 }, (_, i) => tick(y(i * gap), i * gap)),
    below > 0 && Array.from({ length: below + 1 }, (_, i) => tick(z(i * gap), i * gap)),
    days.map((d, i) => (DAYS - 1 - i) % every === 0 && s("text", { class: "tick", x: x(i), y: zero + 22, "text-anchor": i === DAYS - 1 ? "end" : "middle" }, name(d))),
    guide,
    lines.map((l) => l.down.some(Boolean) && s("path", { class: "line removed", pathLength: 1, d: curve(l.down.map((v, i) => [x(i), z(v)])) })),
    lines.map((l) => l.up.some(Boolean) && s("path", { class: "line " + l.tone, pathLength: 1, d: curve(l.up.map((v, i) => [x(i), y(v)])) })),
    marks);
  chartDrawn = true;

  const tip = h("div", { class: "tip", hidden: true });
  const plot = h("div", { class: "plot" }, svg, tip);
  plot.addEventListener("pointermove", (ev) => {
    const box = svg.getBoundingClientRect(), scale = box.width / width;
    const i = Math.max(0, Math.min(DAYS - 1, Math.round(((ev.clientX - box.left) / scale - left) / (width - left - right) * (DAYS - 1))));
    guide.setAttribute("x1", x(i)); guide.setAttribute("x2", x(i)); guide.setAttribute("visibility", "visible");
    const live = lines.filter((l) => l.up[i] || l.down[i]);
    marks.replaceChildren(...live.filter((l) => l.up[i]).map((l) => s("circle", { class: "mark " + l.tone, cx: x(i), cy: y(l.up[i]), r: 4 })));
    tip.replaceChildren(h("strong", {}, name(days[i])), ...(live.length ? live.map((l) => h("div", {}, dot(l.client), h("span", {}, l.client),
      h("b", {}, l.up[i].toLocaleString("en-US")), l.down[i] > 0 && h("small", {}, plural(l.down[i], "deletion", "deletions")))) : [h("div", {}, "No changes")]));
    tip.hidden = false;
    const px = x(i) * scale, over = px + tip.offsetWidth + 24 > box.width;
    tip.style.left = (over ? px - tip.offsetWidth - 14 : px + 14) + "px";
  });
  plot.addEventListener("pointerleave", () => { tip.hidden = true; guide.setAttribute("visibility", "hidden"); marks.replaceChildren(); });

  return h("section", { class: "card wide" }, h("h2", {}, `Changes in the last ${DAYS} days`), h("p", { class: "figure" }, ups.toLocaleString("en-US")),
    h("p", { class: "note" }, downs ? `${plural(downs, "deletion", "deletions")}, below in gray` : "no deletions"),
    lines.length > 1 && h("ul", { class: "legend" }, lines.map((l) => h("li", {}, dot(l.client), l.client))), plot,
    h("div", { class: "unseen" }, h("table", {}, h("caption", {}, "Changes per day and device"), head(["Day"], ["Device"], ["Added and changed"], ["Deleted"]),
      h("tbody", {}, rows.map((r) => h("tr", {}, h("td", {}, name(r.day)), h("td", {}, r.client), h("td", {}, String(r.changed)), h("td", {}, String(r.deleted))))))));
}

let historyFor = "", historyAt = 0;
async function loadHistory() {
  const key = `${state.server?.activity[0]?.seq} ${today()}`;
  if (!state.server || !["home", "back"].includes(current()) || key === historyFor || Date.now() - historyAt < 5000) return;
  historyAt = Date.now();
  try {
    history14 = await get("/api/history", { days: DAYS, offset: zone() });
    historyFor = key;
  } catch (err) {
    if (err instanceof Closed || err instanceof Locked) throw err;
    historyAt += 30000; // the main device may have an older version without this data: try once in a while
  }
}

// What happens when a program scrambles the files, or someone deletes a lot by mistake.
function heldBox(held) {
  const what = [held.changed && plural(held.changed, "file was changed", "files were changed"), held.deleted && plural(held.deleted, "file was deleted", "files were deleted")].filter(Boolean).join(" and ");
  const answer = async (choice, done) => { await post("/api/held", { what: choice }); notice(done); await refresh(); };
  const others = held.changed + held.deleted - held.examples.length;
  return h("section", { class: "warning" },
    h("h2", {}, sentence(what)),
    h("p", {}, "It could be something you did, a mistake, or a program that is damaging your files, such as ransomware. These changes haven't reached your other devices."),
    h("ul", { class: "plain-list" }, held.examples.map((path) => h("li", {}, h("strong", {}, path))), others > 0 && h("li", { class: "soft" }, `and ${others.toLocaleString("en-US")} more`)),
    h("div", { class: "actions" },
      button("Bring them back", () => confirmBox("Bring them back", "The files return to how they were on your other devices. What is in the folder now isn't lost: it goes to this device's trash. New files stay. If you didn't do this, first check this computer with an antivirus: a program that is still running would damage them again.", "Bring them back", async () => {
        await answer("undo", "Bringing the files back.");
        if (!held.sent) return;
        [backFolder, backTo] = ["", { to: held.before }]; // the ones that were already sent
        location.hash = "#back";
      }, false), "main"),
      button("It was me, send it", () => confirmBox("Send the changes", `On your other devices, ${what.replace("was ", "will be ").replaceAll("were ", "will be ")}. You can still go back in time later.`, "Send the changes", () => answer("send", "Sending the changes.")))),
    held.sent > 0 && h("p", { class: "small" }, `${plural(held.sent, "change", "changes")} had already been sent before this was noticed. If you bring the files back, the next step shows how to undo those too.`));
}

// Anyone who chose "Cancel" when Windows asked never sees that prompt again.
const blockedBox = () => state.host?.isBlocked && h("section", { class: "warning" },
  h("h2", {}, "Windows is blocking your other devices"),
  h("p", {}, "Windows Firewall won't let them connect to this one. To allow it, Windows will ask you to confirm as administrator."),
  h("div", { class: "actions" }, button("Allow connections", async () => {
    notice("Accept the Windows prompt. If you don't see it, it's the shield blinking on the taskbar.");
    await post("/api/unblock");
    for (let i = 0; i < 20 && state.host?.isBlocked; i++) { await new Promise((r) => setTimeout(r, 500)); await refresh(); }
    if (!state.host?.isBlocked) notice("Done: your other devices can connect now.");
  }, "main")));

function missingFolder() {
  const dir = h("div", {}, folderField("newdir", "Folder", state.dir, "The files are downloaded again. If you moved it, choose the new place."));
  return h("section", { class: "warning" }, h("h2", {}, `${state.dir} is missing`),
    h("p", {}, "If it's on an external disk, plug it in and it carries on by itself. If you deleted or moved it, say where to put it. Nothing was deleted on your other devices."),
    dir, h("div", { class: "actions" }, button("Use this folder", async () => { await post("/api/folder", { dir: dir.querySelector("input").value }); await refresh(); }, "main")));
}

// --- Files

const head = (...cells) => h("thead", {}, h("tr", {}, cells.map(([t, c]) => h("th", { class: c ?? "" }, t))));

async function filesView() {
  const list = await get("/api/files", search ? { q: search } : { folder });
  const go = (f) => { folder = f; search = document.querySelector("#find input").value = ""; draw(true); };
  const parts = folder ? folder.split("/") : [];
  const count = list.files.length + (list.hasMore ? "+" : "");
  return [search ? title("Results", count) : folder ? title(base(folder), count) : title("All files", state.server?.fileCount.toLocaleString("en-US")),
    (search || folder) &&
    h("div", { class: "crumbs" }, search
      ? [button("All files", () => go(""), "plain"), "/", h("span", {}, `"${search}"`)]
      : [button("All files", () => go(""), "plain"),
         parts.map((p, i) => ["/", i === parts.length - 1 ? h("span", {}, p) : button(p, () => go(parts.slice(0, i + 1).join("/")), "plain")])]),
    !search && h("div", { class: "actions" },
      state.host && [button("Open on a phone", () => phoneBox(folder, false)), button("Receive from a phone", () => phoneBox(folder, true))],
      button("Go back in time", () => { backFolder = folder; location.hash = "#back"; })),
    list.files.length ? h("div", { class: "table" }, h("table", {}, head(["Name"], ["Size", "num"], ["Modified", "date"], [""]),
      h("tbody", {}, list.files.map((f) => h("tr", {},
        h("td", { class: "path" + (f.isDir ? " folder" : "") }, icon(f.isDir ? "files" : "sheet"), f.isDir ? button((search ? f.path : base(f.path)), () => go(f.path)) : button(search ? f.path : base(f.path), () => download(f.path)),
          f.isDir && isSkipped(f.path) && h("span", { class: "tag" }, "not on this device")),
        h("td", { class: "num" }, f.isDir ? "" : size(f.size)),
        h("td", { class: "date" }, f.isDir ? "" : when(f.mtimeMs || f.modifiedAt)),
        h("td", { class: "end" }, state.host && button("Phone", () => phoneBox(f.path, false), "plain"), !f.isDir && button("Versions", () => versionsBox(f), "plain")))))))
      : h("p", { class: "empty" }, search ? "Nothing with that name." : "This folder is empty."),
    list.hasMore && h("p", { class: "hint" }, "There are more than shown here. Use the search to find the rest."),
  ];
}

async function versionsBox(f) {
  const { files } = await get("/api/versions", { path: f.path });
  dialog.replaceChildren(h("h2", {}, "Versions of " + base(f.path)),
    h("p", { class: "soft" }, "When you restore a version, the current one isn't lost: it stays in this list."),
    h("div", { class: "table" }, h("table", {}, h("tbody", {}, files.map((v, i) => h("tr", {},
      h("td", {}, when(v.modifiedAt), h("br"), h("span", { class: "soft small" }, `${v.client}${v.isDeleted ? ", deleted" : ""}${i === 0 ? ", current version" : ""}`)),
      h("td", { class: "num" }, size(v.size)),
      h("td", { class: "end" }, !v.isDeleted && button("Download", () => download(v.path, v.version), "plain"),
        i > 0 && !v.isDeleted && button("Restore", async () => { await post("/api/restore", { path: v.path, version: v.version }); dialog.close(); notice(`Restored ${base(v.path)}.`); await draw(true); }, "plain"))))))),
    h("div", { class: "actions" }, h("button", { type: "button", onclick: () => dialog.close() }, "Close")));
  dialog.showModal();
}

// Folders that this device doesn't keep, compared the way Windows compares names.
const plainKey = (p) => p.normalize("NFC").toLowerCase();
const isSkipped = (path, list = state.skip) => list.some((f) => (plainKey(path) + "/").startsWith(plainKey(f) + "/"));

// Chooses which folders this device keeps. What is inside each one is asked for when it's opened.
async function foldersBox() {
  let off = [...state.skip];
  const rows = []; // [path, checkbox, row]
  const paint = () => rows.forEach(([path, box, row]) => {
    const up = path.includes("/") && isSkipped(path.slice(0, path.lastIndexOf("/")), off);
    box.checked = !isSkipped(path, off);
    box.disabled = up;
    box.indeterminate = box.checked && off.some((f) => plainKey(f).startsWith(plainKey(path) + "/"));
    row.classList.toggle("off", !box.checked);
  });
  const branch = async (at) => {
    const { files } = await get("/api/files", { folder: at });
    return files.filter((f) => f.isDir).map((f) => {
      const box = h("input", { type: "checkbox", onchange: () => {
        off = off.filter((o) => !(plainKey(o) + "/").startsWith(plainKey(f.path) + "/"));
        if (!box.checked) off.push(f.path);
        paint();
      } });
      const inside = h("ul", { hidden: true }), name = base(f.path);
      const open = h("button", { type: "button", class: "plain opener", "aria-label": "Folders inside " + name, "aria-expanded": "false", onclick: act(async () => {
        if (!inside.childElementCount) {
          inside.replaceChildren(...await branch(f.path));
          if (!inside.childElementCount) inside.append(h("li", { class: "soft small" }, "No folders inside."));
          paint();
        }
        inside.hidden = !inside.hidden;
        open.setAttribute("aria-expanded", String(!inside.hidden));
      }) });
      const row = h("li", {}, h("div", {}, open, h("label", { class: "check" }, box, h("span", {}, name))), inside);
      rows.push([f.path, box, row]);
      return row;
    });
  };
  const top = await branch("");
  paint();
  dialog.replaceChildren(h("h2", {}, "Folders on this device"),
    h("p", { class: "soft" }, `Uncheck the ones you don't need here. They stop taking up space in ${state.dir}, and stay ${state.host ? "in the main copy and " : ""}on your other devices.`),
    top.length ? h("ul", { class: "tree" }, top) : h("p", {}, "There are no folders yet."),
    h("p", { class: "hint" }, "Whatever wasn't sent yet is sent first. You can bring them back whenever you want."),
    h("div", { class: "actions" }, h("button", { type: "button", onclick: () => dialog.close() }, "Cancel"),
      button("Save", async () => { await post("/api/settings", { skip: off }); dialog.close(); notice("Setting saved."); await refresh(); }, "main")));
  dialog.showModal();
}

// --- Phone: a link that opens by scanning it

const lasts = [[10, "10 minutes"], [60, "1 hour"], [1440, "24 hours"]];
// Waits for the server, which restarts when it starts accepting other devices.
async function whenReady(fn) {
  for (let i = 0; ; i++) {
    try { return await fn(); } catch (err) { if (i > 12) throw err; await new Promise((r) => setTimeout(r, 400)); }
  }
}

async function phoneBox(path, takes, minutes = 60) {
  if (!state.host.lan) {
    return confirmBox("Allow connections", "To open files on a phone, this computer has to accept connections from your network. They are always encrypted, and a phone only gets what you share with it. If Windows asks about network access, choose \"Allow\".", "Allow and continue", async () => {
      await post("/api/settings", { lan: true });
      await whenReady(() => post("/api/share", { path, what: takes ? "put" : "get", minutes }).then((link) => showLink(link, path, takes, minutes)));
      await refresh();
      return new Promise(() => {}); // the dialog already shows the link: it must not be closed
    }, false);
  }
  showLink(await post("/api/share", { path, what: takes ? "put" : "get", minutes }), path, takes, minutes);
  await refresh();
}

const drawCode = (qr) => s("svg", { viewBox: `-4 -4 ${qr.size + 8} ${qr.size + 8}`, role: "img", "aria-label": "Code to scan with the phone", "shape-rendering": "crispEdges" }, s("path", { d: qr.path }));

function showLink(link, path, takes, minutes) {
  const name = path ? base(path) : "all your files";
  const code = h("div", { class: "qr" });
  const address = h("textarea", { readOnly: true, "aria-label": "Address of the link" });
  const pick = (i) => {
    const { url, qr } = link.places[i];
    code.replaceChildren(drawCode(qr));
    address.value = url;
  };
  pick(0);
  dialog.replaceChildren(h("h2", {}, takes ? `Send files to ${path ? base(path) : "your folder"}` : `Open ${name} on a phone`),
    h("div", { class: "scan" }, code, h("div", {},
      h("ol", {}, h("li", {}, "Connect the phone to the same Wi-Fi as this computer."), h("li", {}, "Open its camera and point it at the code."),
        h("li", {}, "The browser will warn that it doesn't know this computer. It's expected, because no company vouches for your own computer: choose Advanced or Show details, and then continue.")),
      link.places.length > 1 && [h("label", { htmlFor: "place" }, "If it doesn't open, try another address"),
        h("select", { id: "place", onchange: (ev) => pick(Number(ev.target.value)) }, link.places.map((p, i) => h("option", { value: i }, p.host)))])),
    h("label", { htmlFor: "lasts" }, "It works for"),
    h("select", { id: "lasts", onchange: (ev) => act(async () => { await post("/api/unshare", { id: link.id }); await phoneBox(path, takes, Number(ev.target.value)); })() },
      lasts.map(([m, t]) => h("option", { value: m, selected: m === minutes }, t))),
    h("details", {}, h("summary", {}, "Copy the address instead"), h("div", { class: "code" }, address),
      button("Copy the address", async () => { await navigator.clipboard.writeText(address.value); notice("Address copied."); })),
    h("p", { class: "hint" }, `Whoever has it can ${takes ? "add files to that folder, but not see or change what is there" : `download ${path ? "what is shared here" : "everything in your folder"}, but not change it`}. It also ends if you close Rust Box.`),
    h("div", { class: "actions" }, button("Stop sharing", async () => { await post("/api/unshare", { id: link.id }); dialog.close(); notice("The link doesn't work anymore."); await refresh(); }, "danger"),
      h("button", { type: "button", class: "main", onclick: () => dialog.close() }, "Done")));
  if (!dialog.open) dialog.showModal();
}

const linksBox = () => state.host?.links.length > 0 && [h("h2", {}, "Open on phones"),
  h("ul", { class: "devices" }, state.host.links.map((l) => h("li", { class: "card" }, icon("phone"), h("strong", {}, l.path || "All files"),
    h("span", { class: "note" }, `${l.isTaking ? "receives files" : "can be downloaded"}, ${plural(l.minutesLeft, "minute", "minutes")} left`),
    button("Stop", async () => { await post("/api/unshare", { id: l.id }); notice("The link doesn't work anymore."); await refresh(); }, "plain danger"))))];

// --- Go back in time

const localTime = (ms) => new Date(ms - new Date(ms).getTimezoneOffset() * 60000).toISOString().slice(0, 16);
const HOUR = 3600000, STEP = HOUR / 4;

function backView() {
  const now = Date.now(), start = (today() - DAYS + 1) * 86400000 - zone() * 60000;
  const steps = Math.ceil((now - start) / STEP);
  const chosen = typeof backTo === "number" ? backTo : 0;
  const result = h("div", { "aria-live": "polite" });
  const slider = h("input", { type: "range", min: 0, max: steps, value: chosen ? Math.round((chosen - start) / STEP) : steps, "aria-label": `Moment, over the last ${DAYS} days` });
  const exact = h("input", { type: "datetime-local", id: "moment", max: localTime(now), value: localTime(chosen || now) });
  const label = h("p", { class: "figure" }, chosen ? when(chosen) : backTo ? "Just before the changes" : "Now");
  const choose = (ms, from) => {
    backTo = Math.min(ms, Date.now());
    label.textContent = when(backTo);
    if (from !== slider) slider.value = Math.round((backTo - start) / STEP);
    if (from !== exact) exact.value = localTime(backTo);
    act(() => preview(result))();
  };
  slider.addEventListener("input", () => { label.textContent = when(start + slider.value * STEP); });
  slider.addEventListener("change", () => choose(start + slider.value * STEP, slider));
  exact.addEventListener("change", () => { const ms = new Date(exact.value).getTime(); if (ms) choose(ms, exact); });
  const quick = [["1 hour ago", HOUR], ["Yesterday", 24 * HOUR], ["A week ago", 7 * 24 * HOUR]];
  if (backTo) act(() => preview(result))();
  return [title(backFolder ? base(backFolder) : "Your folder", "at another time"),
    h("p", {}, "See how everything was at any moment, and put it back that way on all your devices. Nothing is lost: it's added to the history, so you can also undo it."),
    backFolder && h("p", {}, "Only inside ", h("strong", {}, backFolder), ". ", button("Use the whole folder", () => { backFolder = ""; return draw(true); }, "plain")),
    wentBack && undoBox(),
    h("section", { class: "card wide when" }, h("h2", {}, "As it was on"), label, dayBars(), slider,
      h("div", { class: "actions" }, quick.map(([t, ms]) => button(t, () => choose(Date.now() - ms))), h("span", { class: "or" }, h("label", { htmlFor: "moment" }, "Exact time"), exact))),
    result];
}

// Under each day, how much changed: that's where a mistake shows.
function dayBars() {
  const rows = history14?.rows ?? [], first = today() - DAYS + 1;
  const totals = Array.from({ length: DAYS }, (_, i) => rows.filter((r) => r.day === first + i).reduce((t, r) => [t[0] + r.changed, t[1] + r.deleted], [0, 0]));
  const top = Math.max(1, ...totals.map(([a, b]) => a + b)), tall = (n) => n && Math.max(2, n / top * 56);
  return h("div", { class: "days", "aria-hidden": "true" }, totals.map(([changed, deleted], i) => h("div", { title: `${dayName.format((first + i) * 86400000)}: ${plural(changed, "change", "changes")}, ${plural(deleted, "deletion", "deletions")}` },
    s("svg", { viewBox: "0 0 20 60", preserveAspectRatio: "none" }, s("rect", { class: "gone", x: 3, width: 14, y: 60 - tall(deleted), height: tall(deleted) }), s("rect", { class: "kept", x: 3, width: 14, y: 60 - tall(deleted) - tall(changed), height: tall(changed) })),
    h("small", {}, (DAYS - 1 - i) % 2 ? "" : dayName.format((first + i) * 86400000)))));
}

const undoBox = () => h("section", { class: "callout" }, h("h2", {}, "You went back in time"),
  h("p", {}, summary(wentBack.totals, true), " Your devices are updating."),
  h("div", { class: "actions" }, button("Undo it", async () => {
    const { before, after, folder } = wentBack;
    await post("/api/go-back", { to: before, upto: after, path: folder });
    wentBack = null; backTo = 0;
    notice("Everything is as it was before."); await draw(true);
  }), button("Done", () => { wentBack = null; return draw(true); })));

function summary(t, done) {
  const parts = [t.recovered && plural(t.recovered, "deleted file", "deleted files") + (done ? " came back" : " would come back"),
    t.reverted && plural(t.reverted, "file", "files") + (done ? " returned to an earlier version" : " would return to an earlier version"),
    t.removed && plural(t.removed, "newer file", "newer files") + (done ? " went to the trash" : " would go to the trash")].filter(Boolean);
  const text = parts.length > 1 ? parts.slice(0, -1).join(", ") + " and " + parts.at(-1) : parts[0] ?? (done ? "Nothing had to change" : "Everything was the same as now");
  return text + "." + (t.lost ? ` ${plural(t.lost, "file stays", "files stay")} as now, because that version isn't kept anymore.` : "") + (t.kept ? ` ${plural(t.kept, "file was", "files were")} left alone, because something newer is in the same place.` : "");
}

let looking = 0;
async function preview(place) {
  const turn = ++looking;
  place.replaceChildren(h("p", { class: "soft" }, "Looking…"));
  let m;
  try {
    m = await get("/api/moment", { ...(typeof backTo === "number" ? { at: Math.floor(backTo) } : backTo), folder: backFolder });
  } catch (err) {
    if (turn === looking) place.replaceChildren(h("p", { class: "empty" }, err.message.includes("unexpected response") ? "The device that stores the files has an earlier version of Rust Box. Update it to go back in time." : sentence(err.message)));
    return;
  }
  if (turn !== looking) return;
  const t = m.totals, any = t.recovered + t.reverted + t.removed;
  const files = m.differences.filter((d) => !d.now.isDir || (d.was && !d.was.isDir));
  const what = (d) => d.isLost ? "stays as it is" : !d.was || d.was.isDir ? "goes to the trash" : d.now.isDeleted || d.now.isDir ? "comes back" : "returns to an earlier version";
  const all = files.length, total = any + t.lost;
  place.replaceChildren(...[h("h2", {}, "What would change"), h("p", {}, summary(t)),
    any > 0 && h("div", { class: "actions" }, button("Go back to this moment", () => confirmBox("Go back to this moment", `${summary(t)} It happens on all your devices, and you can undo it.`, "Go back", async () => {
      const done = await post("/api/go-back", { to: m.to, upto: m.upto, path: backFolder });
      wentBack = { ...done, folder: backFolder };
      backTo = 0;
      notice("Done. Your devices are updating.");
      await draw(true);
      main.scrollTo(0, 0);
    }, false), "main")),
    all > 0 && h("div", { class: "table" }, h("table", {}, head(["File"], ["What happens", "what"], ["Last change", "date"]), h("tbody", {}, files.slice(0, 200).map((d) =>
      h("tr", {}, h("td", { class: "path" }, icon("sheet"), d.now.path), h("td", { class: "what" + (d.isLost ? " soft" : "") }, what(d)), h("td", { class: "date" }, when(d.now.modifiedAt))))))),
    total > Math.min(all, 200) && h("p", { class: "hint" }, `And ${(total - Math.min(all, 200)).toLocaleString("en-US")} more.`)].filter(Boolean));
}

// --- Trash

async function trashView() {
  const { files, hasMore } = await get("/api/trash");
  const total = files.reduce((n, f) => n + f.size, 0);
  const wipe = async (body, done) => { const r = await post("/api/trash/empty", body); notice(r.freedBytes > 0 ? `${done} ${size(r.freedBytes)} freed.` : done); await draw(true); };
  const restore = async (f) => post("/api/restore", { path: f.path, version: f.version });
  return [title(files.length ? "Deleted files" : "Nothing deleted", files.length ? files.length.toLocaleString("en-US") + (hasMore ? "+" : "") : ""),
    h("p", {}, "Whatever is deleted on any of your devices stays here. ", state.host
      ? state.keepDays ? `It's removed automatically after ${state.keepDays} days.` : "It isn't removed until you decide to."
      : state.vault ? "You can remove it for good from any of them. The server may also have a time limit." : "To remove it for good, use the device that stores the files."),
    files.length ? [
      h("div", { class: "actions" },
        button("Restore all", () => confirmBox("Restore all", `${plural(files.length, "file goes", "files go")} back to the folder (${size(total)}).`, "Restore all", async () => {
          let failed = 0;
          for (const f of files) await restore(f).catch(() => failed++);
          notice(failed ? `Couldn't restore ${plural(failed, "file", "files")}.` : "Everything was restored.", failed > 0);
          await draw(true);
        }, false)),
        manages() && button("Empty the trash", () => confirmBox("Empty the trash", `This permanently removes ${hasMore ? "all deleted files" : plural(files.length, "file", "files")} and their earlier versions. It can't be undone.`, "Remove forever", () => wipe({ all: true }, "The trash is empty now.")), "danger")),
      h("div", { class: "table" }, h("table", {}, head(["File"], ["Size", "num"], ["Deleted", "date"], [""]),
        h("tbody", {}, files.map((f) => h("tr", {}, h("td", { class: "path" }, f.path, h("br"), h("span", { class: "soft small" }, "Deleted by " + f.client)),
          h("td", { class: "num" }, size(f.size)), h("td", { class: "date" }, when(f.modifiedAt)),
          h("td", { class: "end" }, button("Restore", async () => { await restore(f); notice(`Restored ${base(f.path)}.`); await draw(true); }, "plain"),
            manages() && button("Remove", () => confirmBox("Remove forever", `${f.path} is removed with all its versions. It can't be undone.`, "Remove forever", () => wipe({ path: f.path }, "Removed.")), "plain danger")))))))]
      : h("p", { class: "empty" }, "The trash is empty."),
    h("p", { class: "hint" }, "This device also keeps its own copy of whatever other devices deleted. ", button("Open that folder", () => open("trash"), "plain")),
  ];
}

// --- Devices

async function newCode() {
  const { code, qr, minutes } = await post("/api/invite");
  const box = h("textarea", { readOnly: true, value: code, "aria-label": "Link code" });
  dialog.replaceChildren(h("h2", {}, "Link another device"),
    h("div", { class: "scan" }, h("div", { class: "qr" }, drawCode(qr)), h("div", {},
      h("h3", {}, "A phone"), h("p", {}, "Install Rust Box for Android, choose \"Scan the code\" and point it here, with the phone on the same Wi-Fi as the computer that stores the files."),
      h("h3", {}, "A computer"), h("p", {}, "Install Rust Box, choose \"On another device I already have\" and paste this code. ", state.vault ? "It carries the key of your files: send it through something private, like a password manager or an encrypted chat, not by email." : "You can send it to yourself by chat or email."))),
    h("div", { class: "code" }, box),
    h("p", { class: "hint" }, `It works for one device and expires in ${minutes === 60 ? "an hour" : minutes + " minutes"}. Don't share it with anyone else: it gives access to all your files${state.vault ? ", and the key in it doesn't expire" : ""}.`),
    h("div", { class: "actions" }, h("button", { type: "button", onclick: () => dialog.close() }, "Done"),
      button("Copy the code", async () => { await navigator.clipboard.writeText(code); notice("Code copied."); }, "main")));
  dialog.showModal();
}

function devicesView() {
  const { host, server, vault } = state;
  const link = () => vault || host.lan ? newCode() : confirmBox("Allow other devices to connect",
    "This device will accept connections from your network, always encrypted and only from the ones you link. If Windows asks about network access, choose \"Allow\".", "Allow and create the code", async () => {
      await post("/api/settings", { lan: true });
      await whenReady(newCode);
      await refresh();
      return new Promise(() => {}); // the dialog already shows the code: it must not be closed
    }, false);
  const list = devices(), on = list.filter((d) => d.isConnected || d.name === state.device).length;
  return [title(server ? plural(on, "connected", "connected") : "Offline", server && `of ${list.length}`),
    h("p", {}, host ? "This device stores the main copy. The others sync while it's on."
      : vault ? "The files are on a server that can't read them: only these devices have the key." : "To add or remove devices, use the one that stores the files."),
    blockedBox(),
    manages() && h("div", { class: "actions" }, button("Link another device", link, "main")),
    server ? h("ul", { class: "devices" }, list.map((d) => h("li", { class: "card" }, dot(d.name, d.isConnected || d.name === state.device), h("strong", {}, d.name), h("span", { class: "note" }, seen(d)),
        manages() && d.name !== state.device && button("Unlink", () => confirmBox(`Unlink ${d.name}`,
          "It stops syncing right away. The files it already has stay on that device" + (vault ? ", and so does their key." : "."), "Unlink", async () => { await post("/api/devices/remove", { id: d.id }); notice(`${d.name} was unlinked.`); await refresh(); }), "plain danger"))))
      : h("p", { class: "empty" }, "Can't reach the device that stores the files."),
    host && [h("h2", {}, "Phones"), h("p", {}, "Any phone can open a link by scanning a code, without installing anything."),
      h("div", { class: "actions" }, button("Receive photos or files", () => phoneBox("", true)), button("Open my files on a phone", () => phoneBox("", false)))],
    linksBox(),
  ];
}

// --- Settings

function settingsView() {
  const { host, vault } = state;
  const save = (body, done) => act(async () => { await post("/api/settings", body()); notice(done); await refresh(); });
  const keep = keepSelect("keep", state.keepDays);
  keep.addEventListener("change", () => {
    const days = Number(keep.value);
    const apply = async () => { await post("/api/settings", { keepDays: days }); notice("Setting saved."); await refresh(); };
    if (days && (!state.keepDays || days < state.keepDays)) {
      confirmBox("Keep for less time", `Deleted files and versions older than ${keepOptions.find(([d]) => d === days)[1]} are removed right now${host ? "" : " from this device's trash"}. It can't be undone.`, "Change and remove the old ones", apply);
      dialog.addEventListener("close", () => { shown = ""; draw(); }, { once: true });
    } else act(apply)();
  });
  const pub = host && h("input", { type: "text", id: "pub", value: host.publicHost, placeholder: "home.example.net:" + host.port, spellcheck: false });
  return [title(state.device, "Rust Box " + state.version),
    h("fieldset", { class: "themes" }, h("legend", {}, "Appearance"), themes.map(([id, name]) => h("label", {},
      h("input", { type: "radio", name: "theme", value: id, checked: theme.get() === id, onchange: () => pickTheme(id) }),
      h("span", { class: "sample sample-" + id, "aria-hidden": "true" }, h("i"), h("i"), h("i")), name))),
    state.autostart !== null && h("label", { class: "check" }, h("input", { type: "checkbox", checked: state.autostart, onchange: (ev) => save(() => ({ autostart: ev.target.checked }), "Setting saved.")() }), "Open Rust Box when the computer starts"),
    h("label", { class: "check" }, h("input", { type: "checkbox", checked: !state.neverHold, onchange: (ev) => save(() => ({ neverHold: !ev.target.checked }), "Setting saved.")() }), "Ask before sending when many files change or disappear at once"),
    h("p", { class: "hint" }, "It stops ransomware or a mistake on this device from reaching the others. It isn't an antivirus: keep one."),
    h("label", { htmlFor: "keep" }, host ? "Keep deleted files and earlier versions" : "Keep in this device's trash"), keep,
    h("h2", {}, "This device"),
    h("p", {}, "Synced folder: ", h("strong", {}, state.dir),
      host && [h("br"), "Main copy: ", h("strong", {}, host.dataDir), host.storedBytes !== null && `, ${size(host.storedBytes)}`, host.freeBytes >= 0 && ` (${size(host.freeBytes)} free on the disk)`]),
    host && [h("p", { class: "hint" }, "The main copy is compressed and encrypted, and what repeats is stored only once. The files in your synced folder stay as they are, so that any program can open them: to protect those too, turn on device encryption in Windows."),
      host.storedBytes !== null && h("div", { class: "actions" }, button("See the recovery key", showKey))],
    h("p", {}, "On this device: ", h("strong", {}, state.skip.length ? "everything except " + new Intl.ListFormat("en-US").format(state.skip.length > 4 ? [...state.skip.slice(0, 3), `${state.skip.length - 3} more folders`] : state.skip) : "every folder")),
    h("div", { class: "actions" }, button("Choose folders", foldersBox)),
    vault && [h("p", { class: "hint" }, "Your files are encrypted end to end: they leave this device already encrypted, with their names, and the server can't read them. It does see how much they take up, how many there are and when they change. The files in your synced folder stay as they are, so that any program can open them."),
      !vault.needsKey && h("div", { class: "actions" }, button("See the recovery key", showKey))],
    host && [h("h2", {}, "Connection"),
      h("label", { class: "check" }, h("input", { type: "checkbox", checked: host.lan, onchange: (ev) => save(() => ({ lan: ev.target.checked }), ev.target.checked ? "Other devices can connect now." : "This device stopped accepting connections.")() }), "Allow other devices to connect"),
      h("details", { open: host.publicHost !== "" }, h("summary", {}, "Connect from outside home"),
        h("p", {}, "The simplest way is to install a VPN such as Tailscale or WireGuard on both devices: the code already includes those addresses. If you open port ", h("strong", {}, String(host.port)), " on your router instead, type your public address here so it goes in the codes."),
        h("label", { htmlFor: "pub" }, "Public address"),
        h("div", { class: "with-button" }, pub, button("Save", async () => { await post("/api/settings", { publicHost: pub.value.trim() }); notice("Address saved. It will go in the next codes."); await refresh(); })))],
    h("h2", {}, "Program"),
    h("p", { class: "hint" }, "It only looks for new versions when you ask, on its GitHub page."),
    h("div", { class: "actions" }, button("Look for a new version", lookForUpdate), button("See the logs", () => open("logs")),
      button("Close Rust Box", () => confirmBox("Close Rust Box", host ? "No device syncs until you open it again." : "This device doesn't sync until you open it again.", "Close", async () => { await post("/api/quit"); })),
      button("Disconnect this device", () => confirmBox("Disconnect this device", host
        ? `Your devices stop syncing and you'll have to link them again. No files are deleted: they stay in ${state.dir}, and the main copy in ${host.dataDir}.`
        : `It stops syncing. No files are deleted: they stay in ${state.dir}.`, "Disconnect", async () => { await post("/api/disconnect"); location.hash = "#home"; await refresh(); }), "danger")),
  ];
}

// Looks for a newer version, only when somebody asks.
async function lookForUpdate() {
  const { version, page } = await post("/api/newest");
  if (!version) return notice("You already have the newest version.");
  const close = h("button", { type: "button", onclick: () => dialog.close() }, "Not now");
  const link = h("a", { href: page, target: "_blank", rel: "noreferrer" }, "See what's new");
  const bar = h("progress", { max: 100, value: 0, hidden: true, "aria-label": "Download" });
  const text = h("p", { role: "status" }, `You have ${state.version}. `, link);
  const go = button("Update", async () => {
    bar.hidden = false;
    text.replaceChildren("Downloading it from GitHub…");
    const watch = setInterval(async () => { const now = await get("/api/state").catch(() => null); if (now?.updating) bar.value = now.updating; }, 500);
    try {
      await post("/api/update");
      bar.hidden = true;
      go.remove();
      close.remove();
      text.replaceChildren("Installing it. Rust Box closes and opens again by itself.");
    } catch (err) {
      bar.hidden = true;
      text.replaceChildren(sentence(err.message), " ", link);
      throw err;
    } finally { clearInterval(watch); }
  }, "main");
  dialog.replaceChildren(h("h2", {}, `Version ${version} is available`), text, bar,
    h("div", { class: "actions" }, close, state.canUpdate ? go : h("a", { class: "button", href: page, target: "_blank", rel: "noreferrer" }, "Go to the download")));
  dialog.showModal();
}

// --- Drawing

// --- Appearance and sidebar

const theme = window.rustboxTheme; // theme.js, which runs before anything is drawn
const themes = [["auto", "Automatic"], ["light", "Light"], ["dark", "Dark"], ["glass", "Glass"]];
function pickTheme(id) {
  theme.set(id);
  drawSide(true);
  if (state && current() === "settings" && state.role) for (const el of main.querySelectorAll("[name=theme]")) el.checked = el.value === id;
}

const sections = [["home", "Home"], ["files", "Files"], ["back", "Go back"], ["trash", "Trash"], ["devices", "Devices"], ["settings", "Settings"]];
let sideShown = "";
function drawSide(force = false) {
  const view = current(), list = devices();
  const key = JSON.stringify([view, state.device, list.map((d) => [d.name, d.isConnected, d.lastSeen])]);
  if (!force && (key === sideShown || pressing)) return;
  sideShown = key;
  document.getElementById("sections").replaceChildren(...sections.map(([id, name]) =>
    h("a", { href: "#" + id, title: name, ...(id === view && { "aria-current": "page" }) }, icon(id), h("span", {}, name))));
  document.querySelector("#sections [aria-current]")?.scrollIntoView({ block: "nearest", inline: "nearest" }); // in a narrow window they don't all fit
  document.getElementById("machines").replaceChildren(...(list.length ? [h("p", { class: "group" }, "Your devices"), h("ul", {}, list.map((d) => {
    const on = d.isConnected || d.name === state.device;
    return h("li", { title: `${d.name}, ${seen(d)}` }, dot(d.name, on), h("span", {}, d.name), h("small", {}, d.name === state.device ? "this one" : on ? "" : "away"));
  }))] : []));
  document.getElementById("theme").replaceChildren(...themes.map(([id, name]) =>
    h("button", { type: "button", title: name, "aria-label": "Theme: " + name.toLowerCase(), "aria-pressed": String(theme.get() === id), onclick: () => pickTheme(id) }, icon(id))));
}

const views = { home: homeView, files: filesView, back: backView, trash: trashView, devices: devicesView, settings: settingsView };
const current = () => { const v = location.hash.slice(1); return views[v] ? v : "home"; };
let drawing = 0;

// A redraw between pressing and releasing the button would swallow the click.
let pressing = false;
addEventListener("pointerdown", () => { pressing = true; }, true);
for (const end of ["pointerup", "pointercancel"]) addEventListener(end, () => setTimeout(() => { pressing = false; }), true);

// After redrawing, the keyboard focus stays on the same control.
const controls = () => [...main.querySelectorAll("a, button, input, select, textarea, summary")];
const label = (el) => el && el.tagName + el.id + el.textContent;

async function draw(force = false) {
  const setup = state.role === "";
  const view = setup ? "wizard" : current();
  // Files and Trash are requested on entering or when something changed on the server.
  const last = state.server?.activity[0]?.seq;
  const key = JSON.stringify([view, setup ? wizard : view === "files" ? [folder, search, last, state.host?.lan, state.skip] : view === "back" ? [backFolder, wentBack, history14] : view === "trash" ? [last, state.keepDays] : view === "home" ? [state, history14] : state]);
  if (!force && key === shown) return;
  // Never overwrite what the person is typing.
  if (!force && shown.startsWith(`["${view}"`) && main.contains(document.activeElement) && document.activeElement.matches("input[type=text], input[type=search], input[type=range], input[type=datetime-local], textarea, select")) return;
  const turn = ++drawing;
  const moved = !shown.startsWith(`["${view}"`);
  let content;
  try {
    content = await (setup ? setupView : views[view])();
  } catch (err) {
    if (err instanceof Closed || err instanceof Locked) throw err;
    content = [h("h1", {}, view[0].toUpperCase() + view.slice(1)), h("p", { class: "empty" }, sentence(err.message))];
  }
  if (turn !== drawing) return; // something else was requested in the meantime
  if (!force && pressing) return; // it gets redrawn next time around
  const at = controls().indexOf(document.activeElement), had = label(controls()[at]);
  shown = key;
  side.hidden = setup;
  document.body.classList.toggle("alone", setup);
  if (!setup) drawSide(true);
  main.replaceChildren(...[content].flat(4).filter(Boolean));
  if (!setup) main.prepend(h("p", { class: "place" }, icon(view), sections.find(([id]) => id === view)[1]));
  if (!moved && at >= 0 && label(controls()[at]) === had) controls()[at].focus({ preventScroll: true });
  if (moved) { main.focus({ preventScroll: true }); main.scrollTo(0, 0); }
}

function stopped(title, text) {
  shown = "";
  side.hidden = true;
  document.body.classList.add("alone");
  if (dialog.open) dialog.close();
  main.replaceChildren(h("h1", {}, title), h("p", {}, text));
}

let timer;
async function refresh() {
  clearTimeout(timer);
  let delay = 1500;
  try {
    state = await get("/api/state");
    // Things that change constantly and aren't shown would force a full redraw,
    // losing the chart details the person is looking at.
    delete state.sync.lastOk;
    if (state.host?.freeBytes > 0) state.host.freeBytes = Math.floor(state.host.freeBytes / 2 ** 27) * 2 ** 27;
    if (state.host?.storedBytes > 0) state.host.storedBytes = Math.ceil(state.host.storedBytes / 2 ** 20) * 2 ** 20;
    for (const d of state.server?.devices ?? []) if (d.isConnected || d.name === state.device) d.lastSeen = "";
    await loadHistory();
    if (state.role) drawSide();
    await draw();
  } catch (err) {
    if (err instanceof Locked) stopped("Open the panel from the program", "For security, this page only works if you come in from the Rust Box icon, in the Start menu or next to the clock.");
    else if (err instanceof Closed) stopped("Rust Box is closed", "Open it again from the Start menu. This page comes back by itself.");
    else notice(sentence(err.message), true);
    delay = 4000;
  }
  if (!document.hidden) timer = setTimeout(refresh, delay);
}

async function start() {
  const code = new URLSearchParams(location.hash.slice(1)).get("c");
  if (code) {
    history.replaceState(null, "", "/");
    try {
      const res = await fetch("/api/enter", { method: "POST", body: JSON.stringify({ code }) });
      if (res.ok) localStorage.setItem(KEY, (await res.json()).key);
    } catch { /* refresh explains what's going on */ }
  }
  const find = document.getElementById("find"), q = find.querySelector("input");
  find.prepend(icon("search"));
  find.addEventListener("submit", (ev) => {
    ev.preventDefault();
    search = q.value.trim();
    if (current() === "files") draw(true).catch(refresh); else location.hash = "#files";
  });
  q.addEventListener("input", () => { if (!q.value && search) { search = ""; draw(true).catch(refresh); } });
  addEventListener("keydown", (ev) => {
    if ((ev.ctrlKey || ev.metaKey) && ev.key.toLowerCase() === "k" && !side.hidden) { ev.preventDefault(); root.classList.remove("slim"); q.select(); q.focus(); }
  });
  const root = document.documentElement, slim = document.getElementById("slim");
  slim.append(icon("menu"));
  slim.addEventListener("click", () => { root.classList.toggle("slim"); localStorage.setItem("rustbox-sidebar", root.classList.contains("slim") ? "slim" : ""); });
  addEventListener("hashchange", () => {
    if (location.hash.startsWith("#c=")) return location.reload(); // a new link opened in this same tab
    if (location.hash !== "#files") { search = q.value = ""; } else if (!search) folder = "";
    if (state) draw(true).then(refresh, refresh);
  });
  let resized; // the chart is drawn to fit the space it has
  new ResizeObserver(() => { clearTimeout(resized); resized = setTimeout(() => { if (state?.role && current() === "home") draw(true).catch(refresh); }, 150); }).observe(main);
  document.addEventListener("visibilitychange", () => { if (!document.hidden) refresh(); });
  await refresh();
}
start();
