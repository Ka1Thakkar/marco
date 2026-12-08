import { filterRefs as matchingRefs } from './refs';
import { CORE, OPTIONAL, THEMES, resolveTokens, themeProblems, applyAppearance, toHsl } from './themes';
import { SHORTCUTS, IS_MAC, RESERVED, chordOf, chordValid, bindings } from './shortcuts';
import { buildModel as createModel, label, guardsOf, short, perState, stateSchema, schemaRows, schemaDiff, lineDiff } from './model';

export function start(paintView: (markup: string) => void, toastView: (text: string | null) => void) {
let disposed = false;
const cleanups: (() => void)[] = [];
const paint = (markup: string) => { if (!disposed) paintView(markup); };
const setToast = (text: string | null) => { if (!disposed) toastView(text); };
function listen<K extends keyof WindowEventMap>(target: EventTarget, type: K, listener: (event: WindowEventMap[K]) => void, options?: boolean | AddEventListenerOptions) {
  target.addEventListener(type, listener as EventListener, options);
  cleanups.push(() => target.removeEventListener(type, listener as EventListener, options));
}


// The shell (crates/marco-app) provides these through Tauri.
const tauri = window.__TAURI__;
const api = {
  workspace: () => tauri.core.invoke("workspace"),
  open: (path) => tauri.core.invoke("open_workspace", { path }),
  refs: () => tauri.core.invoke("refs"),
  compare: (base, head) => tauri.core.invoke("compare", { base, head }),
  pickFolder: () => tauri.dialog.open({ directory: true, multiple: false, title: "Open a folder to index" }),
  // Shortcut overrides live in the config file; outside the app, in this browser.
  shortcuts: () => tauri ? tauri.core.invoke("shortcuts") : Promise.resolve(store.get("shortcuts", {})),
  saveShortcuts: (overrides) => tauri ? tauri.core.invoke("save_shortcuts", { overrides }) : Promise.resolve(store.set("shortcuts", overrides)),
};
// One workspace at a time; `compare` is filled in when Compare is first opened.
const SETS: Record<string, any> = {};
// ---------------- themes ----------------
/* The same model as leaflogue's desktop app: a theme is a named pair of light and dark token
   sets; the mode is system, light or dark; imported themes must pass a contrast list or are
   rejected whole; accents too pale to read as text are shaded until they are. marco adds diff
   and syntax tokens, so the code follows the theme. Syntax tokens are optional and derive from
   the core ones. In the real app, themes live in ~/.config/marco/themes/*.json, watched live. */
const esc = (s) => String(s).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);
const root = document.getElementById("root");
const params = new URLSearchParams(location.search);
const store = { get(k, d) { try { const v = localStorage.getItem("marco-" + k); return v ? JSON.parse(v) : d; } catch { return d; } }, set(k, v) { try { localStorage.setItem("marco-" + k, JSON.stringify(v)); } catch {} } };

const ST: Record<string, any> = {
  set: "ws", mode: "explore", refs: null, busy: null,
  panes: store.get("panes", { left: true, bottom: true, right: true }),
  sizes: store.get("sizes", { left: 250, right: 340, bottom: 230 }),
  leftTab: "machines", srcView: "diff", bottomTab: "code", flow: params.get("flow") || store.get("flow", "choices"), theme: params.get("theme") || store.get("theme", "system"), accents: store.get("accents", {}), themeId: params.get("variant") || store.get("themeId", "marco"), settings: false, themeProblem: null, imported: store.get("imported", []),
  machine: params.get("m"), state: null, edge: null, file: null, line: null,
  walk: null, playing: false, query: "", menu: null, scenario: 0,
  keys: false, rec: null, conflict: null, kprob: null, kover: {},
};

// ---------------- keyboard shortcuts ----------------
/* One chord per action, stored as Mod+Alt+Shift+Key. Mod is Command on macOS and Control
   elsewhere. Only changed bindings are saved (null removes one); see crates/marco-app/src/config.rs.
   Actions without Mod are ignored while typing unless marked whileTyping. */
const MAC_GLYPH = { Mod: "⌘", Alt: "⌥", Shift: "⇧", Up: "↑", Down: "↓", Left: "←", Right: "→", Enter: "↩", Backspace: "⌫" };
function fmtChord(c) {
  if (!c) return "";
  const parts = c.split("+");
  return IS_MAC ? parts.map((p) => MAC_GLYPH[p] || p).join("") : parts.map((p) => p === "Mod" ? "Ctrl" : p).join("+");
}
function keyHint(id) { const k = bindings(ST.kover)[id]; return k ? ` (${fmtChord(k)})` : ""; }
function ariaKeys(id) { const k = bindings(ST.kover)[id]; return k ? ` aria-keyshortcuts="${esc(k.replace("Mod", IS_MAC ? "Meta" : "Control"))}"` : ""; }
function togglePane(p) { ST.panes[p] = !ST.panes[p]; store.set("panes", ST.panes); render(); }
const RUN = {
  "panes.left": () => togglePane("left"),
  "panes.bottom": () => togglePane("bottom"),
  "panes.right": () => togglePane("right"),
  "panes.focus": () => { const any = ST.panes.left || ST.panes.right || ST.panes.bottom; ST.panes = { left: !any, right: !any, bottom: !any }; store.set("panes", ST.panes); render(); },
  "search.focus": () => { ST.focusSearch = true; render(); },
  "mode.explore": () => document.querySelector<HTMLElement>('[data-mode="explore"]')?.click(),
  "mode.compare": () => { const b = document.querySelector<HTMLButtonElement>('[data-mode="compare"]'); if (b && !b.disabled) b.click(); },
  "workspace.open": () => openFolder(),
  "walk.next": () => ST.mode === "compare" ? changeWalk(1) : ST.walk ? stepWalk(1) : flow() === "choices" && startWalk(machine()),
  "walk.prev": () => ST.mode === "compare" ? changeWalk(-1) : stepWalk(-1),
  "walk.play": () => { if (ST.mode === "compare") return; if (flow() === "scenarios" && !ST.walk) { const m = machine(); const sc = scenarios(m)[0]; if (sc) { ST.scenario = 0; ST.walk = { m: m.name, steps: sc.steps, i: 0 }; applyStep(); } } togglePlay(); },
  "zoom.in": () => document.querySelector<HTMLElement>('[data-zoom="1.25"]')?.click(),
  "zoom.out": () => document.querySelector<HTMLElement>('[data-zoom="0.8"]')?.click(),
  "zoom.machine": () => document.querySelector<HTMLElement>('[data-zoom="machine"]')?.click(),
  "zoom.fit": () => document.querySelector<HTMLElement>('[data-zoom="fit"]')?.click(),
  "settings.toggle": () => { ST.settings = !ST.settings; ST.themeProblem = null; render(); },
  "help.shortcuts": () => { ST.keys = !ST.keys; ST.rec = ST.conflict = ST.kprob = null; render(); },
};
/* Save overrides, dropping any that match the default. The page only changes once the file is written. */
async function saveKeys(next) {
  const clean = {};
  for (const s of SHORTCUTS) if (Object.hasOwn(next, s.id) && next[s.id] !== s.keys) clean[s.id] = next[s.id];
  try { await api.saveShortcuts(clean); ST.kover = clean; ST.kprob = null; }
  catch (e) { ST.kprob = `Could not save shortcuts: ${e}. Your previous shortcuts were kept.`; }
  ST.rec = ST.conflict = null; render();
}
function recordKey(id, c) {
  if (!chordValid(c)) { ST.kprob = RESERVED.has(c) ? `${fmtChord(c)} belongs to the system.` : `${fmtChord(c)} cannot be a shortcut.`; ST.rec = null; return render(); }
  const B = bindings(ST.kover), other = SHORTCUTS.find((s) => s.id !== id && B[s.id] === c);
  if (B[id] === c) { ST.rec = null; return render(); }
  if (other) { ST.conflict = { id, c, other: other.id }; ST.rec = null; ST.kprob = null; return render(); }
  saveKeys({ ...ST.kover, [id]: c });
}
function keysHTML() {
  const B = bindings(ST.kover), groups = [...new Set(SHORTCUTS.map((s) => s.group))];
  const label = (id) => SHORTCUTS.find((s) => s.id === id).label;
  const row = (s) => {
    const changed = Object.hasOwn(ST.kover, s.id), rec = ST.rec === s.id, cf = ST.conflict?.id === s.id ? ST.conflict : null;
    return `<div class="krow${rec ? " rec" : ""}"><span class="kl">${esc(s.label)}</span>
      <button class="chord" data-krec="${s.id}" title="Change">${rec ? "Press keys…" : B[s.id] ? `<kbd>${esc(fmtChord(B[s.id]))}</kbd>` : `<span class="none">None</span>`}</button>
      <span class="kacts">${changed ? `<button data-kreset="${s.id}" title="Back to ${esc(fmtChord(s.keys))}">Reset</button>` : ""}${B[s.id] ? `<button data-kclear="${s.id}">Remove</button>` : ""}</span></div>
      ${cf ? `<div class="kconf">${esc(fmtChord(cf.c))} is used by ${esc(label(cf.other))}.<span><button class="btn line" data-kswap>Swap them</button><button class="btn line" data-ktake>Use it here instead</button><button class="btn" data-kcancel>Cancel</button></span></div>` : ""}`;
  };
  return `<div class="keys" role="dialog" aria-modal="true" aria-label="Keyboard shortcuts"><div class="ksheet">
    <div class="khead"><h4>Keyboard shortcuts</h4><span class="sp"></span><button class="btn line" data-kresetall ${Object.keys(ST.kover).length ? "" : "disabled"}>Reset all</button><button class="btn" data-kclose title="Close (Esc)">${ic.close}</button></div>
    ${ST.kprob ? `<div class="prob">${esc(ST.kprob)}</div>` : ""}
    <div class="kbody">${groups.map((g) => `<h5>${esc(g)}</h5>${SHORTCUTS.filter((s) => s.group === g).map(row).join("")}`).join("")}
    <p class="note">Click a shortcut and press the new keys. Esc cancels; it always closes menus and stops a walk. ${IS_MAC ? "⌘" : "Ctrl"} shortcuts also work while typing. Changes are saved to <code>~/.config/marco/config.json</code>.</p></div>
  </div></div>`;
}
function keysClick(ev) {
  const el = ev.target.closest("[data-krec],[data-kreset],[data-kclear],[data-kresetall],[data-kclose],[data-kswap],[data-ktake],[data-kcancel]");
  if (!el) { if (!ev.target.closest(".ksheet")) { ST.keys = false; ST.rec = ST.conflict = ST.kprob = null; render(); } return; }
  const d = el.dataset, cf = ST.conflict;
  if (d.krec) { ST.rec = ST.rec === d.krec ? null : d.krec; ST.conflict = ST.kprob = null; return render(); }
  if (d.kreset) { const n = { ...ST.kover }; delete n[d.kreset]; return saveKeys(n); }
  if (d.kclear) return saveKeys({ ...ST.kover, [d.kclear]: null });
  if (el.matches("[data-kresetall]")) return saveKeys({});
  if (el.matches("[data-kclose]")) { ST.keys = false; ST.rec = ST.conflict = ST.kprob = null; return render(); }
  if (el.matches("[data-kswap]") && cf) return saveKeys({ ...ST.kover, [cf.id]: cf.c, [cf.other]: bindings(ST.kover)[cf.id] });
  if (el.matches("[data-ktake]") && cf) return saveKeys({ ...ST.kover, [cf.id]: cf.c, [cf.other]: null });
  if (el.matches("[data-kcancel]")) { ST.conflict = null; return render(); }
}
api.shortcuts().then((o) => { ST.kover = o && typeof o === "object" ? o : {}; if (dataset()) render(); }).catch(() => {});

