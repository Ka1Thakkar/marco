interface Shortcut {
  id: string;
  label: string;
  group: string;
  keys: string;
  whileTyping?: boolean;
}
const SHORTCUTS: Shortcut[] = [
  {
    id: "panes.left",
    label: "Show or hide the explorer",
    group: "Panels",
    keys: "Mod+B",
    whileTyping: true,
  },
  {
    id: "panes.bottom",
    label: "Show or hide the source",
    group: "Panels",
    keys: "Mod+J",
    whileTyping: true,
  },
  {
    id: "panes.right",
    label: "Show or hide the inspector",
    group: "Panels",
    keys: "Mod+Alt+B",
    whileTyping: true,
  },
  {
    id: "panes.focus",
    label: "Hide or bring back every panel",
    group: "Panels",
    keys: "F",
  },
  {
    id: "search.focus",
    label: "Go to machine or state",
    group: "Navigate",
    keys: "/",
  },
  {
    id: "mode.explore",
    label: "Explore",
    group: "Navigate",
    keys: "Mod+1",
    whileTyping: true,
  },
  {
    id: "mode.compare",
    label: "Compare",
    group: "Navigate",
    keys: "Mod+2",
    whileTyping: true,
  },
  {
    id: "workspace.open",
    label: "Open a folder",
    group: "Navigate",
    keys: "Mod+O",
    whileTyping: true,
  },
  {
    id: "workspace.reindex",
    label: "Index the project again",
    group: "Navigate",
    keys: "Mod+Alt+R",
    whileTyping: true,
  },
  {
    id: "workspace.switch",
    label: "Switch project",
    group: "Navigate",
    keys: "Mod+Alt+O",
    whileTyping: true,
  },
  {
    id: "walk.next",
    label: "Next step or change",
    group: "Walk through",
    keys: "]",
  },
  {
    id: "walk.prev",
    label: "Previous step or change",
    group: "Walk through",
    keys: "[",
  },
  {
    id: "walk.play",
    label: "Start, play or pause",
    group: "Walk through",
    keys: "Space",
  },
  { id: "zoom.in", label: "Zoom in", group: "Canvas", keys: "=" },
  { id: "zoom.out", label: "Zoom out", group: "Canvas", keys: "-" },
  { id: "zoom.machine", label: "Fit this machine", group: "Canvas", keys: "0" },
  { id: "zoom.fit", label: "Fit everything", group: "Canvas", keys: "Shift+0" },
  {
    id: "settings.toggle",
    label: "Settings",
    group: "App",
    keys: "Mod+,",
    whileTyping: true,
  },
  {
    id: "help.shortcuts",
    label: "Keyboard shortcuts",
    group: "App",
    keys: "Shift+/",
  },
];
const IS_MAC = /Mac|iPhone|iPad/.test(
  typeof navigator === "undefined"
    ? ""
    : navigator.platform || navigator.userAgent,
);
// Editing and window chords stay with the system, on both platforms so a config file travels.
const RESERVED = new Set([
  "Mod+A",
  "Mod+C",
  "Mod+V",
  "Mod+X",
  "Mod+Z",
  "Mod+Shift+Z",
  "Mod+Y",
  "Mod+N",
  "Mod+Shift+N",
  "Mod+Q",
  "Mod+W",
  "Mod+H",
  "Mod+M",
  "Mod+R",
  "Mod+Alt+I",
  "Mod+Shift+R",
]);
const CODE_KEYS: Record<string, string> = {
  Space: "Space",
  BracketLeft: "[",
  BracketRight: "]",
  Slash: "/",
  Backslash: "\\",
  Comma: ",",
  Period: ".",
  Semicolon: ";",
  Quote: "'",
  Minus: "-",
  Equal: "=",
  Backquote: "`",
  ArrowUp: "Up",
  ArrowDown: "Down",
  ArrowLeft: "Left",
  ArrowRight: "Right",
  Enter: "Enter",
  Escape: "Escape",
  Tab: "Tab",
  Backspace: "Backspace",
  Delete: "Delete",
  Home: "Home",
  End: "End",
  PageUp: "PageUp",
  PageDown: "PageDown",
};
const KEY_NAMES = new Set([
  ...Object.values(CODE_KEYS),
  ..."ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789",
  ...Array.from({ length: 12 }, (_, i) => "F" + (i + 1)),
]);
/* The chord for a key event, or null for a lone modifier or a modifier this platform leaves alone.
   Letters follow the keyboard layout; digits, symbols and named keys use the physical key. */
function chordOf(
  e: Partial<
    Pick<
      KeyboardEvent,
      "key" | "code" | "ctrlKey" | "metaKey" | "altKey" | "shiftKey"
    >
  >,
): string | null {
  if (!e.key || !e.code) return null;
  if (["Shift", "Control", "Alt", "Meta", "CapsLock", "Dead"].includes(e.key))
    return null;
  if (IS_MAC ? e.ctrlKey : e.metaKey) return null;
  let key;
  if (/^[a-z]$/i.test(e.key) && !e.altKey) key = e.key.toUpperCase();
  else if (/^Key[A-Z]$/.test(e.code)) key = e.code.slice(3);
  else if (/^(Digit|Numpad)[0-9]$/.test(e.code)) key = e.code.slice(-1);
  else if (/^F([1-9]|1[0-2])$/.test(e.code)) key = e.code;
  else key = CODE_KEYS[e.code] || null;
  if (!key) return null;
  return [
    (IS_MAC ? e.metaKey : e.ctrlKey) && "Mod",
    e.altKey && "Alt",
    e.shiftKey && "Shift",
    key,
  ]
    .filter(Boolean)
    .join("+");
}
function chordValid(c: unknown): c is string {
  if (typeof c !== "string") return false;
  const parts = c.split("+"),
    key = parts.pop();
  if (!key || !KEY_NAMES.has(key) || key === "Escape" || key === "Tab")
    return false;
  const order = ["Mod", "Alt", "Shift"];
  return (
    parts.every(
      (m, i) =>
        order.includes(m) &&
        (i === 0 || order.indexOf(m) > order.indexOf(parts[i - 1])),
    ) && !RESERVED.has(c)
  );
}
/* Overrides first, then defaults; a default that collides with an override is left unbound. */
function bindings(
  overrides: Record<string, string | null> = {},
): Record<string, string | null> {
  const out: Record<string, string | null> = {},
    used = new Set<string>();
  for (const overridden of [true, false])
    for (const s of SHORTCUTS) {
      const has =
        Object.hasOwn(overrides, s.id) &&
        (overrides[s.id] === null || chordValid(overrides[s.id]));
      if (has !== overridden) continue;
      const k = has ? overrides[s.id] : s.keys;
      out[s.id] = k && !used.has(k) ? (used.add(k), k) : null;
    }
  return out;
}

export { SHORTCUTS, IS_MAC, RESERVED, chordOf, chordValid, bindings };

export function keyHint(id: string, overrides: Record<string, string | null>) { const chord = bindings(overrides)[id]; return chord ? ` (${chord})` : ""; }
