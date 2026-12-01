// Shared by Beacon's pages: the bridge to the app, icons, and small view helpers.

const beacon = {
  handlers: [],
  send(cmd, data = {}) {
    window.chrome?.webview?.postMessage({ cmd, ...data });
  },
  on(handler) {
    this.handlers.push(handler);
  },
};

window.chrome?.webview?.addEventListener("message", (e) => {
  for (const h of beacon.handlers) h(e.data);
});

// The page is ready for messages once the DOM is built.
window.addEventListener("DOMContentLoaded", () => beacon.send("loaded"));

// No browser behaviour in an app window: no text selection by drag outside fields, no
// dropping files, no Ctrl+wheel zoom.
window.addEventListener("dragover", (e) => e.preventDefault());
window.addEventListener("drop", (e) => e.preventDefault());
window.addEventListener("wheel", (e) => { if (e.ctrlKey) e.preventDefault(); }, { passive: false });

// Links open in the default browser.
document.addEventListener("click", (e) => {
  const a = e.target.closest("a[href]");
  if (a && /^https?:/.test(a.getAttribute("href"))) {
    e.preventDefault();
    beacon.send("openUrl", { url: a.href });
  }
});

// ---- Icons ----

/** A Lucide icon by name, as an inline SVG element string. */
function icon(name, cls = "") {
  const body = LUCIDE[name] || LUCIDE["square"];
  return `<span class="icon ${cls}"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round">${body}</svg></span>`;
}

// SF Symbols (what the phone draws) shown here with the nearest Lucide icon. The phone
// keeps drawing the SF Symbol; these only stand in for it on Windows.
const SF_TO_LUCIDE = {
  "gobackward": "rotate-ccw", "goforward": "rotate-cw",
  "gobackward.10": "rotate-ccw", "goforward.10": "rotate-cw",
  "gobackward.15": "rotate-ccw", "goforward.15": "rotate-cw",
  "gobackward.30": "rotate-ccw", "goforward.30": "rotate-cw",
  "backward.fill": "rewind", "forward.fill": "fast-forward",
  "backward.end.fill": "skip-back", "forward.end.fill": "skip-forward",
  "playpause.fill": "playpause", "play.fill": "play", "pause.fill": "pause", "stop.fill": "square",
  "arrow.left": "arrow-left", "arrow.right": "arrow-right", "arrow.up": "arrow-up", "arrow.down": "arrow-down",
  "chevron.left": "chevron-left", "chevron.right": "chevron-right",
  "arrow.uturn.left": "undo-2", "arrow.uturn.right": "redo-2",
  "arrow.clockwise": "rotate-cw", "arrow.counterclockwise": "rotate-ccw",
  "speaker.wave.2.fill": "volume-2", "speaker.slash.fill": "volume-x",
  "plus.magnifyingglass": "zoom-in", "minus.magnifyingglass": "zoom-out",
  "rectangle.on.rectangle": "copy", "square.grid.2x2": "layout-grid", "list.bullet": "list",
  "bookmark.fill": "bookmark", "star.fill": "star", "heart.fill": "heart", "hand.thumbsup.fill": "thumbs-up",
  "text.bubble.fill": "message-square-text", "keyboard": "keyboard", "command": "command", "option": "option",
  "shift": "arrow-big-up", "control": "chevron-up", "escape": "arrow-up-left", "return": "corner-down-left",
  "space": "space", "tab": "arrow-right-to-line", "magnifyingglass": "search", "house.fill": "house",
  "folder.fill": "folder", "doc.fill": "file", "camera.fill": "camera", "video.fill": "video", "mic.fill": "mic",
  "display": "monitor", "macwindow": "app-window", "sidebar.left": "panel-left", "sidebar.right": "panel-right",
  "arrow.left.arrow.right": "arrow-left-right", "arrow.up.arrow.down": "arrow-up-down", "repeat": "repeat",
  "shuffle": "shuffle", "bolt.fill": "zap", "timer": "timer", "ellipsis.circle.fill": "circle-ellipsis",
  "cursorarrow": "mouse-pointer-2", "cursorarrow.click": "mouse-pointer-click", "cursorarrow.click.2": "mouse",
  "squareshape.split.2x2": "grid-2x2",
};

/** The phone symbol, drawn with Lucide. Numbered skip symbols get their number. */
function symbolIcon(sf, cls = "") {
  const name = SF_TO_LUCIDE[sf] || "square";
  if (name === "playpause") {
    return `<span class="icon ${cls}" style="width:1.1em;gap:0;align-items:center"><span style="display:flex;width:55%">${icon("play")}</span><span style="display:flex;width:55%;margin-left:-6%">${icon("pause")}</span></span>`;
  }
  const num = (sf.match(/\.(10|15|30)$/) || [])[1];
  if (num) {
    return `<span class="icon ${cls}" style="position:relative">${icon(name)}<span style="position:absolute;inset:0;display:grid;place-content:center;font-size:0.36em;font-weight:700">${num}</span></span>`;
  }
  return icon(name, cls);
}

// ---- Helpers ----

function esc(s) {
  return String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
}

function $(sel, root = document) { return root.querySelector(sel); }
function $$(sel, root = document) { return [...root.querySelectorAll(sel)]; }

/** A sheet over the page. Returns a close function. */
function showSheet(html, { width, alert = false, onClose } = {}) {
  const backdrop = document.createElement("div");
  backdrop.className = "sheet-backdrop";
  backdrop.innerHTML = `<div class="sheet${alert ? " alert" : ""}" style="${width ? `width:${width}px` : ""}">${html}</div>`;
  document.body.appendChild(backdrop);
  const close = () => {
    backdrop.remove();
    document.removeEventListener("keydown", onKey, true);
    onClose?.();
  };
  const onKey = (e) => {
    if (e.key === "Escape") { e.preventDefault(); close(); }
  };
  document.addEventListener("keydown", onKey, true);
  const first = backdrop.querySelector("input, textarea");
  if (first) setTimeout(() => { first.focus(); first.select?.(); }, 30);
  return { root: backdrop.firstElementChild, close };
}

/** A small info bubble under `anchor`. Click anywhere closes it. */
function showPopover(anchor, text) {
  const r = anchor.getBoundingClientRect();
  const p = document.createElement("div");
  p.className = "popover";
  p.textContent = text;
  document.body.appendChild(p);
  const left = Math.min(Math.max(8, r.left + r.width / 2 - 130), window.innerWidth - 268);
  const below = r.bottom + 8 + p.offsetHeight < window.innerHeight;
  p.style.left = `${left}px`;
  p.style.top = below ? `${r.bottom + 6}px` : `${r.top - p.offsetHeight - 6}px`;
  setTimeout(() => document.addEventListener("mousedown", () => p.remove(), { once: true }), 0);
}

/** Windows key names, filled in by the app. */
let KEY_NAMES = {};
const MOD_ALT = 1, MOD_CTRL = 2, MOD_SHIFT = 4, MOD_WIN = 8;

function keyName(vk) {
  return KEY_NAMES[vk] || `Key ${vk}`;
}

function chordText(vk, mods) {
  const parts = [];
  if (mods & MOD_CTRL) parts.push("Ctrl");
  if (mods & MOD_WIN) parts.push("Win");
  if (mods & MOD_ALT) parts.push("Alt");
  if (mods & MOD_SHIFT) parts.push("Shift");
  parts.push(keyName(vk));
  return parts.join("+");
}