// ---------------- data and diff model ----------------
function dataset() { return SETS[ST.set]; }
function headGraph() { const c = dataset().compare; return c && c.head !== "self" ? c.head : dataset(); }
function baseGraph() { return dataset().compare?.base || null; }
let model = null;
function buildModel() { model = createModel(dataset(), ST.mode); }
const machine = () => model.machines.find((m) => m.name === ST.machine) || model.machines.find((m) => m.lifecycle) || model.machines[0];
const drawn = (m) => m.transitions;
function sourceOf(file, side) { const g = side === "base" ? baseGraph() : ST.mode === "compare" ? headGraph() : dataset(); return g?.sources?.[file] ?? null; }

// ---------------- layout ----------------
function edgesOf(m) {
  const map = new Map();
  for (const t of drawn(m)) for (const f of (t.initial ? ["[*]"] : t.from)) for (const to of t.to) {
    const k = f + "→" + to;
    if (!map.has(k)) map.set(k, { key: k, from: f, to, labels: new Set(), transitions: [] });
    const e = map.get(k); e.labels.add(label(t)); e.transitions.push(t);
  }
  for (const e of map.values()) {
    const d = e.transitions.map((t) => t.diff);
    e.diff = d.every((x) => x === "rem") ? "rem" : d.includes("add") ? "add" : d.includes("chg") ? "chg" : null;
    e.low = e.transitions.every((t) => t.provenance.confidence === "low");
  }
  return [...map.values()];
}
const layoutCache = new Map();
function layout(m) {
  const ck = ST.mode + ST.set + m.name; if (layoutCache.has(ck)) return layoutCache.get(ck);
  const edges = edgesOf(m), states = m.states.map((s) => s.value);
  const any = edges.some((e) => e.from === "*" || e.to === "*");
  const back = new Set(), seen = new Set(), stack = new Set();
  const dfs = (v) => { seen.add(v); stack.add(v); for (const e of edges) if (e.from === v && e.to !== v) { if (stack.has(e.to)) back.add(e); else if (!seen.has(e.to)) dfs(e.to); } stack.delete(v); };
  dfs("[*]"); if (any) dfs("*");
  const layer = new Map([["[*]", 0]]); if (any) layer.set("*", 0);
  for (let i = 0; i < states.length + 2; i++) for (const e of edges) { if (back.has(e) || e.from === e.to || !layer.has(e.from) || e.from === "*") continue; if ((layer.get(e.to) ?? -1) < layer.get(e.from) + 1) layer.set(e.to, layer.get(e.from) + 1); }
  const reached = Math.max(1, ...layer.values());
  for (const s of states) if (!layer.has(s)) layer.set(s, edges.some((e) => e.from === "*" && e.to === s) ? 1 : reached + 1);
  const ids = ["[*]", ...(any ? ["*"] : []), ...states];
  const cols = Array.from({ length: Math.max(...layer.values()) + 1 }, () => []); ids.forEach((id) => cols[layer.get(id)].push(id));
  const W = (id) => id === "[*]" ? 16 : Math.max(76, 22 + 7.4 * (id === "*" ? 9 : id.length)), H = 34, GX = 118, GY = 30, P = 24;
  const widths = cols.map((c) => Math.max(16, ...c.map(W))), heights = cols.map((c) => Math.max(0, c.length * (H + GY) - GY)), maxH = Math.max(H, ...heights), pos = new Map();
  let x = P; cols.forEach((c, i) => { let y = P + 34 + (maxH - heights[i]) / 2; c.forEach((id) => { const w = W(id); pos.set(id, { x: x + (widths[i] - w) / 2, y, w, h: H, l: i }); y += H + GY; }); x += widths[i] + GX; });
  const L = { pos, edges, width: x - GX + P + 60, height: maxH + P * 2 + 80 };
  layoutCache.set(ck, L); return L;
}
function path(a, b, bend) {
  if (a === b) { const cx = a.x + a.w / 2; return { d: `M${cx - 12} ${a.y} C${cx - 30} ${a.y - 44},${cx + 30} ${a.y - 44},${cx + 12} ${a.y}`, x: cx, y: a.y - 38 }; }
  if (b.l > a.l) { const ax = a.x + a.w, ay = a.y + a.h / 2, bx = b.x, by = b.y + b.h / 2, dx = (bx - ax) / 2; return { d: `M${ax} ${ay} C${ax + dx} ${ay},${bx - dx} ${by},${bx} ${by}`, x: (ax + bx) / 2, y: (ay + by) / 2 - 6 }; }
  if (b.l === a.l) { const x1 = a.x + a.w, y1 = a.y + a.h / 2, x2 = b.x + b.w, y2 = b.y + b.h / 2, o = Math.max(x1, x2) + 34 + 16 * bend.n; return { d: `M${x1} ${y1} C${o} ${y1},${o} ${y2},${x2} ${y2}`, x: o - 2, y: (y1 + y2) / 2 + 4 }; }
  const sx = a.x + a.w / 2, ex = b.x + b.w / 2, dn = bend.down, sy = dn ? a.y + a.h : a.y, ey = dn ? b.y + b.h : b.y, off = (dn ? 1 : -1) * (40 + 18 * bend.n + Math.abs(sx - ex) * 0.1), my = (dn ? Math.max(sy, ey) : Math.min(sy, ey)) + off;
  return { d: `M${sx} ${sy} C${sx} ${my},${ex} ${my},${ex} ${ey}`, x: (sx + ex) / 2, y: my + (dn ? -4 : 12) };
}

// ---------------- the world: every machine as a cluster ----------------
let clusters = [];
function packClusters() {
  clusters = []; let x = 0, y = 0, rowH = 0; const maxW = 2100;
  for (const m of model.machines) {
    const L = layout(m), w = L.width + 20, h = L.height + 40;
    if (x + w > maxW && x > 0) { x = 0; y += rowH + 70; rowH = 0; }
    clusters.push({ m, x, y, w, h }); x += w + 70; rowH = Math.max(rowH, h);
  }
}
function walkMarks() {
  const st = new Set(), ed = new Set();
  if (!ST.walk) return { st, ed };
  const upto = ST.walk.steps.slice(0, ST.walk.i + 1);
  for (const s of upto) { if (s.type === "state") st.add(s.state); if (s.type === "edge") ed.add(s.key); }
  return { st, ed };
}
function clusterSVG(c) {
  const m = c.m, L = layout(m), on = m.name === machine().name, parts = [], placed = [], sides = { up: 0, down: 0 }, right = new Map();
  const marks = on ? walkMarks() : { st: new Set(), ed: new Set() };
  const focusT = on && ST.mode === "compare" && ST.focusChange ? ST.focusChange : null;
  L.edges.forEach((e) => {
    const a = L.pos.get(e.from), b = L.pos.get(e.to); if (!a || !b) return;
    let bend = null;
    if (a !== b && b.l === a.l) { const n = right.get(a.l) || 0; right.set(a.l, n + 1); bend = { n }; }
    else if (a !== b && b.l < a.l) { const dn = a.y > b.y; bend = { down: dn, n: dn ? sides.down++ : sides.up++ }; }
    const p = path(a, b, bend), text = [...e.labels].join(", "), t = text.length > 28 ? text.slice(0, 27) + "…" : text, tw = 6.2 * t.length + 8;
    for (let k = 0; k < 8 && placed.some((r) => Math.abs(r.x - p.x) < (r.w + tw) / 2 && Math.abs(r.y - p.y) < 15); k++) p.y += 15; placed.push({ x: p.x, y: p.y, w: tw });
    const cls = ["ed"]; if (e.low) cls.push("low"); if (e.diff && ST.mode === "compare") cls.push(e.diff);
    if (on && ST.edge === e.key) cls.push("sel"); else if (marks.ed.has(e.key)) cls.push("walked");
    if (focusT && !(focusT.t && e.transitions.includes(focusT.t)) && !(focusT.target?.state && e.to === focusT.target.state)) cls.push("dim2");
    parts.push(`<g class="${cls.join(" ")}" data-edge="${esc(e.key)}" data-m="${esc(m.name)}"><title>${esc(text)}</title><path class="v" d="${p.d}" marker-end="url(#ar-${e.diff && ST.mode === "compare" ? e.diff : on && (ST.edge === e.key || marks.ed.has(e.key)) ? "on" : "n"})"/><path d="${p.d}" stroke="transparent" stroke-width="12" fill="none"/><rect x="${p.x - tw / 2}" y="${p.y - 11}" width="${tw}" height="15" rx="3"/><text x="${p.x}" y="${p.y}" text-anchor="middle">${esc(t)}</text></g>`);
  });
  for (const [id, p] of L.pos) {
    if (id === "[*]") { parts.push(`<circle class="dotw${on && ST.walk ? " on" : ""}" cx="${p.x + 8}" cy="${p.y + 17}" r="6"/>`); continue; }
    const s = m.states.find((x) => x.value === id), cls = ["st"];
    if (id === "*") cls.push("any"); if (s?.initial) cls.push("ini"); if (s?.neverWritten) cls.push("nev");
    if (s?.diff && ST.mode === "compare") cls.push(s.diff);
    if (on && ST.state === id) cls.push("sel"); else if (marks.st.has(id)) cls.push("walked");
    if (focusT && focusT.target?.state && focusT.target.state !== id) cls.push("dim2");
    parts.push(`<g class="${cls.join(" ")}" data-state="${esc(id)}" data-m="${esc(m.name)}"><rect x="${p.x}" y="${p.y}" width="${p.w}" height="${p.h}" rx="10"/>${s?.terminalCandidate && id !== "*" ? `<rect class="in" x="${p.x + 3}" y="${p.y + 3}" width="${p.w - 6}" height="${p.h - 6}" rx="7"/>` : ""}<text x="${p.x + p.w / 2}" y="${p.y + 21.5}" text-anchor="middle">${esc(id === "*" ? "any state" : id)}</text></g>`);
  }
  const dim = (ST.walk || ST.focusChange) && !on;
  const sub = [m.app, !m.lifecycle && "value kind", ST.mode === "compare" && m.diff && { add: "new in head", rem: "removed in head", chg: "changed" }[m.diff]].filter(Boolean).join(", ");
  return `<g class="cl${on ? " on" : ""}${dim ? " dim" : ""}${ST.mode === "compare" && m.diff ? " " + m.diff : ""}" transform="translate(${c.x},${c.y})" data-cl="${esc(m.name)}">
    <rect class="frame" width="${c.w}" height="${c.h}" rx="16"/><text class="title" x="22" y="30">${esc(m.name)}</text>
    <text class="sub" x="22" y="48">${esc(sub)}</text><line class="div" x1="0" x2="${c.w}" y1="60" y2="60"/><g transform="translate(10,30)">${parts.join("")}</g></g>`;
}
const markers = () => ["n", "on", "add", "rem", "chg"].map((k) => `<marker id="ar-${k}" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path d="M0 0L10 5L0 10z" fill="var(--${{ n: "eline", on: "acc", add: "add", rem: "rem", chg: "chg" }[k]})"/></marker>`).join("");

