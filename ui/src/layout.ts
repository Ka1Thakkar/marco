import type { Machine, Transition, Diff } from "./types";
import { label } from "./model";
export interface Position {
  x: number;
  y: number;
  w: number;
  h: number;
  l: number;
}
export interface LayoutEdge {
  key: string;
  from: string;
  to: string;
  labels: Set<string>;
  transitions: Transition[];
  diff?: Diff;
  low?: boolean;
}
export function edgesOf(m: Machine) {
  const map = new Map<string, LayoutEdge>();
  for (const t of m.transitions)
    for (const f of t.initial ? ["[*]"] : t.from)
      for (const to of t.to) {
        const k = f + "→" + to;
        if (!map.has(k))
          map.set(k, {
            key: k,
            from: f,
            to,
            labels: new Set(),
            transitions: [],
          });
        const e = map.get(k)!;
        e.labels.add(label(t));
        e.transitions.push(t);
      }
  for (const e of map.values()) {
    const d = e.transitions.map((t) => t.diff);
    // All added or all removed keeps that colour; any other mix is a change.
    e.diff = d.every((x) => x === "add")
      ? "add"
      : d.every((x) => x === "rem")
        ? "rem"
        : d.some((x) => x)
          ? "chg"
          : null;
    e.low = e.transitions.every((t) => t.provenance.confidence === "low");
  }
  return [...map.values()];
}

/**
 * What an edge's label says: its triggers, or the first one and how many more
 * when they do not fit, so a name is never cut in the middle. `tw` is its width.
 */
export function edgeLabel(e: LayoutEdge) {
  const names = [...e.labels],
    full = names.join(", "),
    first = names[0].length > 26 ? names[0].slice(0, 25) + "…" : names[0],
    text = full.length <= 28 ? full : names.length > 1 ? `${first} +${names.length - 1}` : first;
  return { full, text, tw: 6.2 * text.length + 8 };
}

export function layout(m: Machine) {
  const edges = edgesOf(m),
    states = m.states.map((s) => s.value);
  const any = edges.some((e) => e.from === "*" || e.to === "*");
  const back = new Set<LayoutEdge>(),
    seen = new Set<string>(),
    stack = new Set<string>();
  const dfs = (v: string) => {
    seen.add(v);
    stack.add(v);
    for (const e of edges)
      if (e.from === v && e.to !== v) {
        if (stack.has(e.to)) back.add(e);
        else if (!seen.has(e.to)) dfs(e.to);
      }
    stack.delete(v);
  };
  dfs("[*]");
  if (any) dfs("*");
  const layer = new Map([["[*]", 0]]);
  if (any) layer.set("*", 0);
  for (let i = 0; i < states.length + 2; i++)
    for (const e of edges) {
      if (
        back.has(e) ||
        e.from === e.to ||
        !layer.has(e.from) ||
        e.from === "*"
      )
        continue;
      if ((layer.get(e.to) ?? -1) < layer.get(e.from)! + 1)
        layer.set(e.to, layer.get(e.from)! + 1);
    }
  const reached = Math.max(1, ...layer.values());
  for (const s of states)
    if (!layer.has(s))
      layer.set(
        s,
        edges.some((e) => e.from === "*" && e.to === s) ? 1 : reached + 1,
      );
  const ids = ["[*]", ...(any ? ["*"] : []), ...states];
  const cols = Array.from(
    { length: Math.max(...layer.values()) + 1 },
    () => [] as string[],
  );
  ids.forEach((id) => cols[layer.get(id)!].push(id));
  const W = (id: string) =>
      id === "[*]" ? 16 : Math.max(76, 22 + 7.4 * (id === "*" ? 9 : id.length)),
    H = 34,
    GX = 118,
    GY = 30,
    P = 24;
  // Each gap between columns is wide enough for the labels of the edges that
  // cross only it, so a label sits between its states rather than over them.
  const gaps = cols.map((_, i) =>
    Math.max(
      GX,
      ...edges
        .filter((e) => !back.has(e) && layer.get(e.from) === i && layer.get(e.to) === i + 1)
        .map((e) => edgeLabel(e).tw + 36),
    ),
  );
  const widths = cols.map((c) => Math.max(16, ...c.map(W))),
    heights = cols.map((c) => Math.max(0, c.length * (H + GY) - GY)),
    maxH = Math.max(H, ...heights),
    pos = new Map<string, Position>();
  let x = P;
  cols.forEach((c, i) => {
    let y = P + 34 + (maxH - heights[i]) / 2;
    c.forEach((id) => {
      const w = W(id);
      pos.set(id, { x: x + (widths[i] - w) / 2, y, w, h: H, l: i });
      y += H + GY;
    });
    x += widths[i] + gaps[i];
  });
  const L = { pos, edges, width: x - gaps[cols.length - 1] + P + 60, height: maxH + P * 2 + 80 };
  return L;
}
export function path(a: Position, b: Position, bend = { n: 0, down: false }) {
  if (a === b) {
    const cx = a.x + a.w / 2;
    return curve([cx - 12, a.y, cx - 30, a.y - 44, cx + 30, a.y - 44, cx + 12, a.y], cx, a.y - 38);
  }
  if (b.l > a.l) {
    const ax = a.x + a.w,
      ay = a.y + a.h / 2,
      bx = b.x,
      by = b.y + b.h / 2,
      dx = (bx - ax) / 2;
    return curve([ax, ay, ax + dx, ay, bx - dx, by, bx, by], (ax + bx) / 2, (ay + by) / 2 - 6);
  }
  if (b.l === a.l) {
    const x1 = a.x + a.w,
      y1 = a.y + a.h / 2,
      x2 = b.x + b.w,
      y2 = b.y + b.h / 2,
      o = Math.max(x1, x2) + 34 + 16 * bend.n;
    return curve([x1, y1, o, y1, o, y2, x2, y2], o - 2, (y1 + y2) / 2 + 4);
  }
  const sx = a.x + a.w / 2,
    ex = b.x + b.w / 2,
    dn = bend.down,
    sy = dn ? a.y + a.h : a.y,
    ey = dn ? b.y + b.h : b.y,
    off = (dn ? 1 : -1) * (40 + 18 * bend.n + Math.abs(sx - ex) * 0.1),
    my = (dn ? Math.max(sy, ey) : Math.min(sy, ey)) + off;
  return curve([sx, sy, sx, my, ex, my, ex, ey], (sx + ex) / 2, my + (dn ? -4 : 12));
}

