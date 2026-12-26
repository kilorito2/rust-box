const $ = (id) => document.getElementById(id);
const main = $("main"), sheet = $("sheet"), viewer = $("viewer");

// --- Utilities

// Names come from other devices: all text goes in as text, never as HTML.
function h(tag, props = {}, ...children) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) {
    if (v === undefined || v === null) continue;
    if (k === "class") el.className = v;
    else if (k.startsWith("on")) el.addEventListener(k.slice(2), v);
    else if (k in el) el[k] = v;
    else el.setAttribute(k, v);
  }
  el.append(...children.flat(3).filter((c) => c !== null && c !== undefined && c !== false));
  return el;
}
const drawings = {
  files: "M3.5 7a2 2 0 0 1 2-2h3.700l2 2.200h7.300a2 2 0 0 1 2 2V17a2 2 0 0 1-2 2h-13a2 2 0 0 1-2-2z",
  kept: "M8 3.500h8a1.500 1.500 0 0 1 1.500 1.500v14a1.500 1.500 0 0 1-1.500 1.500H8A1.500 1.500 0 0 1 6.500 19V5A1.500 1.500 0 0 1 8 3.500zM12 8v6M9.500 11.700L12 14.200l2.500-2.500",
  recent: "M4.500 12a7.500 7.500 0 1 0 2.300-5.400M4.500 4.500v3.700h3.700M12 8v4.300l3 1.800",
  settings: "M4 8h8M16.500 8H20M4 16h3.500M12 16h8M14.200 5.800a2.200 2.200 0 1 0 0 4.400 2.200 2.200 0 0 0 0-4.400zM9.800 13.800a2.200 2.200 0 1 0 0 4.400 2.200 2.200 0 0 0 0-4.400z",
  search: "M10.800 4.500a6.300 6.300 0 1 0 0 12.600 6.300 6.300 0 0 0 0-12.600zM15.400 15.400l4.100 4.100",
  back: "M19 12H5M11 6l-6 6 6 6",
  close: "M6 6l12 12M18 6L6 18",
  more: "M12 5.500v.01M12 12v.01M12 18.500v.01",
  add: "M12 5v14M5 12h14",
  grid: "M4.500 4.500h6v6h-6zM13.500 4.500h6v6h-6zM4.500 13.500h6v6h-6zM13.500 13.500h6v6h-6z",
  list: "M4 6.500h16M4 12h16M4 17.500h16",
  trash: "M4.500 7h15M10 11v5.500M14 11v5.500M6.500 7l.8 11.200a1.500 1.500 0 0 0 1.500 1.300h6.400a1.500 1.500 0 0 0 1.500-1.300L17.500 7M9 7V4.500h6V7",
  open: "M13 5h6v6M19 5l-8 8M10 5H6.500A1.500 1.500 0 0 0 5 6.500v11A1.500 1.500 0 0 0 6.500 19h11a1.500 1.500 0 0 0 1.500-1.500V14",
  share: "M17 8.500a2.500 2.500 0 1 0 0-5 2.500 2.500 0 0 0 0 5zM7 14.500a2.500 2.500 0 1 0 0-5 2.500 2.500 0 0 0 0 5zM17 20.500a2.500 2.500 0 1 0 0-5 2.500 2.500 0 0 0 0 5zM9.200 10.800l5.600-3.300M9.200 13.200l5.600 3.300",
  save: "M12 4.500v10M8 11l4 4 4-4M5 19.500h14",
  rename: "M4.500 19.500l1-4L16 5a1.800 1.800 0 0 1 3 3L8.500 18.500z",
  move: "M3.500 7a2 2 0 0 1 2-2h3.700l2 2.200h7.300a2 2 0 0 1 2 2V17a2 2 0 0 1-2 2h-13a2 2 0 0 1-2-2zM9 13h6M12.700 10.700L15 13l-2.300 2.300",
  photo: "M5.500 4.500h13a1.500 1.500 0 0 1 1.500 1.500v12a1.500 1.500 0 0 1-1.500 1.500h-13A1.500 1.500 0 0 1 4 18V6a1.500 1.500 0 0 1 1.500-1.500zM4.500 17l4.500-5 3.500 3.700 2.500-2.700 4.500 4.500M15.500 9v.01",
  sheet: "M7 3.500h6.500L18 8v11a1.500 1.500 0 0 1-1.500 1.500H7A1.500 1.500 0 0 1 5.500 19V5A1.500 1.500 0 0 1 7 3.500zM13.500 3.500V8H18",
  check: "M5 12.500l4.500 4.500L19 7.500",
  offline: "M4 4l16 16M8.500 6.300A7 7 0 0 1 18.600 11 4.300 4.300 0 0 1 19.500 18M15.500 19H7a4.500 4.500 0 0 1-.9-8.900",
  play: "M8 5.500l10 6.500-10 6.500z",
};
function icon(name) {
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg"), path = document.createElementNS("http://www.w3.org/2000/svg", "path");
  svg.setAttribute("class", "icon");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("aria-hidden", "true");
  path.setAttribute("d", drawings[name]);
  if (name === "more") path.setAttribute("stroke-width", "3");
  svg.append(path);
  return svg;
}
const round = (name, label, fn) => h("button", { type: "button", class: "round", "aria-label": label, onclick: fn }, icon(name));
const button = (text, fn, cls = "") => h("button", { type: "button", class: "button " + cls, onclick: act(fn) }, text);