// ---------------- camera ----------------
const cam = { x: 0, y: 0, k: 0.7 };
let anim = null, needFit = true;
function applyCam() { if (disposed) return; const g = document.getElementById("cam"); if (g) g.setAttribute("transform", `translate(${cam.x},${cam.y}) scale(${cam.k})`); }
function canvasRect() { return document.querySelector<HTMLElement>(".canvas")?.getBoundingClientRect() || { width: innerWidth, height: innerHeight, left: 0, top: 0 }; }
function camFor(box, maxK = 1.35, pad = 70) {
  const r = canvasRect(), bottomPad = ST.walk ? 150 : 40;
  const k = Math.min(maxK, (r.width - pad * 2) / box.w, (r.height - pad - bottomPad) / box.h);
  return { k, x: (r.width - box.w * k) / 2 - box.x * k, y: (r.height - bottomPad + pad / 2 - box.h * k) / 2 - box.y * k };
}
function flyTo(box, maxK) {
  const to = camFor(box, maxK), from = { ...cam }, t0 = performance.now(), dur = 420;
  cancelAnimationFrame(anim);
  const step = (now) => { const p = Math.min(1, (now - t0) / dur), e = 1 - Math.pow(1 - p, 3); cam.x = from.x + (to.x - from.x) * e; cam.y = from.y + (to.y - from.y) * e; cam.k = from.k + (to.k - from.k) * e; applyCam(); if (p < 1) anim = requestAnimationFrame(step); };
  anim = requestAnimationFrame(step);
}
function worldBox(m, ids = null) {
  const c = clusters.find((k) => k.m.name === m.name); if (!c) return null;
  if (!ids) return { x: c.x, y: c.y, w: c.w, h: c.h };
  const L = layout(m), ps = ids.map((id) => L.pos.get(id)).filter(Boolean); if (!ps.length) return { x: c.x, y: c.y, w: c.w, h: c.h };
  const x1 = Math.min(...ps.map((p) => p.x)), y1 = Math.min(...ps.map((p) => p.y)), x2 = Math.max(...ps.map((p) => p.x + p.w)), y2 = Math.max(...ps.map((p) => p.y + p.h));
  return { x: c.x + 10 + x1 - 90, y: c.y + 30 + y1 - 70, w: x2 - x1 + 180, h: y2 - y1 + 140 };
}
function fitAll() { const w = Math.max(...clusters.map((c) => c.x + c.w)), h = Math.max(...clusters.map((c) => c.y + c.h)); Object.assign(cam, camFor({ x: 0, y: 0, w, h }, 1)); applyCam(); }

// ---------------- walks ----------------
/** The step that enters a state through an edge. */
function edgeStep(m, e) { return { type: "edge", key: e.key, from: e.from, to: e.to, t: e.transitions.find((t) => t.diff !== "rem") || e.transitions[0], e }; }
function startWalk(m) {
  const L = layout(m), first = L.edges.find((e) => e.from === "[*]");
  const steps = first ? [edgeStep(m, first), { type: "state", state: first.to }] : [{ type: "state", state: m.states[0]?.value }];
  ST.walk = { m: m.name, steps, i: 0 }; ST.focusChange = null; applyStep();
}
function choicesAt(m, state) {
  return layout(m).edges.filter((e) => e.from === state || (e.from === "*" && e.to !== state)).filter((e) => !(ST.mode === "compare" && e.diff === "rem" && false));
}
function scenarios(m) {
  const L = layout(m), out = [], starts = L.edges.filter((e) => e.from === "[*]");
  const go = (state, steps, seen) => {
    if (out.length > 16) return;
    const next = L.edges.filter((e) => e.from === state && e.to !== state && !seen.has(e.to));
    if (!next.length) { out.push(steps); return; }
    for (const e of next) go(e.to, [...steps, edgeStep(m, e), { type: "state", state: e.to }], new Set([...seen, e.to]));
  };
  for (const e of starts) go(e.to, [edgeStep(m, e), { type: "state", state: e.to }], new Set([e.to]));
  out.sort((a, b) => b.length - a.length);
  return out.map((steps, i) => {
    const states = steps.filter((s) => s.type === "state").map((s) => s.state);
    const edges = steps.filter((s) => s.type === "edge");
    const end = states[states.length - 1];
    const main = out[0].filter((s) => s.type === "edge").map((s) => s.key);
    const turn = edges.find((s) => !main.includes(s.key));
    const diff = ST.mode === "compare" ? (edges.some((s) => s.e.diff === "rem") ? "rem" : edges.some((s) => s.e.diff === "add") || states.some((v) => m.states.find((x) => x.value === v)?.diff === "add") ? "add" : edges.some((s) => s.e.diff === "chg") ? "chg" : null) : null;
    return { steps, states, title: i === 0 ? `Main path to ${end}` : `Ends at ${end}${turn ? ` via ${[...turn.e.labels][0]} from ${turn.from === "[*]" ? "start" : turn.from}` : ""}`, diff };
  });
}
function applyStep() {
  const w = ST.walk; if (!w) return;
  const m = model.machines.find((x) => x.name === w.m), s = w.steps[w.i];
  ST.machine = m.name;
  if (s.type === "edge") {
    ST.edge = s.key; ST.state = null;
    if (s.t) { ST.file = s.t.write.file; ST.line = s.t.write.line; ST.side = s.t.side || "head"; ST.focusT = s.t; }
  } else { ST.state = s.state; ST.edge = null; }
  render();
  const ids = s.type === "edge" ? [s.from, s.to] : [s.state, ...(w.steps[w.i - 1]?.type === "edge" ? [w.steps[w.i - 1].from] : [])];
  flyTo(worldBox(m, ids), 1.3);
}
function stepWalk(d) {
  const w = ST.walk; if (!w) return;
  const m = model.machines.find((x) => x.name === w.m), v = flow();
  if (d > 0 && w.i === w.steps.length - 1) {
    if (v === "scenarios") { ST.playing = false; return render(); }
    const cur = w.steps[w.i]; if (cur.type !== "state") return;
    const ch = choicesAt(m, cur.state);
    if (ch.length !== 1) { ST.playing = false; return render(); } // the user picks a branch
    w.steps.push(edgeStep(m, ch[0]), { type: "state", state: ch[0].to });
  }
  w.i = Math.max(0, Math.min(w.steps.length - 1, w.i + d)); applyStep();
}
function choose(key) {
  const w = ST.walk, m = model.machines.find((x) => x.name === w.m), e = layout(m).edges.find((x) => x.key === key);
  w.steps = w.steps.slice(0, w.i + 1); w.steps.push(edgeStep(m, e), { type: "state", state: e.to }); w.i++; applyStep();
}
let timer = null;
function togglePlay() {
  ST.playing = !ST.playing; clearInterval(timer);
  if (ST.playing) {
    if (!ST.walk) startWalk(machine());
    timer = setInterval(() => {
      const w = ST.walk; if (!ST.playing || !w) return clearInterval(timer);
      const m = model.machines.find((x) => x.name === w.m), cur = w.steps[w.i];
      if (flow() === "choices" && w.i === w.steps.length - 1 && cur.type === "state") {
        const ch = choicesAt(m, cur.state).filter((e) => !w.steps.some((s) => s.type === "state" && s.state === e.to));
        if (!ch.length) { ST.playing = false; clearInterval(timer); return render(); }
        w.steps.push(edgeStep(m, ch[0]), { type: "state", state: ch[0].to });
      }
      if (w.i >= w.steps.length - 1) { ST.playing = false; clearInterval(timer); return render(); }
      w.i++; applyStep();
    }, 1100);
  }
  render();
}
function endWalk() { ST.walk = null; ST.playing = false; clearInterval(timer); ST.edge = null; render(); flyTo(worldBox(machine()), 1.1); }
// Compare mode: walking goes through the change list.
function changeWalk(d) {
  const list = model.changes; if (!list.length) return;
  ST.ci = ST.ci == null ? 0 : (ST.ci + d + list.length) % list.length;
  const c = list[ST.ci], m = model.machines.find((x) => x.name === c.m);
  ST.machine = m.name; ST.focusChange = c; ST.walk = null;
  ST.state = c.target?.state || null; ST.edge = null;
  if (c.t) { const e = layout(m).edges.find((e) => e.transitions.includes(c.t)); if (e) ST.edge = e.key; ST.file = c.t.write.file; ST.line = c.t.write.line; ST.side = c.t.side || "head"; ST.focusT = c.t; }
  else if (c.file) { ST.file = c.file.file; ST.line = c.file.line; ST.side = "head"; ST.focusT = null; }
  ST.bottomTab = c.schema ? "schema" : "code";
  render();
  const e = ST.edge && layout(m).edges.find((x) => x.key === ST.edge);
  flyTo(worldBox(m, e ? [e.from, e.to] : ST.state ? [ST.state] : null), 1.3);
}

// ---------------- code: highlight, diff ----------------
/** JSON as theme-coloured tokens: keys as properties, values by kind. */
function hlJSON(text) {
  return esc(text).replace(/(&quot;(?:[^&]|&(?!quot;))*?&quot;)(\s*:)?|\b(-?\d+(?:\.\d+)?)\b|\b(true|false|null)\b|([{}[\],])/g, (all, str, colon, num, kw, p) => str ? (colon ? `<span class="tok-p">${str}</span>${colon}` : `<span class="tok-s">${str}</span>`) : num ? `<span class="tok-n">${num}</span>` : kw ? `<span class="tok-k">${kw}</span>` : `<span class="tok-o">${p}</span>`);
}
function writesIn(file) {
  const out = new Map();
  for (const m of model.machines) for (const t of m.transitions) if (t.write.file === file && (t.side || "head") !== "base") (out.get(t.write.line) || out.set(t.write.line, []).get(t.write.line)).push({ m, t });
  return out;
}
function sourceHTML() {
  if (!ST.file) return `<div class="empty">Walk the flow or click a transition, and its code shows here.</div>`;
  const head = sourceOf(ST.file, "head"), base = ST.mode === "compare" ? sourceOf(ST.file, "base") : null;
  const diff = ST.mode === "compare" && head != null && base != null && head !== base && ST.srcView === "diff";
  const ops = diff ? lineDiff(base.split("\n"), head.split("\n")) : null;
  const text = diff ? ops.map((o) => o.s).join("\n") : (ST.side === "base" ? base ?? head : head ?? base) ?? "";
  const line = diff ? ops.findIndex((o) => ST.side === "base" ? o.a === ST.line && o.t !== "+" : o.b === ST.line && o.t !== "-") + 1 : ST.line;
  const marks = ST.side === "base" || diff ? [] : [...writesIn(ST.file).keys()];
  return `<marco-source data-props="${esc(JSON.stringify({ text, line, marks, ops, file: ST.file, side: ST.side }))}"></marco-source>`;
}

