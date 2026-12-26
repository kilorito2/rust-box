const main = document.getElementById("main");
const here = location.pathname.replace(/\/+$/, "");

// Names are someone else's: they go in as text, never as HTML.
function h(tag, props = {}, ...children) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) {
    if (k === "class") el.className = v; else el[k] = v;
  }
  el.append(...children.flat().filter((c) => c !== null && c !== undefined && c !== false));
  return el;
}
function size(n) {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 1024 && i < units.length - 1) { n /= 1024; i++; }
  return n.toLocaleString(undefined, { maximumFractionDigits: i ? 1 : 0 }) + " " + units[i];
}
const base = (p) => p.slice(p.lastIndexOf("/") + 1);
const address = (what, params) => `${here}/${what}?${new URLSearchParams(params)}`;
const left = (s) => s >= 5400 ? `${Math.round(s / 3600)} hours` : s >= 90 ? `${Math.round(s / 60)} minutes` : "a minute";

function show(...content) { main.replaceChildren(...content.flat().filter(Boolean)); }
function ended() { show(h("h1", {}, "This link has ended"), h("p", {}, "Ask for another one: they only work for a while, and stop when Rust Box closes on the computer.")); }

async function open(folder = "") {
  let res;
  try {
    res = await fetch(address("list", { folder }));
  } catch {
    return show(h("h1", {}, "Can't reach the computer"), h("p", {}, "Check that this phone is on the same Wi-Fi and that Rust Box is open there."), again(folder));
  }
  if (res.status === 410) return ended();
  if (!res.ok) return show(h("h1", {}, "That isn't there anymore"), folder && again(""));
  const link = await res.json();
  if (link.isTaking) return take(link);
  const until = h("p", {}, `The link works for ${left(link.secondsLeft)} more.`);
  if (!link.isDir) {
    const f = link.files[0];
    return show(h("h1", {}, f.path), until, h("a", { class: "pick", href: address("get", {}) }, `Download (${size(f.size)})`));
  }
  show(folder && h("button", { class: "back", type: "button", onclick: () => open(folder.slice(0, Math.max(0, folder.lastIndexOf("/")))) }, "Back"),
    h("h1", {}, folder ? base(folder) : link.name || "All files"), until,
    h("ul", {}, link.files.sort((a, b) => b.isDir - a.isDir || a.path.localeCompare(b.path, undefined, { numeric: true })).map((f) => h("li", {}, f.isDir
      ? h("button", { class: "folder", type: "button", onclick: () => open(f.path) }, h("strong", {}, base(f.path)), h("small", {}, "Open"))
      : h("a", { href: address("get", { path: f.path }) }, h("strong", {}, base(f.path)), h("small", {}, size(f.size)))))),
    !link.files.length && h("p", {}, "This folder is empty."),
    link.hasMore && h("p", {}, "There are more files than shown here."));
  scrollTo(0, 0);
}
const again = (folder) => h("button", { class: "pick", type: "button", onclick: () => open(folder) }, "Try again");

// One at a time: phones cut what runs in parallel sooner, and this way it's clear what is left.
const queue = [];
let sending = false;
function take(link) {
  const list = h("ul");
  const input = h("input", { type: "file", multiple: true, onchange: () => {
    for (const file of input.files) {
      const note = h("small", {}, "Waiting");
      const row = h("div", {}, h("strong", {}, file.name), note);
      list.prepend(h("li", {}, row));
      queue.push({ file, note, row });
    }
    input.value = "";
    next();
  } });
  show(h("h1", {}, link.name ? `Send to ${link.name}` : "Send files"),
    h("p", {}, `They are saved on the computer that gave you this link, which works for ${left(link.secondsLeft)} more. Keep this page open until they finish.`),
    h("label", { class: "pick" }, "Choose photos or files", input), list);
}

function next() {
  if (sending) return;
  const job = queue.shift();
  if (!job) return;
  sending = true;
  const { file, note, row } = job;
  const req = new XMLHttpRequest(); // fetch doesn't tell how much was sent
  const finish = (text, good) => {
    note.className = good ? "good" : "bad";
    note.textContent = text;
    if (!good) row.append(h("button", { class: "back", type: "button", onclick: (ev) => { ev.target.remove(); note.className = ""; note.textContent = "Waiting"; queue.push(job); next(); } }, "Retry"));
    sending = false;
    next();
  };
  req.upload.onprogress = (ev) => { if (ev.lengthComputable) note.textContent = `${Math.floor(ev.loaded / Math.max(ev.total, 1) * 100)} %`; };
  req.onload = () => {
    let out = {};
    try { out = JSON.parse(req.responseText); } catch { /* the status says enough */ }
    if (req.status === 200) finish(out.name === file.name ? "Sent" : `Sent as ${out.name}`, true);
    else finish(req.status === 410 ? "The link has ended" : req.status === 507 ? "The computer is out of space" : "It wasn't sent", false);
  };
  req.onerror = () => finish("The connection was cut", false);
  req.open("PUT", address("put", { name: file.name, mtime: file.lastModified || 0 }));
  req.setRequestHeader("Content-Type", "application/octet-stream");
  req.send(file);
  note.textContent = "0 %";
}
addEventListener("beforeunload", (ev) => { if (sending) ev.preventDefault(); });
open();