const time = new Intl.DateTimeFormat("en-US", { timeStyle: "short" }), day = new Intl.DateTimeFormat("en-US", { month: "short", day: "numeric" });
const full = new Intl.DateTimeFormat("en-US", { dateStyle: "medium" }), exact = new Intl.DateTimeFormat("en-US", { dateStyle: "medium", timeStyle: "short" });
function when(ms) {
  if (!ms) return "";
  const d = new Date(ms), now = new Date();
  if (d.toDateString() === now.toDateString()) return time.format(d);
  return (d.getFullYear() === now.getFullYear() ? day : full).format(d);
}
const plural = (n, one, many) => `${n.toLocaleString("en-US")} ${n === 1 ? one : many}`;
function size(n) {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 1024 && i < units.length - 1) { n /= 1024; i++; }
  return n.toLocaleString("en-US", { maximumFractionDigits: i ? 1 : 0 }) + " " + units[i];
}
const base = (p) => p.slice(p.lastIndexOf("/") + 1);
const parent = (p) => p.includes("/") ? p.slice(0, p.lastIndexOf("/")) : "";
const inside = (folder, name) => folder ? folder + "/" + name : name;
const sentence = (t) => t ? t[0].toUpperCase() + t.slice(1) + (/[.?!]$/.test(t) ? "" : ".") : "";
const extension = (p) => { const n = base(p), i = n.lastIndexOf("."); return i > 0 ? n.slice(i + 1).toLowerCase() : ""; };
const isPicture = (p) => ["jpg", "jpeg", "png", "gif", "webp", "heic", "heif", "bmp", "avif"].includes(extension(p));
const isVideo = (p) => ["mp4", "mov", "mkv", "webm", "3gp", "avi"].includes(extension(p));
const byName = new Intl.Collator("en", { numeric: true, sensitivity: "base" });
const picture = (e, large = false) => "picture?" + new URLSearchParams({ path: e.path, version: e.version, size: e.size, large: large ? 1 : 0 });

let noticeTimer;
function notice(text, bad = false) {
  clearTimeout(noticeTimer);
  $("notice").replaceChildren(h("p", { class: bad ? "bad" : "" }, text));
  noticeTimer = setTimeout(() => $("notice").replaceChildren(), bad ? 7000 : 3000);
}

// --- The phone and the computer

const waiting = new Map();
let calls = 0;
const call = (what, ask = {}) => new Promise((resolve, reject) => {
  const id = ++calls;
  waiting.set(id, { resolve, reject });
  window.Host.call(id, what, JSON.stringify(ask));
});
window.done = (id, ok, answer) => {
  const w = waiting.get(id);
  waiting.delete(id);
  if (ok) w?.resolve(answer);
  else w?.reject(new Error(answer));
};
const isOffline = (err) => /^can't reach the device/.test(err.message);

// Shows what went wrong, and keeps a button from being pressed twice.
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

// --- State

let app = null;          // what the phone says about itself
let tab = "files";
let folder = "";
let list = null;         // { files, hasMore, isOld, error }
let query = null;        // null = not searching
let chosen = new Set();  // paths, when choosing several
let picking = null;      // choosing a folder: { title, action, run }
let deep = "";           // a page inside a section: trash
let kept = new Map();
let shown = "";
let isGrid = localStorage.getItem("grid") === "1";
let sorting = localStorage.getItem("sort") ?? "name";

// The last lists are kept to look through them without a connection.
const memory = {
  all: () => { try { return JSON.parse(localStorage.getItem("lists")) ?? {}; } catch { return {}; } },
  get: (path) => memory.all()[path]?.files,
  put(path, files) {
    const all = memory.all();
    delete all[path];
    all[path] = { files: files.slice(0, 500) };
    const paths = Object.keys(all);
    for (const old of paths.slice(0, Math.max(0, paths.length - 40))) delete all[old];
    try { localStorage.setItem("lists", JSON.stringify(all)); } catch { localStorage.removeItem("lists"); }
  },
};

function arrange(files) {
  const by = sorting === "date" ? (a, b) => b.mtimeMs - a.mtimeMs : sorting === "size" ? (a, b) => b.size - a.size : () => 0;
  return [...files].sort((a, b) => b.isDir - a.isDir || (a.isDir ? 0 : by(a, b)) || byName.compare(a.path, b.path));
}

let turn = 0;
async function load(quiet = false) {
  if (!app?.isLinked || tab !== "files" || deep) return;
  const mine = ++turn, path = folder, text = query;
  if (!quiet) {
    const old = text === null && memory.get(path);
    list = old ? { files: old, isLoading: true } : null;
    draw();
  }
  let next;
  try {
    if (text === "") next = { files: [] };
    else if (text) next = await call("search", { text });
    else {
      next = await call("list", { path });
      memory.put(path, next.files);
    }
  } catch (err) {
    const old = text === null && memory.get(path);
    next = { files: old || [], error: err.message, isOld: Boolean(old), isOffline: isOffline(err) };
  }
  if (mine !== turn) return; // the person went on to another folder
  list = next;
  draw();
}
async function loadKept() {
  try { kept = new Map((await call("kept")).files.map((k) => [k.path, k])); } catch { kept = new Map(); }
}

// --- Drawing

