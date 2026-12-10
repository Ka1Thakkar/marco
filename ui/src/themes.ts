export interface Theme {
  id: string;
  name: string;
  light: Record<string, string>;
  dark: Record<string, string>;
  accents?: string[][];
}
const CORE = [
  "paper",
  "panel",
  "hover",
  "line",
  "hairline",
  "grid",
  "ink",
  "pencil",
  "pen",
  "highlighter",
  "highlighterWash",
  "edge",
  "added",
  "removed",
  "changed",
];
const SYNTAX = [
  "keyword",
  "string",
  "number",
  "comment",
  "function",
  "type",
  "property",
  "punctuation",
];
const OPTIONAL = ["raised", "faint", "nodeLine", "nodeFill", ...SYNTAX];
const T = (light: Record<string, string>, dark: Record<string, string>) => ({
  light,
  dark,
});
const THEMES: Theme[] = [
  // The default, Marco: leaflogue's current default theme (leaflogue-multimedia packages/appearance),
  // shipped under marco's name. Each accent row carries leaflogue's pale highlight tone too:
  // [name, light, dark, highlight light, highlight dark].
  {
    id: "marco",
    accents: [
      ["Blue", "#23518c", "#9fc0f0", "#cfdff4", "#233a58"],
      ["Red", "#9c3d2a", "#ec8c70", "#f6cbbf", "#55291f"],
      ["Yellow", "#82590a", "#e6bb5a", "#ffe07a", "#574510"],
      ["Green", "#356c4e", "#90cba5", "#cfe6c8", "#29452f"],
      ["Purple", "#634987", "#bea6e2", "#e0d3f1", "#3b2e55"],
    ],
    name: "Marco",
    ...T(
      {
        paper: "#f8f4ec",
        panel: "#fffdf8",
        raised: "#ffffff",
        hover: "#efe8da",
        line: "#bfb29a",
        hairline: "#e6dece",
        grid: "#e2d9c7",
        ink: "#1d1a16",
        pencil: "#5a5148",
        faint: "#8a7f70",
        pen: "#23518c",
        highlighter: "#ffd84d",
        highlighterWash: "#ffd84d59",
        edge: "#8a7f70",
        added: "#356c4e",
        removed: "#a3362c",
        changed: "#82590a",
        keyword: "#23518c",
        string: "#356c4e",
        number: "#82590a",
        comment: "#7d7366",
        function: "#1d1a16",
        type: "#634987",
        property: "#3f3830",
        punctuation: "#8a7f70",
      },
      {
        paper: "#1a1917",
        panel: "#211f1c",
        raised: "#2a2824",
        hover: "#2f2d29",
        line: "#4a453c",
        hairline: "#2c2a26",
        grid: "#35322d",
        ink: "#ece7dd",
        pencil: "#b3aa99",
        faint: "#7d7566",
        pen: "#9fc0f0",
        highlighter: "#ffd84d",
        highlighterWash: "#ffd84d38",
        edge: "#7d7566",
        nodeLine: "#d6cfc2",
        nodeFill: "#211f1c",
        added: "#90cba5",
        removed: "#f08c7e",
        changed: "#e6bb5a",
        keyword: "#9fc0f0",
        string: "#90cba5",
        number: "#e6bb5a",
        comment: "#8a8170",
        function: "#ece7dd",
        type: "#bea6e2",
        property: "#d6cfc2",
        punctuation: "#9a917f",
      },
    ),
  },
  {
    id: "graphite",
    accents: [
      ["Clay", "#b5653f", "#d99a76"],
      ["Ochre", "#8f6a1e", "#d4b06a"],
      ["Sage", "#4f7a5a", "#9cbf9f"],
      ["Slate", "#4a6a8a", "#9db4cc"],
      ["Mauve", "#7d5a78", "#c4a0bf"],
      ["Rose", "#a44d62", "#e08a9e"],
    ],
    name: "Graphite",
    ...T(
      {
        paper: "#f3f1ee",
        panel: "#faf9f7",
        raised: "#ffffff",
        hover: "#e9e6e2",
        line: "#d7d3ce",
        hairline: "#e6e3df",
        grid: "#1c191726",
        ink: "#1c1917",
        pencil: "#57534e",
        faint: "#8a847e",
        pen: "#1c1917",
        highlighter: "#1c1917",
        highlighterWash: "#1c191712",
        edge: "#78716c",
        nodeLine: "#1c1917",
        nodeFill: "#ffffff",
        added: "#1f7a49",
        removed: "#b93a2c",
        changed: "#93580e",
        keyword: "#44403c",
        string: "#3d6b3f",
        number: "#8a5a1c",
        comment: "#7f7973",
        function: "#1c1917",
        type: "#292524",
        property: "#4a4541",
        punctuation: "#78716c",
      },
      {
        paper: "#121110",
        panel: "#171615",
        raised: "#1e1c1b",
        hover: "#252322",
        line: "#33302d",
        hairline: "#23211f",
        grid: "#f5efe61c",
        ink: "#ece8e3",
        pencil: "#a8a29b",
        faint: "#736d67",
        pen: "#ece8e3",
        highlighter: "#ece8e3",
        highlighterWash: "#fff8ef1a",
        edge: "#7d7770",
        nodeLine: "#cfc9c2",
        nodeFill: "#211f1d",
        added: "#6cc08b",
        removed: "#ec7f6f",
        changed: "#dba25b",
        keyword: "#c0b9b1",
        string: "#a9c9a0",
        number: "#dcb184",
        comment: "#7a746d",
        function: "#ece8e3",
        type: "#d6d0c9",
        property: "#cbc5be",
        punctuation: "#8a847d",
      },
    ),
  },
  {
    id: "markup",
    accents: [
      ["Cobalt", "#2350c2", "#8fb0f5"],
      ["Highlighter", "#ffd23f", "#f5d04a"],
      ["Teal", "#0b6d78", "#6fcfd6"],
    ],
    name: "Markup",
    ...T(
      {
        paper: "#f6f6f3",
        panel: "#fbfbf9",
        raised: "#ffffff",
        hover: "#ebebe6",
        line: "#d4d4cc",
        hairline: "#e4e4de",
        grid: "#2c6eaa17",
        ink: "#1e222a",
        pencil: "#565c69",
        faint: "#858b97",
        pen: "#2350c2",
        highlighter: "#ffd23f",
        highlighterWash: "#ffd23f4d",
        edge: "#6a707c",
        added: "#1f7a49",
        removed: "#c13a2c",
        changed: "#a35a08",
        keyword: "#2350c2",
        string: "#1f7a49",
        number: "#a35a08",
        comment: "#737987",
        function: "#1e222a",
        type: "#0b6d78",
        property: "#3d4350",
        punctuation: "#6a707c",
      },
      {
        paper: "#16181c",
        panel: "#1b1e23",
        raised: "#20242a",
        hover: "#252930",
        line: "#323740",
        hairline: "#262a31",
        grid: "#8fb0f512",
        ink: "#e6e8eb",
        pencil: "#a3a9b3",
        faint: "#6f7682",
        pen: "#8fb0f5",
        highlighter: "#f5d04a",
        highlighterWash: "#f5d04a29",
        edge: "#7f8794",
        nodeLine: "#c8cdd5",
        nodeFill: "#1b1e23",
        added: "#5cc48a",
        removed: "#f07a6c",
        changed: "#e7a24a",
        keyword: "#8fb0f5",
        string: "#8fd3a8",
        number: "#e7a24a",
        comment: "#7c838f",
        function: "#e6e8eb",
        type: "#6fcfd6",
        property: "#c9ced6",
        punctuation: "#8a919c",
      },
    ),
  },
  {
    id: "everforest",
    accents: [
      ["Blue", "#3a94c5", "#7fbbb3"],
      ["Aqua", "#35a77c", "#83c092"],
      ["Purple", "#df69ba", "#d699b6"],
      ["Yellow", "#dfa000", "#dbbc7f"],
      ["Orange", "#f57d26", "#e69875"],
    ],
    name: "Everforest",
    ...T(
      {
        paper: "#fdf6e3",
        panel: "#f4f0d9",
        hover: "#efebd4",
        line: "#d3c6aa",
        hairline: "#e6e2cc",
        grid: "#5c6a7212",
        ink: "#5c6a72",
        pencil: "#5f6b73",
        pen: "#3a94c5",
        highlighter: "#dfa000",
        highlighterWash: "#dfa00033",
        edge: "#829181",
        added: "#8da101",
        removed: "#f85552",
        changed: "#f57d26",
        keyword: "#f85552",
        string: "#8da101",
        number: "#df69ba",
        comment: "#939f91",
        function: "#35a77c",
        type: "#dfa000",
        property: "#3a94c5",
        punctuation: "#829181",
      },
      {
        paper: "#2d353b",
        panel: "#343f44",
        hover: "#3d484d",
        line: "#4f585e",
        hairline: "#3d484d",
        grid: "#d3c6aa0d",
        ink: "#d3c6aa",
        pencil: "#aeb6aa",
        pen: "#7fbbb3",
        highlighter: "#dbbc7f",
        highlighterWash: "#dbbc7f29",
        edge: "#859289",
        added: "#a7c080",
        removed: "#e67e80",
        changed: "#e69875",
        keyword: "#e67e80",
        string: "#a7c080",
        number: "#d699b6",
        comment: "#859289",
        function: "#83c092",
        type: "#dbbc7f",
        property: "#7fbbb3",
        punctuation: "#9da9a0",
      },
    ),
  },
  {
    id: "catppuccin",
    accents: [
      ["Mauve", "#8839ef", "#cba6f7"],
      ["Pink", "#ea76cb", "#f5c2e7"],
      ["Peach", "#fe640b", "#fab387"],
      ["Yellow", "#df8e1d", "#f9e2af"],
      ["Teal", "#179299", "#94e2d5"],
      ["Sky", "#04a5e5", "#89dceb"],
      ["Blue", "#1e66f5", "#89b4fa"],
      ["Lavender", "#7287fd", "#b4befe"],
    ],
    name: "Catppuccin",
    ...T(
      {
        paper: "#eff1f5",
        panel: "#e6e9ef",
        hover: "#dce0e8",
        line: "#bcc0cc",
        hairline: "#ccd0da",
        grid: "#4c4f6910",
        ink: "#4c4f69",
        pencil: "#5c5f77",
        pen: "#1e66f5",
        highlighter: "#df8e1d",
        highlighterWash: "#df8e1d2e",
        edge: "#8c8fa1",
        added: "#40a02b",
        removed: "#d20f39",
        changed: "#fe640b",
        keyword: "#8839ef",
        string: "#40a02b",
        number: "#fe640b",
        comment: "#8c8fa1",
        function: "#1e66f5",
        type: "#df8e1d",
        property: "#7287fd",
        punctuation: "#7c7f93",
      },
      {
        paper: "#1e1e2e",
        panel: "#181825",
        hover: "#313244",
        line: "#45475a",
        hairline: "#313244",
        grid: "#cdd6f40d",
        ink: "#cdd6f4",
        pencil: "#bac2de",
        pen: "#89b4fa",
        highlighter: "#f9e2af",
        highlighterWash: "#f9e2af24",
        edge: "#7f849c",
        added: "#a6e3a1",
        removed: "#f38ba8",
        changed: "#fab387",
        keyword: "#cba6f7",
        string: "#a6e3a1",
        number: "#fab387",
        comment: "#7f849c",
        function: "#89b4fa",
        type: "#f9e2af",
        property: "#b4befe",
        punctuation: "#9399b2",
      },
    ),
  },
  {
    id: "rose-pine",
    accents: [
      ["Love", "#b4637a", "#eb6f92"],
      ["Gold", "#ea9d34", "#f6c177"],
      ["Rose", "#d7827e", "#ebbcba"],
      ["Pine", "#286983", "#31748f"],
      ["Foam", "#56949f", "#9ccfd8"],
      ["Iris", "#907aa9", "#c4a7e7"],
    ],
    name: "Rosé Pine",
    ...T(
      {
        paper: "#faf4ed",
        panel: "#fffaf3",
        hover: "#f2e9e1",
        line: "#dfdad9",
        hairline: "#f2e9e1",
        grid: "#57527910",
        ink: "#575279",
        pencil: "#625e7a",
        pen: "#286983",
        highlighter: "#ea9d34",
        highlighterWash: "#ea9d342e",
        edge: "#9893a5",
        added: "#56949f",
        removed: "#b4637a",
        changed: "#ea9d34",
        keyword: "#286983",
        string: "#ea9d34",
        number: "#d7827e",
        comment: "#9893a5",
        function: "#d7827e",
        type: "#56949f",
        property: "#907aa9",
        punctuation: "#797593",
      },
      {
        paper: "#191724",
        panel: "#1f1d2e",
        hover: "#26233a",
        line: "#403d52",
        hairline: "#26233a",
        grid: "#e0def40c",
        ink: "#e0def4",
        pencil: "#aaa6c2",
        pen: "#9ccfd8",
        highlighter: "#f6c177",
        highlighterWash: "#f6c17726",
        edge: "#6e6a86",
        added: "#9ccfd8",
        removed: "#eb6f92",
        changed: "#f6c177",
        keyword: "#31748f",
        string: "#f6c177",
        number: "#ebbcba",
        comment: "#6e6a86",
        function: "#ebbcba",
        type: "#9ccfd8",
        property: "#c4a7e7",
        punctuation: "#908caa",
      },
    ),
  },
  {
    id: "tokyo-night",
    accents: [
      ["Blue", "#2e7de9", "#7aa2f7"],
      ["Purple", "#9854f1", "#bb9af7"],
      ["Cyan", "#007197", "#7dcfff"],
      ["Teal", "#118c74", "#1abc9c"],
      ["Orange", "#b15c00", "#ff9e64"],
      ["Yellow", "#8c6c3e", "#e0af68"],
    ],
    name: "Tokyo Night",
    ...T(
      {
        paper: "#e1e2e7",
        panel: "#e9e9ed",
        hover: "#d5d6db",
        line: "#b6bac9",
        hairline: "#cfd1db",
        grid: "#3760bf10",
        ink: "#3760bf",
        pencil: "#4f5a85",
        pen: "#2e7de9",
        highlighter: "#8c6c3e",
        highlighterWash: "#e0af6840",
        edge: "#848cb5",
        added: "#587539",
        removed: "#f52a65",
        changed: "#b15c00",
        keyword: "#9854f1",
        string: "#587539",
        number: "#b15c00",
        comment: "#848cb5",
        function: "#2e7de9",
        type: "#188092",
        property: "#387068",
        punctuation: "#6172b0",
      },
      {
        paper: "#1a1b26",
        panel: "#16161e",
        hover: "#292e42",
        line: "#3b4261",
        hairline: "#292e42",
        grid: "#c0caf50c",
        ink: "#c0caf5",
        pencil: "#a9b1d6",
        pen: "#7aa2f7",
        highlighter: "#e0af68",
        highlighterWash: "#e0af6826",
        edge: "#565f89",
        added: "#9ece6a",
        removed: "#f7768e",
        changed: "#ff9e64",
        keyword: "#bb9af7",
        string: "#9ece6a",
        number: "#ff9e64",
        comment: "#565f89",
        function: "#7aa2f7",
        type: "#2ac3de",
        property: "#73daca",
        punctuation: "#89ddff",
      },
    ),
  },
  {
    id: "nord",
    accents: [
      ["Frost", "#5e81ac", "#88c0d0"],
      ["Glacier", "#4c7a8a", "#8fbcbb"],
      ["Purple", "#8a5a82", "#b48ead"],
      ["Yellow", "#b06f00", "#ebcb8b"],
      ["Orange", "#b9603f", "#d08770"],
    ],
    name: "Nord",
    ...T(
      {
        paper: "#eceff4",
        panel: "#e5e9f0",
        hover: "#d8dee9",
        line: "#c2c9d6",
        hairline: "#d8dee9",
        grid: "#2e344010",
        ink: "#2e3440",
        pencil: "#4c566a",
        pen: "#5e81ac",
        highlighter: "#ebcb8b",
        highlighterWash: "#ebcb8b55",
        edge: "#7b88a1",
        added: "#a3be8c",
        removed: "#bf616a",
        changed: "#d08770",
        keyword: "#5e81ac",
        string: "#a3be8c",
        number: "#b48ead",
        comment: "#7b88a1",
        function: "#88c0d0",
        type: "#8fbcbb",
        property: "#4c566a",
        punctuation: "#81a1c1",
      },
      {
        paper: "#2e3440",
        panel: "#3b4252",
        hover: "#434c5e",
        line: "#4c566a",
        hairline: "#434c5e",
        grid: "#eceff40b",
        ink: "#eceff4",
        pencil: "#d8dee9",
        pen: "#88c0d0",
        highlighter: "#ebcb8b",
        highlighterWash: "#ebcb8b29",
        edge: "#7b88a1",
        added: "#a3be8c",
        removed: "#bf616a",
        changed: "#d08770",
        keyword: "#81a1c1",
        string: "#a3be8c",
        number: "#b48ead",
        comment: "#7b88a1",
        function: "#88c0d0",
        type: "#8fbcbb",
        property: "#d8dee9",
        punctuation: "#81a1c1",
      },
    ),
  },
];
const lum = (hex: string) => {
  const c = [1, 3, 5]
    .map((o) => parseInt(hex.slice(o, o + 2), 16) / 255)
    .map((v) => (v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4));
  return 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
};
const contrast = (a: string, b: string) => {
  const x = lum(a.slice(0, 7)),
    y = lum(b.slice(0, 7));
  return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05);
};
function overPaper(fg: string, bg: string) {
  if (fg.length < 9) return fg;
  const a = parseInt(fg.slice(7, 9), 16) / 255;
  return (
    "#" +
    [1, 3, 5]
      .map((o) =>
        Math.round(
          parseInt(fg.slice(o, o + 2), 16) * a +
            parseInt(bg.slice(o, o + 2), 16) * (1 - a),
        )
          .toString(16)
          .padStart(2, "0"),
      )
      .join("")
  );
}
function toHsl(hex: string) {
  const [r, g, b] = [1, 3, 5].map(
      (o) => parseInt(hex.slice(o, o + 2), 16) / 255,
    ),
    mx = Math.max(r, g, b),
    mn = Math.min(r, g, b),
    l = (mx + mn) / 2;
  if (mx === mn) return [0, 0, l];
  const d = mx - mn,
    s = l > 0.5 ? d / (2 - mx - mn) : d / (mx + mn),
    h =
      mx === r
        ? (g - b) / d + (g < b ? 6 : 0)
        : mx === g
          ? (b - r) / d + 2
          : (r - g) / d + 4;
  return [h * 60, s, l];
}
function fromHsl(h: number, s: number, l: number) {
  const c = (1 - Math.abs(2 * l - 1)) * s,
    x = c * (1 - Math.abs(((h / 60) % 2) - 1)),
    m = l - c / 2,
    [r, g, b] =
      h < 60
        ? [c, x, 0]
        : h < 120
          ? [x, c, 0]
          : h < 180
            ? [0, c, x]
            : h < 240
              ? [0, x, c]
              : h < 300
                ? [x, 0, c]
                : [c, 0, x];
  return (
    "#" +
    [r, g, b]
      .map((v) =>
        Math.round((v + m) * 255)
          .toString(16)
          .padStart(2, "0"),
      )
      .join("")
  );
}
/** The colour, shaded a step at a time (darker on light paper, lighter on dark) until it reads on every given ground. */
function readable(
  color: string,
  grounds: string[],
  min: number,
): string | null {
  const dark =
      contrast(grounds[0], "#000000") > contrast(grounds[0], "#ffffff"),
    [h, s, l] = toHsl(color.slice(0, 7));
  for (let step = 0; step <= 0.6; step += 0.02) {
    const hue = dark && h > 38 && h < 70 ? h - Math.min(h - 38, step * 40) : h; // yellows darken toward amber, not olive
    const c = fromHsl(
      hue,
      s,
      Math.min(1, Math.max(0, l + (dark ? -step : step))),
    );
    if (grounds.every((g) => contrast(c, g) >= min)) return c;
  }
  return null;
}
/** Every token, with the optional ones derived from the core ones. */
function resolveTokens(v: Record<string, string>): Record<string, string> {
  return {
    raised: v.panel,
    faint: v.pencil,
    nodeLine: v.ink,
    nodeFill: v.panel,
    keyword: v.pen,
    string: v.added,
    number: v.changed,
    comment: v.pencil,
    function: v.ink,
    type: v.pen,
    property: v.ink,
    punctuation: v.pencil,
    ...v,
  };
}
/** WCAG pairs every theme must meet, as in leaflogue: 4.5:1 for text, 3:1 for lines and marks. */
function themeProblems(input: unknown) {
  const theme = input as Partial<Theme>;
  const out = [];
  for (const mode of ["light", "dark"] as const) {
    const v = theme[mode];
    if (!v) {
      out.push(`${mode} variant is missing`);
      continue;
    }
    for (const k of CORE)
      if (!/^#[0-9a-f]{6}([0-9a-f]{2})?$/i.test(v[k] || ""))
        out.push(`${mode} ${k} is missing or not a hex colour`);
    for (const k of OPTIONAL)
      if (v[k] !== undefined && !/^#[0-9a-f]{6}([0-9a-f]{2})?$/i.test(v[k]))
        out.push(`${mode} ${k} is not a hex colour`);
    if (out.length) continue;
    const t = resolveTokens(v),
      sel = overPaper(t.highlighterWash, t.paper);
    for (const [fg, bg, min, what] of [
      [t.ink, t.paper, 4.5, "text"],
      [t.ink, t.panel, 4.5, "text on panels"],
      [t.pencil, t.paper, 4.5, "muted text"],
      [t.pencil, t.panel, 4.5, "muted text on panels"],
      [t.ink, t.hover, 4.5, "text on hover"],
      [t.ink, sel, 4.5, "text on the highlighter wash"],
      [t.nodeLine, t.paper, 3, "state outlines"],
      [t.edge, t.paper, 3, "transition lines"],
      [t.pen, t.paper, 3, "focus ring"],
    ] as [string, string, number, string][])
      if (contrast(fg, bg) < min)
        out.push(
          `${mode}: ${what} contrast ${contrast(fg, bg).toFixed(2)} is below ${min}`,
        );
  }
  return out;
}
const TOKEN_VARS = {
  paper: "--canvas",
  panel: "--panel",
  raised: "--raise",
  hover: "--hover",
  line: "--line",
  hairline: "--line2",
  grid: "--grid",
  ink: "--ink",
  pencil: "--muted",
  faint: "--faint",
  pen: "--acc",
  highlighter: "--mark",
  highlighterWash: "--acc-soft",
  edge: "--eline",
  nodeLine: "--nline",
  nodeFill: "--nfill",
  added: "--add",
  removed: "--rem",
  changed: "--chg",
  keyword: "--tk",
  string: "--ts",
  number: "--tn",
  comment: "--tc",
  function: "--tf",
  type: "--tt",
  property: "--tp",
  punctuation: "--to",
};
/** Apply a theme in the resolved mode: core tokens as given, text colours shaded until readable. */
function applyAppearance(
  theme: Theme,
  mode: "light" | "dark",
  accent: { pen: string; highlighter: string } | null,
) {
  const t = resolveTokens(theme[mode]),
    root = document.documentElement,
    grounds = [t.paper, t.panel];
  // A chosen accent replaces the theme's pen and highlighter (links, focus, "where you are").
  if (accent) {
    t.pen = accent.pen;
    t.highlighter = accent.highlighter;
    t.highlighterWash =
      accent.highlighter.slice(0, 7) + (mode === "dark" ? "40" : "59");
  }
  // Accents carry text (links, diff labels, code), so each must read at 4.5:1 on paper and panels.
  for (const k of ["pen", "added", "removed", "changed", ...SYNTAX])
    t[k] =
      readable(
        t[k],
        grounds,
        k === "comment" || k === "punctuation" ? 3.5 : 4.5,
      ) || t.ink;
  for (const [k, v] of Object.entries(TOKEN_VARS))
    root.style.setProperty(v, t[k]);
  root.style.setProperty(
    "--mark-ink",
    contrast(t.ink, t.highlighter) >= contrast(t.paper, t.highlighter)
      ? t.ink
      : t.paper,
  );
  root.style.colorScheme = mode;
  root.dataset.theme = mode;
  root.dataset.themeId = theme.id;
  if (mode === "dark") root.setAttribute("data-scheme-dark", "");
  else root.removeAttribute("data-scheme-dark");
}

export {
  CORE,
  OPTIONAL,
  THEMES,
  contrast,
  readable,
  resolveTokens,
  themeProblems,
  applyAppearance,
  toHsl,
};