/** A cubic Bézier from its four points, with where its label sits. */
function curve(c: number[], x: number, y: number) {
  const [x0, y0, x1, y1, x2, y2, x3, y3] = c;
  return { d: `M${x0} ${y0} C${x1} ${y1},${x2} ${y2},${x3} ${y3}`, c, x, y };
}

/** Points along a cubic Bézier, close enough to bound what it draws. */
function samples(c: number[]) {
  const out: [number, number][] = [];
  for (let i = 0; i <= 16; i++) {
    const t = i / 16,
      u = 1 - t,
      a = u * u * u,
      b = 3 * u * u * t,
      d = 3 * u * t * t,
      e = t * t * t;
    out.push([a * c[0] + b * c[2] + d * c[4] + e * c[6], a * c[1] + b * c[3] + d * c[5] + e * c[7]]);
  }
  return out;
}

/** Header height of a cluster card, and the room kept around its content. */
const HEADER = 60,
  MARGIN = 16;

export function packClusters(machines: Machine[]) {
  let x = 0,
    y = 0,
    h = 0;
  return machines.map((m) => {
    const L = layout(m),
      w = L.width + 20,
      height = L.height + 40;
    const placed: { x: number; y: number; w: number }[] = [];
    const geometry = new Map<
      string,
      {
        d: string;
        c: number[];
        x: number;
        y: number;
        text: string;
        tw: number;
        full: string;
      }
    >();
    const right = new Map<number, number>();
    let up = 0,
      down = 0;
    for (const e of L.edges) {
      const a = L.pos.get(e.from),
        b = L.pos.get(e.to);
      if (!a || !b) continue;
      const n = b.l === a.l ? (right.get(a.l) ?? 0) : a.y > b.y ? down++ : up++;
      if (b.l === a.l) right.set(a.l, n + 1);
      const p = path(a, b, { n, down: a.y > b.y }),
        { full, text, tw } = edgeLabel(e);
      // Try the label where it belongs, then a step above, below, and further
      // out, keeping clear of other labels and of the states themselves.
      const clear = (y: number) =>
        !placed.some((r) => Math.abs(r.x - p.x) < (r.w + tw) / 2 + 4 && Math.abs(r.y - y) < 16) &&
        ![...L.pos.values()].some(
          (s) => p.x + tw / 2 > s.x - 4 && p.x - tw / 2 < s.x + s.w + 4 && y > s.y - 6 && y - 11 < s.y + s.h + 4,
        );
      const step = [0, -16, 16, -32, 32, -48, 48, -64, 64, -80, 80].find((d) => clear(p.y + d));
      if (step !== undefined) p.y += step;
      placed.push({ ...p, w: tw });
      geometry.set(e.key, { ...p, full, text, tw });
    }
    // Measure everything drawn (states, curves, labels), then move the content
    // below the header and size the card so nothing crosses its frame.
    let minX = Infinity,
      minY = Infinity,
      maxX = -Infinity,
      maxY = -Infinity;
    const grow = (x: number, y: number) => {
      minX = Math.min(minX, x);
      minY = Math.min(minY, y);
      maxX = Math.max(maxX, x);
      maxY = Math.max(maxY, y);
    };
    for (const p of L.pos.values()) {
      grow(p.x, p.y);
      grow(p.x + p.w, p.y + p.h);
    }
    for (const g of geometry.values()) {
      for (const [px, py] of samples(g.c)) grow(px, py);
      grow(g.x - g.tw / 2, g.y - 11);
      grow(g.x + g.tw / 2, g.y + 4);
    }
    const ox = Math.max(10, MARGIN - minX),
      oy = Math.max(30, HEADER + MARGIN - minY),
      cw = Math.max(w, ox + maxX + MARGIN),
      ch = Math.max(height, oy + maxY + MARGIN);
    if (x + cw > 2100 && x) {
      x = 0;
      y += h + 70;
      h = 0;
    }
    const c = { m, L, x, y, w: cw, h: ch, ox, oy, geometry };
    x += cw + 70;
    h = Math.max(h, ch);
    return c;
  });
}