const tabs = [["files", "Files"], ["kept", "On this phone"], ["recent", "Recent"], ["settings", "Settings"]];

function draw(force = false) {
  const now = JSON.stringify([app?.isLinked, tab, folder, list, query === null, [...chosen], picking?.title, deep, isGrid, sorting, tab === "files" ? [...kept.values()].filter((k) => k.isPinned).map((k) => k.path) : 0]);
  if (!force && now === shown && tab === "files" && !deep) return;
  const same = main.dataset.at === [tab, folder, deep, query !== null].join("\n"), y = main.scrollTop;
  shown = now;
  main.dataset.at = [tab, folder, deep, query !== null].join("\n");
  const searching = document.activeElement?.type === "search";
  $("add")?.remove();
  document.querySelector(".dock")?.remove();
  $("tabs").hidden = !app?.isLinked || Boolean(picking) || chosen.size > 0;
  document.body.classList.toggle("unlinked", !app?.isLinked);
  if (!app?.isLinked) { $("top").hidden = true; welcome(); return; }
  $("top").hidden = false;
  $("tabs").replaceChildren(...tabs.map(([id, text]) => h("button", { type: "button", "aria-current": tab === id && !deep ? "page" : undefined, onclick: () => go(id) }, icon(id), text)));
  if (deep === "trash") trashPage();
  else ({ files: filesPage, kept: keptPage, recent: recentPage, settings: settingsPage })[tab]();
  if (same) main.scrollTop = y;
  if (searching) document.querySelector("#top input")?.focus();
  drawStrip();
}

function go(to) {
  [tab, deep, query, chosen] = [to, "", null, new Set()];
  if (to === "files") load();
  else draw(true);
}
function enter(path) {
  [folder, query, chosen] = [path, null, new Set()];
  load();
}

window.back = () => {
  if (!viewer.hidden) closeViewer();
  else if (sheet.open) sheet.close();
  else if (chosen.size && !picking) { chosen = new Set(); draw(); }
  else if (deep) { deep = ""; draw(true); }
  else if (query !== null) { query = null; load(); }
  else if (tab === "files" && folder) enter(parent(folder));
  else if (picking) { stopPicking(); }
  else if (tab !== "files") go("files");
  else return false;
  return true;
};

const top = (...what) => $("top").replaceChildren(...what.flat().filter(Boolean));
const title = (text, note) => h("h1", {}, text, note && h("small", {}, note));

function face(e) {
  if (e.isDir) return h("div", { class: "face dir" }, icon("files"));
  const el = h("div", { class: "face" }, isPicture(e.path) ? icon("photo") : extension(e.path).slice(0, 4).toUpperCase() || icon("sheet"));
  if (isPicture(e.path) && !e.isDeleted) el.append(h("img", { loading: "lazy", alt: "", src: picture(e), onerror: (ev) => ev.target.remove() }));
  return el;
}

// A long press chooses it; a tap opens it, or adds it to the others.
function touch(el, e) {
  let timer, held = false, x = 0, y = 0;
  const stop = () => clearTimeout(timer);
  el.addEventListener("pointerdown", (ev) => {
    [held, x, y] = [false, ev.clientX, ev.clientY];
    if (picking) return;
    timer = setTimeout(() => { held = true; call("app.tick"); toggle(e); }, 420);
  });
  el.addEventListener("pointermove", (ev) => { if (Math.hypot(ev.clientX - x, ev.clientY - y) > 10) stop(); });
  for (const name of ["pointerup", "pointercancel", "pointerleave"]) el.addEventListener(name, stop);
  el.addEventListener("contextmenu", (ev) => ev.preventDefault());
  el.addEventListener("click", (ev) => {
    if (held) { held = false; return; }
    if (chosen.size && !picking) toggle(e);
    else if (e.isDir) enter(e.path);
    else if (!picking) act(() => openFile(e))(ev);
  });
  return el;
}
function toggle(e) {
  if (!chosen.delete(e.path)) chosen.add(e.path);
  draw();
}

function row(e, note, more = () => fileSheet(e)) {
  const on = chosen.has(e.path), pinned = kept.get(e.path)?.isPinned;
  const picked = face(e);
  if (on) picked.append(h("div", { class: "tick" }, icon("check")));
  const el = h("div", { class: "row" + (on ? " chosen" : ""), role: "button", tabIndex: 0, "aria-label": base(e.path) }, picked,
    h("div", {}, h("strong", {}, base(e.path)), h("small", {}, pinned && icon("check"), note ?? (e.isDir ? "Folder" : [size(e.size), when(e.mtimeMs || e.at * 1000)].filter(Boolean).join("  ")))),
    !chosen.size && !picking && more && h("button", { type: "button", class: "round", "aria-label": `Options for ${base(e.path)}`, onclick: (ev) => { ev.stopPropagation(); more(); }, onpointerdown: (ev) => ev.stopPropagation() }, icon("more")));
  el.addEventListener("keydown", (ev) => { if (ev.key === "Enter" && ev.target === el) el.click(); });
  return touch(el, e);
}
function tile(e) {
  const el = h("div", { class: "tile" + (e.isDir ? " dir" : "") + (chosen.has(e.path) ? " chosen" : ""), role: "button", tabIndex: 0, "aria-label": base(e.path) },
    icon(e.isDir ? "files" : isPicture(e.path) ? "photo" : "sheet"), h("span", {}, base(e.path)));
  if (isPicture(e.path)) el.append(h("img", { loading: "lazy", alt: "", src: picture(e), onerror: (ev) => ev.target.remove() }));
  if (isVideo(e.path)) el.append(h("span", { class: "play" }, icon("play")));
  return touch(el, e);
}
const emptyBox = (drawing, head, text, ...more) => h("div", { class: "empty" }, icon(drawing), h("h2", {}, head), h("p", {}, text), more);