// ---------------- panes ----------------
const I = (d) => `<svg class="i" viewBox="0 0 16 16">${d}</svg>`;
const ic = {
  search: I('<circle cx="7" cy="7" r="4.5"/><path d="M10.5 10.5 14 14"/>'),
  close: I('<path d="M4 4l8 8M12 4l-8 8"/>'),
  plus: I('<path d="M8 3v10M3 8h10"/>'), minus: I('<path d="M3 8h10"/>'),
  fit: I('<path d="M2.5 6V2.5H6M10 2.5h3.5V6M13.5 10v3.5H10M6 13.5H2.5V10"/>'),
  target: I('<rect x="3.5" y="3.5" width="9" height="9" rx="1"/><path d="M8 1v2.5M8 12.5V15M1 8h2.5M12.5 8H15"/>'),
  back: I('<path d="M10 3.5 5.5 8l4.5 4.5"/>'), next: I('<path d="M6 3.5 10.5 8 6 12.5"/>'),
  play: I('<path d="M5 3.5v9l7-4.5z"/>'), pause: I('<path d="M5.5 3.5v9M10.5 3.5v9"/>'),
  restart: I('<path d="M3 8a5 5 0 1 0 1.5-3.5"/><path d="M3 2.5V5h2.5"/>'),
  sun: I('<circle cx="8" cy="8" r="3"/><path d="M8 1.5v1.5M8 13v1.5M1.5 8H3M13 8h1.5M3.4 3.4l1 1M11.6 11.6l1 1M3.4 12.6l1-1M11.6 4.4l1-1"/>'),
  palette: I('<path d="M8 1.8a6.2 6.2 0 1 0 0 12.4c1 0 1.4-.6 1.4-1.3 0-.9-.8-1.2-.8-2.1 0-.8.6-1.3 1.4-1.3h1.6c1.6 0 2.6-1.2 2.6-2.8C14.2 4 11.6 1.8 8 1.8z"/><circle cx="5" cy="6.5" r=".8"/><circle cx="7.6" cy="4.6" r=".8"/><circle cx="10.6" cy="5.4" r=".8"/>'),
  upload: I('<path d="M8 10.5V2.5M5 5.5l3-3 3 3M2.5 10.5v3h11v-3"/>'), download: I('<path d="M8 2.5v8M5 7.5l3 3 3-3M2.5 10.5v3h11v-3"/>'),
  monitor: I('<rect x="1.5" y="2.5" width="13" height="9" rx="1"/><path d="M5.5 14h5M8 11.5V14"/>'),
  moon: I('<path d="M13 9.5A5.5 5.5 0 0 1 6.5 3a5.5 5.5 0 1 0 6.5 6.5z"/>'),
};
/* The mark: where you were, and where you are now (highlighted). Drawn in the theme's ink
   and highlighter, so it follows the theme; plans/mockups/icons/marco.svg is the fixed app icon. */