// --- Files

function filesPage() {
  const files = arrange((list?.files ?? []).filter((e) => !picking || e.isDir));
  if (chosen.size && !picking) {
    const all = files.filter((e) => chosen.has(e.path)), onlyFiles = all.every((e) => !e.isDir);
    top(round("close", "Stop choosing", () => { chosen = new Set(); draw(); }), title(plural(chosen.size, "chosen", "chosen")),
      onlyFiles && round("share", "Share", act(() => share(all.map((e) => e.path)))),
      round("move", "Move", () => move(all)), round("trash", "Delete", () => remove(all)));
  } else if (query !== null) {
    let timer;
    const input = h("input", { type: "search", value: query, placeholder: "Search all your files", "aria-label": "Search", enterKeyHint: "search",
      oninput: () => { clearTimeout(timer); timer = setTimeout(() => { query = input.value.trim(); load(true); }, 250); } });
    top(round("back", "Back", window.back), input);
    if (!query) setTimeout(() => input.focus());
  } else {
    top((folder || picking) && round(folder ? "back" : "close", folder ? "Back" : "Cancel", window.back),
      title(folder ? base(folder) : "Rust Box", picking ? picking.title : folder.includes("/") ? parent(folder) : ""),
      picking ? round("add", "New folder", newFolder) : [round("search", "Search", () => { query = ""; load(); }), round("more", "More", viewSheet)]);
  }
  const body = [];
  if (list?.isOffline) body.push(h("div", { class: "banner" }, h("strong", {}, "Can't reach your computer. "), list.isOld ? "This is what there was the last time. What you keep on this phone still opens." : "Check that it's on, and that this phone is on the same network."));
  else if (list?.error) body.push(h("div", { class: "banner" }, sentence(list.error)));
  if (!list) body.push(h("div", { class: "spin", role: "status", "aria-label": "Loading" }));
  else if (!files.length && !list.error && !list.isLoading) {
    if (query !== null) body.push(query ? emptyBox("search", "Nothing found", `No file or folder has "${query}" in its name.`) : emptyBox("search", "Search all your files", "By name, in every folder."));
    else if (picking) body.push(emptyBox("files", "No folders here", "You can choose this one, or create another."));
    else body.push(emptyBox("files", folder ? "This folder is empty" : "No files yet", "Add photos or files from this phone, and they show up on your computers."));
  } else if (list.isOffline && !files.length) body.push(emptyBox("offline", "You're offline", "Try again when your computer is on.", button("Try again", () => load(), "main")));
  if (isGrid && query === null && !picking) body.push(h("div", { class: "grid" }, files.map(tile)));
  else body.push(...files.map((e) => row(e, query ? parent(e.path) || "Rust Box" : undefined)));
  if (list?.hasMore) body.push(h("p", { class: "pad soft small" }, "There are more than fit here. Search to find the rest."));
  main.replaceChildren(...body);

  if (picking) {
    document.body.append(h("div", { class: "dock" }, button("Cancel", stopPicking), button(picking.action, async () => { const p = picking; await p.run(folder); }, "main")));
  } else if (!chosen.size && query === null) {
    document.body.append(h("button", { type: "button", id: "add", "aria-label": "Add", onclick: addSheet }, icon("add")));
  }
}

function pick(what, start = folder) {
  picking = what;
  [tab, deep, query] = ["files", "", null];
  enter(start);
}
function stopPicking() {
  picking?.cancel?.();
  picking = null;
  chosen = new Set();
  load();
}

async function openFile(e) {
  if (isPicture(e.path)) return showPictures(e);
  const slow = setTimeout(() => notice("Opening…"), 400);
  try {
    await call("app.open", { path: e.path });
    $("notice").replaceChildren();
  } finally {
    clearTimeout(slow);
    await loadKept();
  }
}
async function share(paths) {
  notice("Preparing…");
  await call("app.share", { paths });
  $("notice").replaceChildren();
  chosen = new Set();
  draw();
}

// --- Sheets

function show(...what) {
  sheet.replaceChildren(...what.flat().filter(Boolean));
  if (!sheet.open) sheet.showModal();
  sheet.scrollTop = 0;
}
sheet.addEventListener("click", (ev) => { if (ev.target === sheet) sheet.close(); });
const item = (drawing, text, fn, cls = "", note = "") => h("button", { type: "button", class: "item " + cls, onclick: act(async (ev) => { sheet.close(); await fn(ev); }) }, icon(drawing), text, note && h("small", {}, note));

function fileSheet(e) {
  const pinned = kept.get(e.path)?.isPinned;
  show(h("h2", {}, base(e.path)), h("p", { class: "soft small" }, e.isDir ? "Folder" : `${size(e.size)}, ${exact.format(e.mtimeMs || e.at * 1000)}${e.client ? `, from ${e.client}` : ""}`),
    !e.isDir && [item("open", "Open", () => openFile(e)), item("share", "Share", () => share([e.path])),
      item("save", "Save to downloads", async () => { notice("Saving…"); await call("app.save", { path: e.path }); notice("Saved in this phone's downloads."); }),
      item("kept", pinned ? "Stop keeping it on this phone" : "Keep on this phone", async () => {
        if (!pinned) notice("Bringing it…");
        await call("pin", { path: e.path, on: !pinned });
        await loadKept();
        notice(pinned ? "It's no longer kept here." : "It opens without a connection now.");
        draw(true);
      })],
    item("move", "Move", () => move([e])),
    item("rename", "Rename", () => rename(e)),
    !e.isDir && item("recent", "Earlier versions", () => versions(e)),
    item("trash", "Delete", () => remove([e]), "alarm"));
}

function viewSheet() {
  const sort = (id, text) => item(sorting === id ? "check" : "list", text, () => { sorting = id; localStorage.setItem("sort", id); draw(); });
  show(h("h2", {}, "View"),
    item(isGrid ? "list" : "grid", isGrid ? "Show as a list" : "Show as pictures", () => { isGrid = !isGrid; localStorage.setItem("grid", isGrid ? "1" : "0"); draw(); }),
    sort("name", "Sort by name"), sort("date", "Newest first"), sort("size", "Largest first"),
    item("trash", "Trash", () => { deep = "trash"; draw(true); }));
}

function addSheet() {
  show(h("h2", {}, "Add to " + (folder ? base(folder) : "Rust Box")),
    item("photo", "Photos and videos", () => call("app.pick", { path: folder, photos: true })),
    item("sheet", "Files", () => call("app.pick", { path: folder })),
    item("files", "New folder", newFolder));
}

function form(head, value, yes, run, note) {
  const input = h("input", { type: "text", value, "aria-label": head, required: true, autocomplete: "off", enterKeyHint: "done" });
  const send = h("button", { class: "button main" }, yes);
  show(h("h2", {}, head), note && h("p", { class: "soft small" }, note), h("form", { onsubmit: async (ev) => {
    ev.preventDefault();
    send.disabled = true;
    try {
      const { name } = await call("tidy", { name: input.value });
      await run(name);
      sheet.close();
    } catch (err) {
      notice(sentence(err.message), true);
    } finally {
      send.disabled = false;
    }
  } }, input, h("div", { class: "actions" }, h("button", { type: "button", class: "button", onclick: () => sheet.close() }, "Cancel"), send)));
  input.focus();
  const dot = value.lastIndexOf(".");
  input.setSelectionRange(0, dot > 0 ? dot : value.length);
}
const newFolder = () => form("New folder", "", "Create", async (name) => {
  const path = inside(folder, name);
  await call("folder", { path });
  if (picking) enter(path);
  else await load(true);
});
const rename = (e) => form("Rename", base(e.path), "Rename", async (name) => {
  await call("rename", { path: e.path, to: inside(parent(e.path), name) });
  await loadKept();
  await load(true);
});

function move(all) {
  const names = all.map((e) => e.path);
  chosen = new Set();
  pick({ title: `Move ${all.length === 1 ? base(names[0]) : plural(all.length, "thing", "things")} to`, action: "Move here", run: async (to) => {
    for (const path of names) {
      if (parent(path) !== to) await call("rename", { path, to: inside(to, base(path)) });
    }
    picking = null;
    await loadKept();
    notice(names.length === 1 ? "Moved." : `Moved ${names.length} things.`);
    await load(true);
    draw(true);
  } });
}

function confirmSheet(head, text, yes, run, danger = true) {
  show(h("h2", {}, head), h("p", { class: "soft" }, text), h("div", { class: "body actions" },
    h("button", { type: "button", class: "button", onclick: () => sheet.close() }, "Cancel"), button(yes, async () => { await run(); sheet.close(); }, danger ? "danger" : "main")));
}
const remove = (all) => confirmSheet(all.length === 1 ? `Delete ${base(all[0].path)}?` : `Delete ${plural(all.length, "thing", "things")}?`,
  "It's deleted from all your devices. You can bring it back from the trash.", "Delete", async () => {
    for (const e of all) await call("remove", { path: e.path });
    chosen = new Set();
    if (!viewer.hidden) closeViewer();
    await loadKept();
    await load(true);
    if (tab !== "files") draw(true);
    notice(all.length === 1 ? "Moved to the trash." : `Moved ${all.length} things to the trash.`);
  });

async function versions(e) {
  const { files } = await call("versions", { path: e.path });
  const old = files.filter((v) => !v.isDeleted);
  show(h("h2", {}, "Earlier versions"), h("p", { class: "soft small" }, base(e.path)), old.map((v, i) => h("div", { class: "row" },
    h("div", {}, h("strong", {}, exact.format(v.at * 1000)), h("small", {}, `${size(v.size)}, from ${v.client}`)),
    i === 0 && !files[0].isDeleted ? h("span", { class: "soft small pad" }, "Current") : h("div", { class: "pad" }, button("Go back", async () => {
      await call("restore", { path: e.path, version: v.version });
      sheet.close();
      notice("That version is the current one again.");
      await load(true);
    })))));
}

// --- Pictures