const MARK = `<svg viewBox="0 0 32 32" aria-hidden="true"><rect width="32" height="32" fill="var(--ink)"/><rect x="4.5" y="11" width="8" height="10" rx="2.6" fill="none" stroke="var(--canvas)" stroke-width="2.2"/><path d="M12.5 16h3.5" stroke="var(--canvas)" stroke-width="2.2"/><rect x="16" y="6.5" width="12" height="19" rx="3.6" fill="var(--mark)"/></svg>`;
const icon = { left: `<svg class="i" viewBox="0 0 16 16"><rect x="1.5" y="2.5" width="13" height="11" rx="2"/><path d="M6 2.5v11"/><path d="M2.5 5h2M2.5 7h2" /></svg>`, bottom: `<svg class="i" viewBox="0 0 16 16"><rect x="1.5" y="2.5" width="13" height="11" rx="2"/><path d="M1.5 9.5h13"/></svg>`, right: `<svg class="i" viewBox="0 0 16 16"><rect x="1.5" y="2.5" width="13" height="11" rx="2"/><path d="M10 2.5v11"/></svg>` };
function explorerHTML() {
  const tabs = ST.mode === "compare" ? ["changes", "machines", "files"] : flow() === "scenarios" ? ["machines", "scenarios", "files"] : ["machines", "files"];
  if (!tabs.includes(ST.leftTab)) ST.leftTab = tabs[0];
  let body = "";
  if (ST.leftTab === "machines") {
    const life = model.machines.filter((m) => m.lifecycle), kinds = model.machines.filter((m) => !m.lifecycle);
    const row = (m) => `<button class="row${m.name === machine().name ? " on" : ""}" data-pick="${esc(m.name)}"><span class="mk ${ST.mode === "compare" ? m.diff || "" : m.lifecycle ? "life" : ""}"></span><span class="n mono">${esc(m.name)}</span><small>${m.states.length}</small></button>`;
    body = `<div class="group">Lifecycles</div>${life.map(row).join("")}${kinds.length ? `<div class="group">Value kinds</div>${kinds.map(row).join("")}` : ""}`;
  } else if (ST.leftTab === "files") {
    const files = new Map();
    for (const m of model.machines) for (const t of m.transitions) if ((t.side || "head") !== "base") files.set(t.write.file, (files.get(t.write.file) || 0) + 1);
    body = [...files].sort().map(([f, n]) => `<button class="row${f === ST.file ? " on" : ""}" data-file="${esc(f)}"><span class="n" title="${esc(f)}">${esc(f)}</span><small>${n}</small></button>`).join("");
  } else if (ST.leftTab === "changes") {
    body = model.changes.length ? model.changes.map((c, i) => `<button class="row${ST.ci === i ? " on" : ""}" data-change="${i}"><span class="mk ${c.kind}"></span><span class="n" title="${esc(c.text)}">${esc(c.text)}</span></button>`).reduce((acc, html, i) => { const c = model.changes[i], prev = model.changes[i - 1]; return acc + (prev?.m !== c.m ? `<div class="group">${esc(c.m)}</div>` : "") + html; }, "") : `<div class="empty">No state changes between these refs.</div>`;
  } else if (ST.leftTab === "scenarios") {
    const sc = scenarios(machine());
    body = `<div class="group">${esc(machine().name)}</div>` + sc.map((s, i) => `<button class="row${ST.walk && ST.scenario === i ? " on" : ""}" data-scenario="${i}" title="${esc(s.states.join(" → "))}"><span class="mk ${s.diff || ""}"></span><span class="n">${esc(s.title)}<span class="two">${esc(s.states.join(" → "))}</span></span></button>`).join("");
  }
  return `<div class="ptabs">${tabs.map((t) => `<button class="${ST.leftTab === t ? "on" : ""}" data-ltab="${t}">${t[0].toUpperCase() + t.slice(1)}${t === "changes" ? `<span class="count">${model.changes.length}</span>` : ""}</button>`).join("")}<span class="sp"></span><button class="x" data-toggle="left" title="Hide explorer${keyHint("panes.left")}">${ic.close}</button></div><div class="pbody">${body}</div>`;
}
function exampleFor(m, state) {
  const sh = m.shapes?.[0]; if (!sh) return null;
  if (sh.examples[state]) return sh.examples[state];
  const ex = sh.examples["*"]; if (!ex || typeof ex !== "object" || !m.states.some((s) => s.value === state)) return ex ?? null;
  const field = (m.holders?.[0] || "").split(".").pop();
  return field && field in ex ? { ...ex, [field]: state } : ex;
}
function shapeHTML(m, state) {
  if (ST.mode === "compare" && (m.head || m.base)?.shapes?.[0]) return schemaHTML(m, perState(m.head || m.base) ? state : null, true);
  const ex = exampleFor(m, state); if (!ex) return "";
  if (ST.mode !== "compare" || !m.shapeDiff?.length) return `<pre class="json">${hlJSON(JSON.stringify(ex, null, 2))}</pre>`;
  // Show the head example with added fields marked, and removed fields struck through.
  const key = m.shapes[0].examples[state] ? state : "*";
  const adds = new Set(m.shapeDiff.filter((f) => f.state === key && f.diff === "add").map((f) => f.path.split(".")[0].replace("[]", "")));
  const rems = m.shapeDiff.filter((f) => f.state === key && f.diff === "rem");
  const lines = JSON.stringify(ex, null, 2).split("\n").map((l) => { const k = l.match(/^\s{2}"([^"]+)"/)?.[1]; const deep = m.shapeDiff.some((f) => f.state === key && f.diff === "add" && f.path.startsWith(k + ".")); return `<span class="${k && (adds.has(k) && !deep) ? "add" : ""}">${esc(l)}${k && deep ? `  <span style="color:var(--add)">// ${esc(m.shapeDiff.filter((f) => f.state === key && f.diff === "add" && f.path.startsWith(k + ".")).map((f) => "+" + f.path).join(", "))}</span>` : ""}</span>`; });
  return `<pre class="json">${lines.join("\n")}${rems.map((f) => `\n<span class="rem">  "${esc(f.path)}"</span>`).join("")}</pre>`;
}
const DIFFWORD = { add: "added", rem: "removed", chg: "changed", moved: "moved" };
function transitionCard(t, opts: { to?: boolean } = {}) {
  const d = ST.mode === "compare" ? t.diff : null;
  const was = t.was ? `<div class="was">was ${t.moved ? `in ${esc(t.was.trigger)} (${esc(short(t.was.write.file))}:${t.was.write.line})` : `from ${esc(t.was.from.join(", "))}${guardsOf(t.was).length ? ", if " + esc(guardsOf(t.was).join("; ")) : ""}`}</div>` : "";
  const from = t.initial ? "starts it" : `from <span class="sv">${esc(t.from.map((f) => f === "*" ? "any" : f).join(", "))}</span>`;
  return `<div class="it${d ? " " + d : ""}"><div class="top2"><span><b>${esc(t.event ? "on " + t.event : label(t))}</b> ${from}${opts.to ? ` → <span class="sv">${esc(t.to.join(", "))}</span>` : ""}</span>${d ? `<span class="tag ${d}">${t.moved ? "moved" : DIFFWORD[d]}</span>` : ""}</div>
    ${guardsOf(t).length ? `<div class="g">if ${esc(guardsOf(t).join("; "))}</div>` : ""}${t.fromSource === "sequence" ? `<div class="g">prior state from an earlier write</div>` : ""}${was}
    <div class="meta"><a class="loc" data-src="${esc(t.write.file)}" data-line="${t.write.line}" data-side="${t.side || "head"}">${esc(short(t.write.file))}:${t.write.line}</a><span>in ${esc(t.trigger)}</span>${t.provenance.confidence === "high" ? "" : `<span class="conf ${t.provenance.confidence}" title="${esc(t.provenance.reason || "")}">${t.provenance.confidence} confidence</span>`}</div>${t.provenance.confidence !== "high" && t.provenance.reason ? `<div class="why">${esc(t.provenance.reason[0].toUpperCase() + t.provenance.reason.slice(1))}.</div>` : ""}</div>`;
}
function inspectorHTML() {
  const m = machine(); let body;
  const none = (s) => `<div class="none">${s}</div>`;
  if (ST.edge) {
    const e = layout(m).edges.find((x) => x.key === ST.edge);
    body = `<div class="head"><h2>${esc(e.from === "[*]" ? "start" : e.from === "*" ? "any" : e.from)} → ${esc(e.to)}</h2><div class="sub"><span>in ${esc(m.name)}</span><span>${e.transitions.length} write${e.transitions.length === 1 ? "" : "s"}</span></div></div>
      ${e.transitions.map((t) => transitionCard(t)).join("")}
      <h4>${ST.mode === "compare" ? "Schema after, against base" : "Shape after"}</h4>${shapeHTML(m, e.to) || none("No shape recorded.")}`;
  } else if (ST.state) {
    const s = m.states.find((x) => x.value === ST.state);
    const ins = m.transitions.filter((t) => t.to.includes(ST.state)), outs = layout(m).edges.filter((e) => e.from === ST.state);
    const facts = [s?.initial && "initial", s?.terminalCandidate && "nothing leaves it", ST.mode === "compare" && s?.diff && (s.diff === "add" ? "new in head" : "removed in head"), s?.unreachable && "no longer reachable"].filter(Boolean);
    body = `<div class="head"><h2>${esc(ST.state)}</h2><div class="sub"><span>in ${esc(m.name)}</span>${facts.map((f) => `<span>${f}</span>`).join("")}</div></div>
      ${s?.neverWritten ? `<div class="it chg">No write produces this state.</div>` : ""}
      <h4>Arrives from</h4>${ins.map((t) => transitionCard(t)).join("") || none("Nothing writes it.")}
      <h4>Leaves to</h4>${outs.length ? outs.map((e) => `<div class="it${ST.mode === "compare" && e.diff ? " " + e.diff : ""}"><span class="sv">${esc(e.to)}</span> <span style="color:var(--muted)">via ${esc([...e.labels].join(", "))}</span></div>`).join("") : none("Nothing leaves this state.")}
      <h4>${ST.mode === "compare" ? "Schema, against base" : "Shape in this state"}</h4>${shapeHTML(m, ST.state) || none("No shape recorded.")}`;
  } else {
    const ch = model.changes.filter((c) => c.m === m.name);
    body = `<div class="head"><h2>${esc(m.name)}</h2><div class="sub"><span>${esc(m.app || "")}</span><span>${m.kind === "explicit" ? "declared in code" : "inferred from writes"}</span>${m.provenance && m.provenance.confidence !== "high" ? `<span class="conf ${m.provenance.confidence}" title="${esc(m.provenance.reason || "")}">${m.provenance.confidence} confidence: ${esc(m.provenance.reason || "")}</span>` : ""}${ST.mode === "compare" && m.diff ? `<span class="tag ${m.diff}">${{ add: "new in head", rem: "removed in head", chg: "changed" }[m.diff]}${m.renamedFrom ? ", was " + esc(m.renamedFrom) : ""}</span>` : ""}</div></div>
      <h4>States</h4><div class="statelist">${m.states.map((s) => `<button class="${ST.mode === "compare" ? s.diff || "" : ""}" data-state="${esc(s.value)}" data-m="${esc(m.name)}">${esc(s.value)}</button>`).join("")}</div>
      ${ST.mode === "compare" && ch.length ? `<h4>Changes</h4>${ch.map((c) => `<div class="it ${c.kind}" data-change="${model.changes.indexOf(c)}">${esc(c.text)}</div>`).join("")}` : ""}
      <h4>Writes</h4>${drawn(m).map((t) => transitionCard(t, { to: true })).join("")}
      ${m.shapes?.[0] ? `<h4>${ST.mode === "compare" ? "Schema, against base" : "Shape"}</h4>${ST.mode === "compare" && perState(m.head || m.base) ? `<div class="none">Per state. Pick a state, or open the Schema tab.</div>` : shapeHTML(m, Object.keys(m.shapes[0].examples)[0])}` : ""}`;
  }
  return `<div class="ptabs"><button class="on">Inspector</button><span class="sp"></span><button class="x" data-toggle="right" title="Hide inspector${keyHint("panes.right")}">${ic.close}</button></div><div class="pbody ins">${body}</div>`;
}
function schemaRowsHTML(rows) {
  const enumDiff = (r) => { const was = new Set(r.was?.enumv || []), now = new Set(r.enumv); return [...r.enumv.map((v) => was.has(v) || !r.was ? esc(JSON.stringify(v)) : `<ins>${esc(JSON.stringify(v))}</ins>`), ...(r.was?.enumv || []).filter((v) => !now.has(v)).map((v) => `<del>${esc(JSON.stringify(v))}</del>`)].join(" | "); };
  return rows.map((r) => `<div class="r${r.diff ? " " + r.diff : ""}"><span class="sg">${{ add: "+", rem: "−", chg: "~" }[r.diff] || ""}</span><span class="p">${esc(r.path)}${r.req ? "" : `<span class="opt">?</span>`}</span><span class="t">${r.enumv && r.was?.enumv ? enumDiff(r) : esc(r.type)}${r.diff === "chg" && !(r.enumv && r.was?.enumv) ? `<span class="was">was ${esc(r.was.type)}${r.was.req === r.req ? "" : r.was.req ? ", required" : ", optional"}</span>` : ""}</span></div>`).join("");
}
/** The schema of one state, or of every state, as a field list; in compare mode as a diff against base. */
function schemaHTML(m, state, compact = false) {
  const cmp = ST.mode === "compare", hm = cmp ? m.head : m, bm = cmp ? m.base : null;
  if (!(hm || bm)?.shapes?.[0]) return `<div class="empty">No schema recorded for ${esc(m.name)}.</div>`;
  const ps = perState(hm || bm);
  const block = (st) => {
    const h = hm ? stateSchema(hm, st) : null, b = bm ? stateSchema(bm, st) : null;
    const rows = cmp ? schemaDiff(b, h) : schemaRows(h).map((r) => ({ ...r, diff: null }));
    const head = !h && b ? "removed in head" : h && !b && cmp && bm ? "new in head" : rows.some((r) => r.diff) ? "changed" : cmp ? "unchanged" : "";
    return { st, rows, head };
  };
  if (!ps) { const b = block(null); return `<div class="schema">${compact ? "" : `<div class="sh"><b>${esc(m.name)}</b><span>one schema for every state</span>${b.head ? `<span class="tag ${b.head === "changed" ? "chg" : ""}">${b.head}</span>` : ""}</div>`}${schemaRowsHTML(b.rows)}</div>`; }
  const states = state ? [state] : m.states.map((s) => s.value);
  const blocks = states.map(block).filter((b) => b.rows.length);
  return `<div class="schema">${blocks.map((b) => `${compact && state ? "" : `<div class="sh"><b>${esc(b.st)}</b>${b.head ? `<span class="tag ${{ changed: "chg", "new in head": "add", "removed in head": "rem" }[b.head] || ""}">${b.head}</span>` : ""}</div>`}${!state && cmp && b.head === "unchanged" ? `<div class="same">${b.rows.length} fields, unchanged</div>` : schemaRowsHTML(b.rows)}`).join("") || `<div class="empty">No schema for ${esc(state || m.name)}.</div>`}</div>`;
}
function sourcePaneHTML() {
  const canDiff = ST.mode === "compare" && ST.file && sourceOf(ST.file, "head") != null && sourceOf(ST.file, "base") != null && sourceOf(ST.file, "head") !== sourceOf(ST.file, "base");
  const m = machine(), st = ST.state || (ST.edge ? layout(m).edges.find((e) => e.key === ST.edge)?.to : null), tab = ST.bottomTab;
  const tabs = `<button class="${tab === "code" ? "on" : ""}" data-btab="code">Code</button><button class="${tab === "schema" ? "on" : ""}" data-btab="schema">Schema${ST.mode === "compare" && m.shapeDiff?.length ? `<span class="count">${m.shapeDiff.length}</span>` : ""}</button>`;
  const title = tab === "code" ? (ST.file ? esc(ST.file) + (ST.line ? ":" + ST.line : "") : "") : esc(m.name) + (st && perState(m.head || m) ? " / " + esc(st) : "");
  return `<div class="ptabs">${tabs}<span class="title" style="color:var(--muted)">${title}</span>
    ${tab === "code" && canDiff ? `<span class="seg2"><button class="${ST.srcView === "diff" ? "on" : ""}" data-srcview="diff">Diff</button><button class="${ST.srcView === "file" ? "on" : ""}" data-srcview="file">File</button></span>` : ""}
    ${tab === "code" && ST.file ? `<button class="x" data-editor title="Open in VS Code">Open in editor</button>` : ""}<span class="sp"></span><button class="x" data-toggle="bottom" title="Hide${keyHint("panes.bottom")}">${ic.close}</button></div><div class="pbody" id="srcbody">${tab === "code" ? sourceHTML() : schemaHTML(m, st && perState(m.head || m) ? st : null)}</div>`;
}

// ---------------- walk bar ----------------
function walkbarHTML() {
  const v = flow();
  if (ST.mode === "compare") {
    const n = model.changes.length, c = ST.ci != null ? model.changes[ST.ci] : null, r = dataset().compare;
    return `<div class="walkbar"><div class="ctl"><button class="btn" data-cw="-1" title="Previous change ([)">${ic.back}</button><button class="btn" data-cw="1" title="Next change (])">${ic.next}</button>
      <div class="what">${c ? `<span class="n">${ST.ci + 1}/${n}</span><b>${esc(c.m)}</b>&ensp;${esc(c.text)}` : `${n} state change${n === 1 ? "" : "s"} between <b>${esc(r.baseRef.name)}</b> and <b>${esc(r.headRef.name)}</b>`}</div>
      ${c ? "" : `<button class="btn pri" data-cw="1">Step through changes</button>`}<span class="kbd">${esc([bindings(ST.kover)["walk.prev"], bindings(ST.kover)["walk.next"]].filter(Boolean).map(fmtChord).join(" "))}</span></div></div>`;
  }
  const w = ST.walk, m = machine();
  if (!w) return `<div class="walkbar"><div class="ctl"><div class="what"><b>${esc(m.name)}</b>&ensp;${m.states.length} states, ${drawn(m).length} writes</div><span class="seg2" title="How the walk branches"><button class="${v === "choices" ? "on" : ""}" data-flow="choices">Choices</button><button class="${v === "scenarios" ? "on" : ""}" data-flow="scenarios">Scenarios</button></span><button class="btn pri" data-walk="start" style="margin-left:8px">${v === "scenarios" ? "Choose a scenario" : "Walk through"}</button><span class="kbd">${esc(fmtChord(bindings(ST.kover)["walk.play"]))}</span></div></div>`;
  const s = w.steps[w.i], cur = s.type === "state" ? `<b>${esc(s.state)}</b>` : `<b>${esc(s.from === "[*]" ? "start" : s.from === "*" ? "any" : s.from)} → ${esc(s.to)}</b>&ensp;on ${esc([...s.e.labels].join(", "))}${s.t ? `&ensp;<span style="font-family:var(--mono);font-size:12px">${esc(short(s.t.write.file))}:${s.t.write.line}</span>` : ""}`;
  let extra = "";
  if (v === "choices" && w.i === w.steps.length - 1 && s.type === "state") {
    const ch = choicesAt(m, s.state);
    extra = ch.length ? `<div class="choices"><span class="lbl">${ch.length === 1 ? "Next" : "Where next"}</span>${ch.map((e) => `<button class="${ST.mode === "compare" ? e.diff || "" : ""}" data-choose="${esc(e.key)}">${esc(e.to)}<small>${esc([...e.labels].join(", "))}${e.from === "*" ? ", from any" : ""}</small></button>`).join("")}</div>` : `<div class="choices"><span class="lbl">Nothing leaves ${esc(s.state)}.</span><button data-walk="restart">Start again</button></div>`;
  }
  if (v === "scenarios") {
    const sc = scenarios(m)[ST.scenario];
    extra = `<div class="scn">${esc(sc?.title || "")}</div><div class="timeline">${w.steps.map((x, i) => x.type === "state" ? `<button class="tick${i < w.i ? " done" : ""}${i === w.i ? " cur" : ""}" data-goto="${i}"><i></i><span>${esc(x.state)}</span></button>` : `<div class="bar${i <= w.i ? " done" : ""}" title="${esc([...x.e.labels].join(", "))}" data-goto="${i}"></div>`).join("")}</div>`;
  }
  return `<div class="walkbar"><div class="ctl"><button class="btn" data-walk="restart" title="Start again">${ic.restart}</button><button class="btn" data-step="-1" title="Back ([)">${ic.back}</button><button class="btn" data-step="1" title="Forward (])">${ic.next}</button>
    <button class="btn line" data-walk="play">${ST.playing ? ic.pause + "Pause" : ic.play + "Play"}</button>
    <div class="what"><span class="n">step ${w.i + 1}${v === "scenarios" ? "/" + w.steps.length : ""}</span>${cur}</div>
    <span class="seg2" title="How the walk branches"><button class="${v === "choices" ? "on" : ""}" data-flow="choices">Choices</button><button class="${v === "scenarios" ? "on" : ""}" data-flow="scenarios">Scenarios</button></span><span class="kbd">${esc([bindings(ST.kover)["walk.prev"], bindings(ST.kover)["walk.next"], bindings(ST.kover)["walk.play"]].filter(Boolean).map(fmtChord).join(" "))}</span><button class="btn" data-walk="end" title="Stop (Esc)">${ic.close}</button></div>${extra}</div>`;
}

// ---------------- render ----------------
/** How a walk branches: pick at each fork ("choices"), or follow a whole path ("scenarios"). */
function flow() { return ST.flow; }
function render() {
  if (disposed || !dataset()) return;
  const P = ST.panes, Z = ST.sizes;
  const cmp = dataset().compare;
  const refChip = (side) => { const r = cmp[side + "Ref"]; return `<button class="ref ${side === "base" ? "base" : "head"}" data-menu="${side}"><span class="k">${r.kind === "pr" ? "pull request" : r.kind}</span>${esc(r.name)}</button>`; };
  const refs = ST.mode === "compare" && cmp ? `<div class="refs">${refChip("base")}<span>→</span>${refChip("head")}${ST.menu ? refMenu(ST.menu) : ""}</div>` : "";
  const q = ST.query.toLowerCase(), results = q ? model.machines.filter((x) => x.name.toLowerCase().includes(q) || x.states.some((s) => s.value.toLowerCase().includes(q))).slice(0, 7) : [];
  const cols = `${P.left ? Z.left + "px 4px" : "0 0"} minmax(0,1fr) ${P.right ? "4px " + Z.right + "px" : "0 0"}`;
  const rows = `minmax(0,1fr) ${P.bottom ? "4px " + Z.bottom + "px" : "0 0"}`;
  const crumbs = ST.walk ? `<div class="crumbs">${ST.walk.steps.slice(0, ST.walk.i + 1).filter((s) => s.type === "state").map((s, i, a) => `${i ? `<span class="sepa">→</span>` : ""}<button class="crumb${i === a.length - 1 ? " cur" : ""}" data-goto="${ST.walk.steps.indexOf(s)}">${esc(s.state)}</button>`).join("")}</div>` : "";
  
  paint(`<div class="studio">
    <div class="top"><div class="logo">${MARK}marco</div>
      <div class="ds"><button class="ds-btn" data-openws title="${esc(dataset().workspace.root)}: open another folder">${esc(dataset().workspace.name || dataset().workspace.root)}<span class="caret">▾</span></button></div>
      <div class="seg"><button class="${ST.mode === "explore" ? "on" : ""}" data-mode="explore">Explore</button><button class="${ST.mode === "compare" ? "on" : ""}" data-mode="compare" ${ST.refs ? "" : 'disabled title="Compare needs a git repository"'}>Compare</button></div>
      ${refs}
      <div class="search">${ic.search}<input id="q" placeholder="Go to machine or state" value="${esc(ST.query)}" autocomplete="off">${ST.query || !bindings(ST.kover)["search.focus"] ? "" : `<kbd>${esc(fmtChord(bindings(ST.kover)["search.focus"]))}</kbd>`}${results.length ? `<div class="results">${results.map((x) => `<button data-pick="${esc(x.name)}"><span>${esc(x.name)}</span><small>${x.states.length} states</small></button>`).join("")}</div>` : ""}</div>
      <div class="toggles"><button class="${P.left ? "on" : ""}" data-toggle="left" title="Explorer${keyHint("panes.left")}"${ariaKeys("panes.left")}>${icon.left}</button><button class="${P.bottom ? "on" : ""}" data-toggle="bottom" title="Source${keyHint("panes.bottom")}"${ariaKeys("panes.bottom")}>${icon.bottom}</button><button class="${P.right ? "on" : ""}" data-toggle="right" title="Inspector${keyHint("panes.right")}"${ariaKeys("panes.right")}>${icon.right}</button><span class="gear"><button class="${ST.settings ? "on" : ""}" data-settings title="Appearance${keyHint("settings.toggle")}">${ic.palette}</button>${ST.settings ? settingsHTML() : ""}</span></div>
    </div>
    <div class="body" style="grid-template-columns:${cols}">
      <aside class="pane" data-pane="left">${P.left ? explorerHTML() : ""}</aside><div class="handle v" data-resize="left" style="${P.left ? "" : "visibility:hidden"}"></div>
      <div class="center" style="grid-template-rows:${rows}">
        <div class="canvas"><svg class="world" id="world"><defs>${markers()}</defs><g id="cam" transform="translate(${cam.x},${cam.y}) scale(${cam.k})">${clusters.map(clusterSVG).join("")}</g></svg>
          ${crumbs}<div class="zoom"><button data-zoom="1.25" title="Zoom in">${ic.plus}</button><button data-zoom="0.8" title="Zoom out">${ic.minus}</button><button data-zoom="machine" title="Fit this machine">${ic.target}</button><button data-zoom="fit" title="Fit everything">${ic.fit}</button></div>${walkbarHTML()}</div>
        <div class="handle h" data-resize="bottom" style="${P.bottom ? "" : "visibility:hidden"}"></div><section class="pane" data-pane="bottom">${P.bottom ? sourcePaneHTML() : ""}</section>
      </div>
      <div class="handle v" data-resize="right" style="${P.right ? "" : "visibility:hidden"}"></div><aside class="pane" data-pane="right">${P.right ? inspectorHTML() : ""}</aside>
    </div>${ST.keys ? keysHTML() : ""}</div>`);


  if (ST.menu && document.activeElement?.id !== "refq") document.getElementById("refq")?.focus({ preventScroll: true });
  if (ST.focusSearch) { const q = document.getElementById("q") as HTMLInputElement; q.focus(); q.setSelectionRange(q.value.length, q.value.length); ST.focusSearch = false; }
  if (needFit) { needFit = false; requestAnimationFrame(() => { Object.assign(cam, camFor(worldBox(machine()), 1.1)); applyCam(); }); }
}
function swatch(th) {
  return `<span class="sw">${["light", "dark"].map((md) => { const t = resolveTokens(th[md]); return `<span style="background:${t.paper}"><i style="background:${t.ink};width:70%"></i><i style="background:${t.highlighter};width:40%"></i><em>${["keyword", "string", "number", "type"].map((k) => `<b style="background:${t[k]}"></b>`).join("")}</em></span>`; }).join("")}</span>`;
}
/* Accent: the theme's own (default) or one of the theme's named palette colours, each with a
   light and a dark value. Themes may list `accents` as [name, light, dark]; without it, the
   hued tokens are offered. Chosen per theme by name, so it follows light and dark. It replaces
   the pen and the highlighter: links, focus and "where you are". */
function themeAccents(th) {
  if (th.accents?.length) return th.accents;
  const L = resolveTokens(th.light), D = resolveTokens(th.dark), seen = new Set(), out = [];
  for (const k of ["pen", "highlighter", "keyword", "type", "function", "property", "number", "string"]) {
    const c = L[k].slice(0, 7).toLowerCase(); if (toHsl(c)[1] < 0.25 || seen.has(c)) continue;
    seen.add(c); out.push([k[0].toUpperCase() + k.slice(1), c, D[k].slice(0, 7)]);
  }
  return out;
}
function accentFor(th, mode) { const a = themeAccents(th).find(([n]) => n === ST.accents[th.id]); if (!a) return null; const d = mode === "dark"; return { pen: d ? a[2] : a[1], highlighter: (d ? a[4] : a[3]) || (d ? a[2] : a[1]) }; }
function accentHTML() {
  const th = allThemes().find((t) => t.id === ST.themeId) || THEMES[0], dark = document.documentElement.dataset.theme === "dark", cur = ST.accents[th.id] || "";
  const list = themeAccents(th);
  return `<h5>Accent <small>from ${esc(th.name)}</small></h5><div class="accents"><button class="adot${cur ? "" : " on"}" data-accent="" title="The theme's own accent">Theme</button>${list.map(([n, l, d]) => `<button class="adot${cur === n ? " on" : ""}" data-accent="${esc(n)}" title="${esc(n)}" style="--c:${dark ? d : l}"></button>`).join("")}</div>`;
}
function settingsHTML() {
  const modes = [["system", ic.monitor, "System"], ["light", ic.sun, "Light"], ["dark", ic.moon, "Dark"]];
  return `<div class="settings" data-keep><h5>Mode</h5><div class="modes" role="group" aria-label="Mode">${modes.map(([k, i, t]) => `<button class="${ST.theme === k ? "on" : ""}" data-scheme="${k}" aria-pressed="${ST.theme === k}">${i}${t}</button>`).join("")}</div>
    <h5>Theme</h5><div class="themes">${allThemes().map((t) => `<button class="${ST.themeId === t.id ? "on" : ""}" data-themeid="${esc(t.id)}">${swatch(t)}<span>${esc(t.name)}</span><small>${THEMES.includes(t) ? "" : "imported"}</small></button>`).join("")}</div>
    ${accentHTML()}
    <div class="acts"><button class="btn line" data-keys>Keyboard shortcuts${esc(keyHint("help.shortcuts"))}</button><button class="btn line" data-themeimport>${ic.upload}Import theme</button><button class="btn line" data-themeexport>${ic.download}Export ${esc(allThemes().find((t) => t.id === ST.themeId)?.name || "")}</button></div>
    ${ST.themeProblem ? `<div class="prob">${esc(ST.themeProblem.title)}${ST.themeProblem.list?.length ? `<ul>${ST.themeProblem.list.slice(0, 5).map((x) => `<li>${esc(x)}</li>`).join("")}</ul>` : ""}</div>` : ""}
    <div class="note">A theme is a JSON file with light and dark colours. Syntax colours and a named <code>accents</code> list are optional. In the app, files in <code>~/.config/marco/themes</code> load as you save them.</div>
    <input type="file" id="themefile" accept="application/json,.json" hidden></div>`;
}
function importTheme(text) {
  let th; try { th = JSON.parse(text); } catch { ST.themeProblem = { title: "That file is not JSON. Your current theme was kept." }; return render(); }
  if (!th || typeof th.id !== "string" || !/^[a-z0-9][a-z0-9-]{0,63}$/.test(th.id) || typeof th.name !== "string") { ST.themeProblem = { title: "A theme needs an id (lowercase letters, digits, dashes) and a name. Your current theme was kept." }; return render(); }
  const known = new Set([...CORE, ...OPTIONAL]);
  for (const md of ["light", "dark"]) for (const k of Object.keys(th[md] || {})) if (!known.has(k)) { ST.themeProblem = { title: `Unknown colour "${k}" in ${md}. Your current theme was kept.` }; return render(); }
  const problems = themeProblems(th);
  if (problems.length) { ST.themeProblem = { title: `${th.name} was not imported: it does not meet the contrast list. Your current theme was kept.`, list: problems }; return render(); }
  const hex = (c) => /^#[0-9a-f]{6}$/i.test(c);
  if (th.accents !== undefined && !(Array.isArray(th.accents) && th.accents.every((a) => Array.isArray(a) && (a.length === 3 || a.length === 5) && typeof a[0] === "string" && a.slice(1).every(hex)))) { ST.themeProblem = { title: "accents must be a list of [name, light hex, dark hex] with an optional highlight [light hex, dark hex] after. Your current theme was kept." }; return render(); }
  const clean = { id: th.id, name: th.name, light: th.light, dark: th.dark, ...(th.accents ? { accents: th.accents } : {}) };
  ST.imported = [...ST.imported.filter((t) => t.id !== th.id), clean]; store.set("imported", ST.imported);
  ST.themeId = th.id; store.set("themeId", th.id); ST.themeProblem = { title: `Imported ${th.name} and made it your theme.`, ok: true }; applyTheme(); render();
}
function exportTheme() {
  const th = allThemes().find((t) => t.id === ST.themeId), a = document.createElement("a");
  a.href = URL.createObjectURL(new Blob([JSON.stringify({ version: 1, id: th.id, name: th.name, accents: themeAccents(th), light: th.light, dark: th.dark }, null, 2)], { type: "application/json" }));
  a.download = `${th.id}.json`; a.click(); URL.revokeObjectURL(a.href);
}
function refMenu(side) {
  const cur = dataset().compare?.[side + "Ref"], R = ST.refs || { branches: [], commits: [] };
  const item = (r) => { const on = cur && (r.name === cur.name || r.id === cur.name); return `<button data-ref="${esc(r.id)}" data-side="${side}"><span class="${on ? "cur" : ""}">${esc(r.name)}</span><small>${esc(r.detail)}${on ? ", selected" : ""}</small></button>`; };
  const groups = [["Branches", R.branches], ["Remote branches", R.remotes || []], ["Commits", R.commits]];
  if (side === "head") groups.unshift(["Local", [{ id: "WORKTREE", name: "Working tree", detail: "the folder on disk" }]]);
  return `<div class="menu refmenu" key="ref-${side}" style="left:${side === "base" ? 8 : 150}px"><input class="refq" id="refq" placeholder="Filter branches and commits" autocomplete="off" spellcheck="false"><div class="reflist">${groups.filter(([, xs]) => xs.length).map(([g, xs]) => `<h6>${g}</h6>${xs.map(item).join("")}`).join("")}<div class="none" hidden>No branch or commit matches.</div></div><div class="note">Each ref is extracted with git archive and indexed by this build of marco.</div></div>`;
}

// ---------------- events ----------------
function reset(keepMachine = false) { layoutCache.clear(); buildModel(); packClusters(); ST.walk = null; ST.playing = false; clearInterval(timer); ST.state = ST.edge = null; ST.focusChange = null; ST.ci = null; if (!keepMachine) ST.machine = null; ST.file = null; ST.line = null; needFit = true; }
function pick(name) { ST.machine = name; ST.state = ST.edge = null; ST.walk = null; ST.focusChange = null; ST.query = ""; render(); flyTo(worldBox(machine()), 1.1); }
listen(root, "click", (ev: any) => {
  if (dragged) return;
  if (ev.target.closest(".refq")) return;
  if (ST.keys) return keysClick(ev);
  if (ev.target.closest("[data-keys]")) { ST.settings = false; ST.keys = true; return render(); }
  if (ST.settings && !ev.target.closest(".gear")) { ST.settings = false; render(); }
  const el = ev.target.closest("[data-editor],[data-settings],[data-accent],[data-ref],[data-openws],[data-themeid],[data-themeimport],[data-themeexport],[data-scheme],[data-flow],[data-btab],[data-toggle],[data-mode],[data-pick],[data-state],[data-edge],[data-ltab],[data-file],[data-src],[data-jump],[data-walk],[data-step],[data-choose],[data-goto],[data-zoom],[data-cw],[data-change],[data-scenario],[data-srcview],[data-menu],[data-cl]");
  if (!el) { if (ST.menu) { ST.menu = null; render(); } return; }
  const d = el.dataset;
  if (el.matches("[data-editor]")) {
    const path = dataset().workspace.root.replace(/\\/g, "/").replace(/\/$/, "") + "/" + ST.file;
    const url = "vscode://file/" + path.split("/").map(encodeURIComponent).join("/").replace(/^\//, "") + ":" + (ST.line || 1);
    return tauri.core.invoke("plugin:opener|open_url", { url }).catch((error) => setBusy(`Could not open editor: ${error}`));
  }
  if (d.openws !== undefined && el.matches("[data-openws]")) return openFolder();
  if (d.scheme) { ST.theme = d.scheme; store.set("theme", d.scheme); applyTheme(); return render(); }
  if (d.settings !== undefined && el.matches("[data-settings]")) { ST.settings = !ST.settings; ST.themeProblem = null; return render(); }
  if (d.accent !== undefined && el.matches("[data-accent]")) { setAccent(d.accent); return render(); }
  if (d.themeid) { ST.themeId = d.themeid; store.set("themeId", d.themeid); ST.themeProblem = null; applyTheme(); return render(); }
  if (d.themeimport !== undefined && el.matches("[data-themeimport]")) return document.getElementById("themefile").click();
  if (d.themeexport !== undefined && el.matches("[data-themeexport]")) return exportTheme();
  if (d.flow) { ST.flow = d.flow; store.set("flow", d.flow); ST.walk = null; ST.playing = false; clearInterval(timer); return render(); }
  if (d.btab) { ST.bottomTab = d.btab; return render(); }
  if (d.menu) { ST.menu = ST.menu === d.menu.replace("Ref", "") ? null : d.menu.replace("Ref", ""); return render(); }
  if (ST.menu) ST.menu = null;
  if (d.toggle) { if (d.toggle === "focus") { const any = ST.panes.left || ST.panes.right || ST.panes.bottom; ST.panes = { left: !any, right: !any, bottom: !any }; } else ST.panes[d.toggle] = !ST.panes[d.toggle]; store.set("panes", ST.panes); return render(); }
  if (d.mode) { if (d.mode === "compare" && !dataset().compare) return loadCompare(ST.refs.defaultBase, "WORKTREE"); ST.mode = d.mode; reset(true); render(); if (ST.mode === "compare") { ST.leftTab = "changes"; render(); } return; }
  if (d.ref) { const c = dataset().compare; const base = d.side === "base" ? d.ref : c.baseRef.id || c.baseRef.name, head = d.side === "head" ? d.ref : c.headRef.kind === "worktree" ? "WORKTREE" : c.headRef.id || c.headRef.name; ST.menu = null; return loadCompare(base, head); }
  if (d.pick) return pick(d.pick);
  if (d.ltab) { ST.leftTab = d.ltab; return render(); }
  if (d.srcview) { ST.srcView = d.srcview; return render(); }
  if (d.walk === "start") { if (flow() === "scenarios") { ST.panes.left = true; ST.leftTab = "scenarios"; return render(); } return startWalk(machine()); }
  if (d.walk === "restart") { if (flow() === "scenarios" && ST.walk) { ST.walk.i = 0; return applyStep(); } return startWalk(machine()); }
  if (d.walk === "play") return togglePlay();
  if (d.walk === "end") return endWalk();
  if (d.step) return stepWalk(+d.step);
  if (d.choose) return choose(d.choose);
  if (d.goto) { if (ST.walk) { ST.walk.i = +d.goto; applyStep(); } return; }
  if (d.cw) return changeWalk(+d.cw);
  if (d.change) { ST.ci = +d.change - 1; return changeWalk(1); }
  if (d.scenario) { const m = machine(), sc = scenarios(m)[+d.scenario]; ST.scenario = +d.scenario; ST.walk = { m: m.name, steps: sc.steps, i: 0 }; ST.focusChange = null; return applyStep(); }
  if (d.zoom) { if (d.zoom === "fit") fitAll(); else if (d.zoom === "machine") flyTo(worldBox(machine()), 1.2); else { cam.k *= +d.zoom; applyCam(); } return; }
  if (d.jump) { const w = writesIn(ST.file).get(+d.jump)?.[0]; if (w) { ST.machine = w.m.name; const e = layout(w.m).edges.find((e) => e.transitions.includes(w.t)); ST.edge = e?.key || null; ST.state = null; ST.line = +d.jump; render(); flyTo(worldBox(w.m, e ? [e.from, e.to] : null), 1.3); } return; }
  if (d.src) { ST.file = d.src; ST.line = +d.line; ST.side = d.side; ST.panes.bottom = true; return render(); }
  if (d.file) { ST.file = d.file; const first = [...writesIn(d.file).keys()].sort((a, b) => a - b)[0]; ST.line = first || 1; ST.side = "head"; ST.panes.bottom = true; return render(); }
  if (d.state) {
    if (d.m && d.m !== ST.machine) { ST.machine = d.m; ST.walk = null; }
    ST.edge = null; ST.state = ST.state === d.state ? null : d.state; ST.panes.right = true;
    const t = ST.state && machine().transitions.find((t) => t.to.includes(ST.state) && t.side !== "base"); if (t) { ST.file = t.write.file; ST.line = t.write.line; ST.side = "head"; }
    return render();
  }
  if (d.edge) {
    if (d.m && d.m !== ST.machine) { ST.machine = d.m; ST.walk = null; }
    ST.state = null; ST.edge = ST.edge === d.edge ? null : d.edge; ST.panes.right = true;
    const e = ST.edge && layout(machine()).edges.find((x) => x.key === ST.edge), t = e && (e.transitions.find((t) => t.diff !== "rem") || e.transitions[0]);
    if (t) { ST.file = t.write.file; ST.line = t.write.line; ST.side = t.side || "head"; }
    return render();
  }
  if (d.cl && d.cl !== ST.machine) { ST.machine = d.cl; ST.state = ST.edge = null; ST.walk = null; return render(); }
});
listen(root, "change", (e: any) => { if (e.target.id === "themefile" && e.target.files[0]) e.target.files[0].text().then(importTheme); });
function setAccent(c) { if (c) ST.accents[ST.themeId] = c; else delete ST.accents[ST.themeId]; store.set("accents", ST.accents); applyTheme(); }
function filterRefs(q) {
  const m = document.querySelector<HTMLElement>(".refmenu"); if (!m) return;
  q = q.trim().toLowerCase(); let any = false;
  for (const b of m.querySelectorAll<HTMLElement>("button[data-ref]")) { const hit = matchingRefs([{ id: b.dataset.ref, name: b.textContent, detail: "" }], q).length > 0; b.hidden = !hit; any ||= hit; }
  for (const h of m.querySelectorAll<HTMLElement>("h6")) { let n = h.nextElementSibling, vis = false; while (n && n.tagName === "BUTTON") { vis ||= !(n as HTMLElement).hidden; n = n.nextElementSibling; } h.hidden = !vis; }
  m.querySelector<HTMLElement>(".none").hidden = any;
}
listen(root, "input", (e: any) => { if (e.target.id === "refq") filterRefs(e.target.value); });
listen(root, "input", (e: any) => { if (e.target.id === "q") { ST.query = e.target.value; ST.focusSearch = true; render(); } }, true);
listen(window, "keydown", (e: any) => {
  if (e.defaultPrevented || e.isComposing || e.keyCode === 229) return;
  // Recording a new shortcut takes every key; a plain Esc cancels.
  if (ST.rec) { e.preventDefault(); if (e.key === "Escape" && !e.shiftKey && !e.altKey && !e.metaKey && !e.ctrlKey) { ST.rec = null; return render(); } const c = chordOf(e); if (c) recordKey(ST.rec, c); return; }
  if (e.target.id === "refq") { if (e.key === "Enter") document.querySelector<HTMLElement>(".refmenu button[data-ref]:not([hidden])")?.click(); if (e.key === "Escape") { ST.menu = null; render(); } return; }
  const typing = e.target.matches?.("input:not([type=button]):not([type=checkbox]):not([type=radio]):not([readonly]):not([disabled]),textarea,select,[contenteditable],[role=textbox]");
  if (e.key === "Escape") {
    if (ST.keys) { if (ST.conflict) ST.conflict = null; else ST.keys = false; return render(); }
    if (typing) { ST.query = ""; e.target.blur(); return render(); }
    if (ST.walk) return endWalk();
    ST.state = ST.edge = null; ST.focusChange = null; ST.menu = null; ST.settings = false; return render();
  }
  if (typing && e.key === "Enter" && e.target.id === "q") { const r = document.querySelector<HTMLElement>(".results button"); if (r) pick((r as HTMLElement).dataset.pick); return; }
  const c = chordOf(e); if (!c) return;
  const B = bindings(ST.kover), s = SHORTCUTS.find((x) => B[x.id] === c);
  if (!s || (typing && !s.whileTyping)) return;
  // While the shortcut sheet is open, only its own shortcut works.
  if (ST.keys && s.id !== "help.shortcuts") return;
  if (!dataset() && !["workspace.open", "help.shortcuts"].includes(s.id)) return;
  e.preventDefault();
  RUN[s.id]();
});
// Pan and zoom the canvas; drag pane edges to resize.
let drag = null, dragged = false;
listen(root, "pointerdown", (e: any) => {
  const h = e.target.closest("[data-resize]");
  if (h) { drag = { resize: h.dataset.resize, x: e.clientX, y: e.clientY, start: { ...ST.sizes } }; h.classList.add("drag"); e.preventDefault(); return; }
  if (!e.target.closest("#world") || e.target.closest(".st,.ed")) return;
  drag = { x: e.clientX, y: e.clientY, cx: cam.x, cy: cam.y }; dragged = false;
});
listen(window, "pointermove", (e) => {
  if (!drag) return;
  if (drag.resize) {
    const r = drag.resize, s = drag.start;
    if (r === "left") ST.sizes.left = Math.max(160, Math.min(520, s.left + e.clientX - drag.x));
    if (r === "right") ST.sizes.right = Math.max(240, Math.min(640, s.right - (e.clientX - drag.x)));
    if (r === "bottom") ST.sizes.bottom = Math.max(100, Math.min(innerHeight - 200, s.bottom - (e.clientY - drag.y)));
    const body = document.querySelector<HTMLElement>(".body"), center = document.querySelector<HTMLElement>(".center"), P = ST.panes, Z = ST.sizes;
    body.style.gridTemplateColumns = `${P.left ? Z.left + "px 4px" : "0 0"} minmax(0,1fr) ${P.right ? "4px " + Z.right + "px" : "0 0"}`;
    center.style.gridTemplateRows = `minmax(0,1fr) ${P.bottom ? "4px " + Z.bottom + "px" : "0 0"}`;
    return;
  }
  const dx = e.clientX - drag.x, dy = e.clientY - drag.y;
  if (Math.abs(dx) + Math.abs(dy) > 4) { dragged = true; document.getElementById("world")?.classList.add("drag"); }
  cam.x = drag.cx + dx; cam.y = drag.cy + dy; applyCam();
});
listen(window, "pointerup", () => { if (drag?.resize) store.set("sizes", ST.sizes); drag = null; document.querySelectorAll(".drag").forEach((x) => x.classList.remove("drag")); setTimeout(() => (dragged = false), 0); });
listen(root, "wheel", (e: any) => {
  if (!e.target.closest("#world")) return; e.preventDefault();
  const r = canvasRect(), px = e.clientX - r.left, py = e.clientY - r.top, f = Math.exp(-e.deltaY * 0.0015), k = Math.min(3, Math.max(0.12, cam.k * f)), q = k / cam.k;
  cam.x = px - (px - cam.x) * q; cam.y = py - (py - cam.y) * q; cam.k = k; applyCam();
}, { passive: false });

// ---------------- start ----------------
const darkQuery = matchMedia("(prefers-color-scheme: dark)");
function allThemes() { return [...THEMES, ...ST.imported]; }
function applyTheme() {
  const th = allThemes().find((t) => t.id === ST.themeId) || THEMES[0]; ST.themeId = th.id;
  const mode = ST.theme === "system" ? (darkQuery.matches ? "dark" : "light") : ST.theme;
  applyAppearance(th, mode, accentFor(th, mode));
}
listen(darkQuery, "change", () => { if (ST.theme === "system") { applyTheme(); render(); } });
applyTheme();
/** Produce writes create the object already in a state: in statechart terms, an initial transition. */
function normalize(g) { for (const m of g?.stateMachines || []) for (const t of m.transitions) if (t.kind === "produce" && !t.initial) { t.initial = true; t.from = []; } return g; }
function setBusy(text) { ST.busy = text; setToast(text); }
function boot(body) { paint(`<div class="boot"><div class="in">${MARK}${body}</div></div>`); }
function showError(what, e) { boot(`<h1>${esc(what)}</h1><div class="err">${esc(String(e))}</div><button class="btn line" data-openws>Open another folder…</button>`); }
async function showWorkspace(d) {
  SETS.ws = normalize(d); ST.mode = "explore"; ST.refs = null;
  if (!d.stateMachines.length) { boot(`<h1>No state machines found</h1><p>${esc(d.workspace.name || d.workspace.root)}</p><button class="btn line" data-openws>Open another folder…</button>`); return; }
  reset(); render();
  try { ST.refs = await api.refs(); render(); } catch { /* not a git repository */ }
}
async function openFolder() {
  const path = await api.pickFolder();
  if (!path) return;
  boot(`<h1>Indexing</h1><p>${esc(path)}</p>`);
  try { await showWorkspace(await api.open(path)); } catch (e) { showError("Could not index that folder", e); }
}
async function loadCompare(base, head) {
  setBusy(`Indexing ${base === "WORKTREE" ? "the working tree" : base} and ${head === "WORKTREE" ? "the working tree" : head}…`);
  try {
    const c = await api.compare(base, head);
    normalize(c.base); if (c.head !== "self") normalize(c.head);
    c.baseRef.id = base; c.headRef.id = head;
    dataset().compare = c; ST.mode = "compare"; ST.leftTab = "changes"; reset(true); render();
    setBusy(null);
  } catch (e) { setBusy(`Could not compare: ${e}`); setTimeout(() => setBusy(null), 8000); }
}
if (!tauri) boot(`<h1>marco</h1><p>This page runs inside the marco desktop app: <code>cargo run -p marco-app -- FOLDER</code>.</p>`);
else {
  boot(`<h1>Indexing</h1><p>Reading the workspace…</p>`);
  api.workspace().then((d) => d ? showWorkspace(d) : boot(`<h1>marco</h1><p>Open a folder to see its state machines.</p><button class="btn line" data-openws>Open folder…</button>`)).catch((e) => showError("Could not index the workspace", e));
}

return () => {
  disposed = true;
  cleanups.forEach(cleanup => cleanup());
  clearInterval(timer);
  cancelAnimationFrame(anim);
};
}