function showPictures(e) {
  const all = arrange((tab === "kept" ? [...kept.values()] : list?.files ?? []).filter((x) => !x.isDir && isPicture(x.path)));
  let at = Math.max(0, all.findIndex((x) => x.path === e.path));
  const name = h("span", {});
  const pages = all.map((x) => h("figure", {}, h("img", { alt: base(x.path) })));
  // The small one shows at once, and the large one replaces it when it arrives.
  const fill = (i) => {
    const img = pages[i]?.firstChild;
    if (!img || img.src) return;
    img.src = picture(all[i]);
    const large = new Image();
    large.onload = () => { img.src = large.src; };
    large.onerror = () => { if (!img.naturalWidth) pages[i].replaceChildren(h("p", { class: "pad" }, "This picture can't be shown right now.")); };
    img.onerror = () => {};
    large.src = picture(all[i], true);
  };
  const turnTo = (i) => { at = i; name.textContent = base(all[i].path); fill(i); fill(i + 1); fill(i - 1); };
  const strip = h("div", { class: "strip", onclick: () => viewer.classList.toggle("bare"), onscroll: () => {
    const i = Math.round(strip.scrollLeft / strip.clientWidth);
    if (i !== at && all[i]) turnTo(i);
  } }, pages);
  viewer.className = "";
  viewer.replaceChildren(strip, h("div", { class: "bar up" }, round("back", "Back", window.back), name),
    h("div", { class: "bar down" }, round("share", "Share", act(() => share([all[at].path]))), round("save", "Save to downloads", act(async () => { await call("app.save", { path: all[at].path }); notice("Saved in this phone's downloads."); })),
      round("open", "Open with another app", act(() => call("app.open", { path: all[at].path }))), round("trash", "Delete", () => remove([all[at]]))));
  viewer.hidden = false;
  call("app.bars", { isLight: false });
  strip.scrollLeft = at * strip.clientWidth;
  turnTo(at);
}
function closeViewer() {
  viewer.hidden = true;
  viewer.replaceChildren();
  window.theme.set(window.theme.get());
}

// --- On this phone

async function keptPage() {
  top(title("On this phone"));
  await loadKept();
  if (tab !== "kept" || deep) return;
  const all = [...kept.values()], pinned = all.filter((k) => k.isPinned), loose = all.filter((k) => !k.isPinned).sort((a, b) => b.used - a.used);
  const more = (k) => () => fileSheet({ ...k, isDir: false, at: 0 });
  const line = (k) => row({ ...k, isDir: false }, size(k.size), more(k));
  main.replaceChildren(...(all.length ? [
    pinned.length ? h("h2", {}, "Always here") : emptyBox("kept", "Nothing kept yet", "Choose Keep on this phone in a file's options, and it opens without a connection."),
    ...pinned.map(line),
    loose.length && h("h2", {}, "Opened lately"), ...loose.slice(0, 100).map(line),
    loose.length && h("div", { class: "pad" }, h("p", { class: "soft small" }, `These take up ${size(loose.reduce((t, k) => t + k.size, 0))}, and the oldest ones go by themselves.`), h("p", {}, "\u00a0"),
      button("Remove them from this phone", async () => { await call("app.clear"); notice("Done. They're still on your computers."); draw(true); })),
  ].filter(Boolean) : [emptyBox("kept", "Nothing kept yet", "Choose Keep on this phone in a file's options, and it opens without a connection.")]));
}

// --- Recent

async function recentPage() {
  top(title("Recent"));
  if (!main.querySelector(".recent")) main.replaceChildren(h("div", { class: "spin", role: "status", "aria-label": "Loading" }));
  let status;
  try {
    status = await call("status");
  } catch (err) {
    if (tab === "recent" && !deep) main.replaceChildren(emptyBox("offline", "Can't reach your computer", "Check that it's on, and that this phone is on the same network.", button("Try again", () => draw(true), "main")));
    return;
  }
  if (tab !== "recent" || deep) return;
  const verb = (e) => e.isDeleted ? "deleted" : e.version === 1 ? "added" : "changed";
  const seen = (d) => d.name === status.name ? "This phone" : d.isConnected ? "Connected" : "Last seen " + when(d.lastSeen);
  main.replaceChildren(h("div", { class: "recent card" }, h("h2", {}, plural(status.fileCount, "file", "files") + ", " + size(status.totalBytes)),
    h("p", { class: "soft small" }, status.isSealed ? "Encrypted end to end: the server can't read them." : "They live on your own computer.")),
    h("h2", {}, "Devices"), ...status.devices.map((d) => h("div", { class: "row" }, h("div", {}, h("strong", {}, d.name), h("small", {}, seen(d))))),
    h("h2", {}, "Latest changes"), ...(status.activity.length ? status.activity.map((e) => e.isDeleted || e.isDir ? h("div", { class: "row" }, face(e), h("div", {}, h("strong", {}, base(e.path)), h("small", {}, `${e.client} ${verb(e)} it, ${when(e.at * 1000)}`)))
      : row(e, `${e.client} ${verb(e)} it, ${when(e.at * 1000)}`)) : [h("p", { class: "pad soft" }, "Nothing yet.")]));
}

// --- Trash

async function trashPage() {
  top(round("back", "Back", window.back), title("Trash"));
  main.replaceChildren(h("div", { class: "spin", role: "status", "aria-label": "Loading" }));
  let files;
  try {
    ({ files } = await call("trash"));
  } catch (err) {
    main.replaceChildren(emptyBox("offline", "The trash can't be opened", sentence(err.message)));
    return;
  }
  if (deep !== "trash") return;
  main.replaceChildren(...(files.length ? files.map((e) => {
    const el = h("div", { class: "row" }, face(e), h("div", {}, h("strong", {}, base(e.path)), h("small", {}, [parent(e.path), `deleted ${when(e.at * 1000)}`].filter(Boolean).join(", "))),
      h("div", { class: "pad keep" }, button("Restore", async () => {
        const { files: all } = await call("versions", { path: e.path });
        const last = all.find((v) => !v.isDeleted);
        if (!last) throw new Error("its content is no longer kept");
        await call("restore", { path: e.path, version: last.version });
        el.remove();
        notice(`${base(e.path)} is back.`);
      })));
    return el;
  }) : [emptyBox("trash", "The trash is empty", "What you delete on any device waits here.")]));
}

// --- Settings

function toggleRow(text, note, on, change) {
  return h("button", { type: "button", class: "set", role: "switch", "aria-checked": String(on), onclick: act(() => change(!on)) }, h("div", {}, text, note && h("small", {}, note)), h("span", { class: "switch" }));
}
async function settingsPage() {
  top(title("Settings"));
  app = await call("app.start");
  if (tab !== "settings" || deep) return;
  const p = app.photos, look = window.theme.get();
  const set = async (change) => { app.photos = await call("app.photos", change); draw(true); };
  main.replaceChildren(
    h("div", { class: "card" }, h("h2", {}, "Copy my photos to the computer"),
      h("p", { class: "soft small" }, `New photos and videos go to the ${p.folder} folder on their own, by month. Nothing is ever deleted from this phone, or sent twice.`),
      toggleRow(p.isOn ? "On" : "Off", p.isOn ? (p.pending ? `${plural(p.pending, "one", "ones")} to go` : p.at ? `Up to date. Last one ${when(p.at)}` : "Up to date") : "", p.isOn, (on) => on ? photosSheet(set) : set({ isOn: false })),
      p.isOn && [toggleRow("Only on Wi\u2011Fi", "So it doesn't use up your mobile data.", p.onlyWifi, (on) => set({ onlyWifi: on })),
        toggleRow("Everything, not just the camera", "Screenshots, and what other apps save.", p.all, (on) => set({ all: on }))],
      p.isOn && p.pending > 0 && p.error && h("p", { class: "small alarm" }, sentence(p.error))),
    h("div", { class: "card" }, h("h2", {}, "Appearance"), h("div", { class: "pick" }, [["auto", "Auto"], ["light", "Light"], ["dark", "Dark"], ["glass", "Glass"]].map(([id, text]) =>
      h("button", { type: "button", "aria-pressed": String(look === id), onclick: () => { window.theme.set(id); draw(true); } }, text)))),
    h("div", { class: "card" }, h("h2", {}, "In other apps"), h("p", { class: "soft small" }, "Rust Box also shows up in this phone's file picker, and in the share menu: from any app, choose Save to Rust Box.")),
    h("div", { class: "card" }, h("h2", {}, "This phone"), h("p", { class: "soft small" }, "Unlinking removes the connection and what is kept here. Your files stay on your computers."), h("p", {}),
      button("Unlink this phone", () => confirmSheet("Unlink this phone?", "To use it again you'll need another code from your computer. What hasn't been sent yet is lost.", "Unlink", async () => {
        await call("app.unlink");
        localStorage.removeItem("lists");
        [app, tab, folder, list, kept] = [await call("app.start"), "files", "", null, new Map()];
        draw(true);
      }))),
    h("div", { class: "card" }, h("h2", {}, "New versions"), h("p", { class: "soft small" }, `You have ${app.version}. This app never looks for new versions on its own.`), h("p", {}),
      button("See the versions on GitHub", () => call("app.versions"))));
}
function photosSheet(set) {
  show(h("h2", {}, "Which ones?"), h("p", { class: "soft" }, "The first copy can take a while if there are many. It goes on with the app closed."), h("div", { class: "body actions" },
    button("All of them", async () => { sheet.close(); await set({ isOn: true }); }, "main"), button("Only new ones", async () => { sheet.close(); await set({ isOn: true, onlyNew: true }); })));
}

// --- What is on its way

let outbox = { files: [], going: [] }, polling = 0;
function drawStrip() {
  const strip = $("strip"), { files, going } = outbox;
  const failed = files.filter((f) => f.error), left = files.length - failed.length, bringing = going.filter((g) => !g.isUpload), sending = going.find((g) => g.isUpload);
  strip.hidden = !app?.isLinked || Boolean(picking) || !(files.length || bringing.length || sending);
  strip.classList.toggle("last", $("tabs").hidden);
  if (strip.hidden) return;
  const now = sending ?? bringing[0];
  const text = left ? `Sending ${plural(left, "file", "files")}` : sending ? "Copying your photos" : bringing.length ? `Bringing ${base(bringing[0].path)}` : `${plural(failed.length, "file", "files")} couldn't be sent`;
  strip.className = $("tabs").hidden ? "last" : "";
  strip.replaceChildren(h("span", { class: failed.length && !left ? "alarm" : "" }, text, left > 0 && !sending ? h("span", { class: "soft" }, ", waiting for your computer") : ""),
    now?.total > 0 ? h("progress", { max: now.total, value: Math.min(now.done, now.total), "aria-label": "Progress" }) : "");
  strip.onclick = outboxSheet;
}
function outboxSheet() {
  const { files } = outbox;
  if (!files.length) return;
  show(h("h2", {}, "On their way"), h("p", { class: "soft small" }, "They wait on this phone until your computer is reachable."), files.map((f) => h("div", { class: "row" },
    h("div", {}, h("strong", {}, base(f.path)), h("small", { class: f.error ? "alarm" : "" }, f.error ? sentence(f.error) : size(f.size))),
    round("close", `Don't send ${base(f.path)}`, act(async () => { await call("app.cancel", { id: f.id }); await poll(); sheet.close(); outboxSheet(); })))),
    h("div", { class: "body actions" }, button("Try again now", async () => { await call("app.retry"); sheet.close(); await poll(); }, "main")));
}
async function poll() {
  clearTimeout(polling);
  if (app?.isLinked && !document.hidden) {
    const before = outbox.files.length + outbox.going.length;
    try { outbox = await call("app.outbox"); } catch { outbox = { files: [], going: [] }; }
    drawStrip();
    const now = outbox.files.length + outbox.going.length;
    if (before && now < before) load(true);
    polling = setTimeout(poll, now ? 700 : 4000);
  }
}
setInterval(() => { if (!document.hidden && tab === "files" && !deep && query === null && !sheet.open && viewer.hidden) load(true); }, 10000);

window.on = async (name, what) => {
  if (name === "scanned") link(what.code);
  else if (name === "shared" && what.count) offerShared(what.count);
  else if (name === "moved") { if (what.error) notice(sentence(what.error), true); poll(); load(true); }
  else if (name === "photos") { if (!what.isAllowed) notice("To copy your photos, Rust Box needs to see all of them: choose Allow all. If Android no longer asks, change it in its settings.", true); if (tab === "settings") draw(true); }
  else if (name === "resumed") { poll(); if (tab === "files") load(true); }
};
function offerShared(count) {
  if (!app?.isLinked) return notice("Link this phone first, and share it again.", true);
  if (sheet.open) sheet.close();
  if (!viewer.hidden) closeViewer();
  pick({ title: `Choose where to save ${plural(count, "thing", "things")}`, action: "Save here", cancel: () => call("app.shared", {}), run: async (to) => {
    await call("app.shared", { save: true, path: to });
    localStorage.setItem("savedTo", to);
    picking = null;
    notice("On their way to your computers.");
    await load(true);
    draw(true);
    poll();
  } }, localStorage.getItem("savedTo") ?? "");
}

// --- Linking

function welcome() {
  main.replaceChildren(h("div", { class: "welcome" }, h("img", { src: "icon.svg", alt: "" }), h("h1", {}, "Your folder, on your phone"),
    h("p", { class: "soft" }, "Open what is on your computers and send them your photos, without anyone's cloud in between."),
    h("ol", {}, h("li", {}, "On the computer that stores your files, open Rust Box and go to Devices."), h("li", {}, "Choose Link another device: a code to scan shows up."), h("li", {}, "Scan it here, with this phone on the same Wi\u2011Fi.")),
    h("div", { class: "foot" }, button("Scan the code", () => call("app.scan"), "main wide"), button("Type the code", () => typeCode(), "wide"))));
}
function typeCode(code = "", error = "") {
  const text = h("textarea", { id: "code", value: code, required: true, spellcheck: false, autocomplete: "off", autocapitalize: "characters" });
  const name = h("input", { id: "name", type: "text", value: app.name, maxLength: 40, required: true });
  const key = h("textarea", { id: "key", spellcheck: false, autocomplete: "off", autocapitalize: "characters" });
  const send = h("button", { class: "button main wide" }, "Link this phone");
  show(h("h2", {}, error ? "It couldn't be linked" : "Link this phone"), error && h("p", { class: "alarm" }, sentence(error)), h("form", { onsubmit: (ev) => { ev.preventDefault(); send.disabled = true; send.textContent = "Linking…"; link(text.value, name.value.trim(), key.value); } },
    h("label", { htmlFor: "code" }, "Link code"), text, h("label", { htmlFor: "name" }, "Name of this phone"), name,
    h("details", { open: /recovery key/.test(error) }, h("summary", {}, "I have a recovery key"), h("label", { htmlFor: "key" }, "Recovery key"), key, h("p", { class: "soft small" }, "Only for files that are encrypted end to end, when the code comes from the server.")),
    h("div", { class: "actions" }, send)));
}
async function link(code, name = app.name, key = "") {
  if (!sheet.open) show(h("h2", {}, "Linking…"), h("p", { class: "soft" }, "Looking for your computer."), h("div", { class: "body" }, h("progress", {})));
  try {
    await call("app.link", { code, name, key });
    app = await call("app.start");
    sheet.close();
    notice("This phone is linked.");
    [tab, folder] = ["files", ""];
    await load();
    poll();
    if (app.shared) offerShared(app.shared);
  } catch (err) {
    typeCode(code, err.message);
  }
}

// --- Start

app = await call("app.start");
if (app.isLinked) {
  await loadKept();
  load();
  poll();
  if (app.shared) offerShared(app.shared);
} else {
  draw(true);
}
