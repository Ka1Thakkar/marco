import type { Diff, Graph, Location } from "./types";

/** Rows of the flow view, top to bottom. */
export const LAYERS = ["ui", "client", "endpoint", "server", "state"] as const;
export type Layer = (typeof LAYERS)[number];
export const LAYER_NAMES: Record<Layer, string> = {
  ui: "UI",
  client: "Code",
  endpoint: "Endpoints",
  server: "Handlers",
  state: "State",
};

export interface FlowNode {
  id: string;
  name: string;
  kind: string;
  layer: Layer;
  location?: Location;
  /** Fingerprint of the code, for functions: a change means the body was edited. */
  hash?: string;
  diff?: Diff;
}
export interface FlowEdge {
  /** Kind, from and to: stable across refs, unlike edge ids that carry byte offsets. */
  key: string;
  kind: string;
  from: string;
  to: string;
  label: string;
  confidence: "high" | "medium" | "low";
  location?: Location;
  diff?: Diff;
}
export interface Flow {
  nodes: FlowNode[];
  edges: FlowEdge[];
  /** True when the flow was cut at the node limit. */
  truncated: boolean;
}

/** Edge kinds that carry a flow toward state, followed backwards from it. */
const UPSTREAM = new Set(["writes", "reads", "calls", "requests", "serves", "triggers"]);

function label(e: Graph["edges"][number]): string {
  const a = e.attrs ?? {};
  if (e.kind === "triggers") return String(a.event ?? "");
  if (e.kind === "requests") return String(a.via ?? "");
  return "";
}

/**
 * Everything that leads to one state machine: the functions that write or read
 * its domain, what calls them, the endpoints that serve them, the code that
 * requests those endpoints and the UI events that start it, plus domains that
 * mirror it in other layers. Walks backwards from the domain, nearest first,
 * up to `limit` nodes.
 */
export function flowOf(graph: Graph, domain: string, limit = 80): Flow {
  const nodes = new Map(graph.nodes.map((n) => [n.id, n]));
  const incoming = new Map<string, Graph["edges"]>();
  const mirrors: string[] = [];
  for (const e of graph.edges) {
    if (e.kind === "mirrors" && (e.from === domain || e.to === domain))
      mirrors.push(e.from === domain ? e.to : e.from);
    if (!UPSTREAM.has(e.kind)) continue;
    if (!incoming.has(e.to)) incoming.set(e.to, []);
    incoming.get(e.to)!.push(e);
  }
  const seen = new Set<string>([domain, ...mirrors]);
  const queue = [...seen];
  let truncated = false;
  while (queue.length) {
    const id = queue.shift()!;
    for (const e of incoming.get(id) ?? []) {
      if (seen.has(e.from)) continue;
      if (seen.size >= limit) {
        truncated = true;
        break;
      }
      seen.add(e.from);
      queue.push(e.from);
    }
  }

  const edges: FlowEdge[] = [];
  const keys = new Set<string>();
  for (const e of graph.edges) {
    if (!seen.has(e.from) || !seen.has(e.to)) continue;
    if (!UPSTREAM.has(e.kind) && e.kind !== "mirrors") continue;
    const key = `${e.kind}:${e.from}->${e.to}`;
    if (keys.has(key)) continue;
    keys.add(key);
    edges.push({
      key,
      kind: e.kind,
      from: e.from,
      to: e.to,
      label: label(e),
      confidence: e.provenance.confidence,
      location: e.locations[0],
    });
  }

  // Functions an endpoint runs, and what they call, are server code.
  const server = new Set<string>();
  const next = edges.filter((e) => e.kind === "serves").map((e) => e.to);
  while (next.length) {
    const id = next.pop()!;
    if (server.has(id)) continue;
    server.add(id);
    for (const e of edges) if (e.kind === "calls" && e.from === id) next.push(e.to);
  }
  const layerOf = (id: string, kind: string): Layer =>
    kind === "stateDomain"
      ? "state"
      : kind === "endpoint"
        ? "endpoint"
        : kind === "uiComponent"
          ? "ui"
          : server.has(id)
            ? "server"
            : "client";

  return {
    nodes: [...seen].map((id) => {
      const n = nodes.get(id);
      const kind = n?.kind ?? (id.startsWith("domain:") ? "stateDomain" : "function");
      return {
        id,
        name: n?.name ?? id.replace(/^[a-z]+:/, ""),
        kind,
        layer: layerOf(id, kind),
        location: n?.locations[0],
        hash: n?.attrs?.hash === undefined ? undefined : String(n.attrs.hash),
      };
    }),
    edges,
    truncated,
  };
}

/**
 * The flow in two refs, merged: nodes and edges only in head are added, only in
 * base removed. Edges match by kind and endpoints, never by id.
 */
export function flowDiff(base: Flow, head: Flow): Flow {
  const headNodes = new Map(head.nodes.map((n) => [n.id, n]));
  const baseNodes = new Map(base.nodes.map((n) => [n.id, n]));
  const headEdges = new Set(head.edges.map((e) => e.key));
  const baseEdges = new Map(base.edges.map((e) => [e.key, e]));
  // An edge in both changed when how sure marco is, or what it says, changed.
  const edges: FlowEdge[] = [
    ...head.edges.map((e) => {
      const was = baseEdges.get(e.key);
      const diff: Diff = !was ? "add" : was.confidence !== e.confidence || was.label !== e.label ? "chg" : null;
      return { ...e, diff };
    }),
    ...base.edges.filter((e) => !headEdges.has(e.key)).map((e) => ({ ...e, diff: "rem" as Diff })),
  ];
  // A node in both changed when its code was edited, or something it connects
  // to was added or removed.
  const edited = (n: FlowNode) => {
    const was = baseNodes.get(n.id)?.hash;
    return was !== undefined && n.hash !== undefined && was !== n.hash;
  };
  const touched = new Set(edges.filter((e) => e.diff === "add" || e.diff === "rem").flatMap((e) => [e.from, e.to]));
  return {
    nodes: [
      ...head.nodes.map((n) => ({ ...n, diff: !baseNodes.has(n.id) ? ("add" as Diff) : touched.has(n.id) || edited(n) ? ("chg" as Diff) : null })),
      ...base.nodes.filter((n) => !headNodes.has(n.id)).map((n) => ({ ...n, diff: "rem" as Diff })),
    ],
    edges,
    truncated: base.truncated || head.truncated,
  };
}

/** The nodes on a path through `focus`: everything upstream of it and everything it leads to. */
export function pathThrough(flow: Flow, focus: string): Set<string> {
  const out = new Set([focus]);
  // Each direction keeps its own visits: a node reached downstream may still
  // lead further upstream around a cycle.
  for (const forward of [true, false]) {
    const seen = new Set([focus]);
    const stack = [focus];
    while (stack.length) {
      const id = stack.pop()!;
      for (const e of flow.edges) {
        const [here, there] = forward ? [e.from, e.to] : [e.to, e.from];
        if (here === id && !seen.has(there)) {
          seen.add(there);
          out.add(there);
          stack.push(there);
        }
      }
    }
  }
  return out;
}

export interface Placed {
  node: FlowNode;
  x: number;
  y: number;
  w: number;
  text: string;
}

const GUTTER = 120,
  GAP = 28,
  NODE_H = 30,
  LINE = 50,
  BETWEEN = 46;
export const FLOW_NODE_H = NODE_H;

/**
 * One band per layer that has nodes, wrapped onto more lines when it is wider
 * than `maxWidth`. Within a layer, nodes are ordered by the mean position of
 * their neighbours, a few sweeps down and up, which keeps most edges short.
 */
export function layoutFlow(flow: Flow, maxWidth = 1100) {
  const layers = LAYERS.filter((l) => flow.nodes.some((n) => n.layer === l));
  const order = new Map<string, number>();
  const byLayer = layers.map((l) =>
    flow.nodes
      .filter((n) => n.layer === l)
      .sort((a, b) => a.name.localeCompare(b.name) || a.id.localeCompare(b.id)),
  );
  byLayer.forEach((r) => r.forEach((n, i) => order.set(n.id, i)));
  const neighbours = new Map<string, string[]>();
  for (const e of flow.edges) {
    neighbours.set(e.from, [...(neighbours.get(e.from) ?? []), e.to]);
    neighbours.set(e.to, [...(neighbours.get(e.to) ?? []), e.from]);
  }
  for (let sweep = 0; sweep < 4; sweep++) {
    const sequence = sweep % 2 ? [...byLayer].reverse() : byLayer;
    for (const row of sequence) {
      const score = (n: FlowNode) => {
        const ns = (neighbours.get(n.id) ?? []).map((m) => order.get(m)!).filter((v) => v !== undefined);
        return ns.length ? ns.reduce((a, b) => a + b, 0) / ns.length : order.get(n.id)!;
      };
      const scores = new Map(row.map((n) => [n.id, score(n)]));
      row.sort((a, b) => scores.get(a.id)! - scores.get(b.id)! || a.id.localeCompare(b.id));
      row.forEach((n, i) => order.set(n.id, i));
    }
  }
  // Wrap each layer into lines no wider than maxWidth.
  const lines = byLayer.map((row) => {
    const out: FlowNode[][] = [[]];
    let width = 0;
    for (const n of row) {
      const w = nodeWidth(n.name);
      if (width + w > maxWidth && out.at(-1)!.length) {
        out.push([]);
        width = 0;
      }
      out.at(-1)!.push(n);
      width += w + GAP;
    }
    return out;
  });
  const lineWidth = (line: FlowNode[]) => line.reduce((sum, n) => sum + nodeWidth(n.name) + GAP, -GAP);
  const widest = Math.max(0, ...lines.flat().map(lineWidth));
  const placed = new Map<string, Placed>();
  const rows: { layer: Layer; y: number; h: number }[] = [];
  let y = 40;
  lines.forEach((layerLines, r) => {
    rows.push({ layer: layers[r], y, h: layerLines.length * LINE - (LINE - NODE_H) });
    for (const line of layerLines) {
      let x = GUTTER + (widest - lineWidth(line)) / 2;
      for (const node of line) {
        const w = nodeWidth(node.name);
        placed.set(node.id, { node, x, y, w, text: short(node.name) });
        x += w + GAP;
      }
      y += LINE;
    }
    y += BETWEEN;
  });
  return { rows, placed, width: GUTTER + widest + 40, height: y };
}

function short(name: string) {
  return name.length > 34 ? name.slice(0, 33) + "…" : name;
}
function nodeWidth(name: string) {
  return Math.max(70, 20 + 7.2 * short(name).length);
}

/** The curve for an edge: down between rows, an arc above for edges within a row. */
export function flowPath(a: Placed, b: Placed) {
  const ax = a.x + a.w / 2,
    bx = b.x + b.w / 2;
  if (a.y === b.y) {
    const up = a.y - 26 - Math.min(60, Math.abs(ax - bx) / 6);
    return { d: `M${ax} ${a.y} C${ax} ${up},${bx} ${up},${bx} ${b.y}`, x: (ax + bx) / 2, y: up + 10 };
  }
  const down = b.y > a.y;
  const ay = down ? a.y + NODE_H : a.y,
    by = down ? b.y : b.y + NODE_H,
    my = (ay + by) / 2;
  return { d: `M${ax} ${ay} C${ax} ${my},${bx} ${my},${bx} ${by}`, x: (ax + bx) / 2, y: my - 4 };
}

/** One step of a flow walk: a node, or the edge that leads from one to the next. */
export type FlowStep = { type: "node"; id: string } | { type: "edge"; key: string };
export interface FlowRoute {
  steps: FlowStep[];
  /** Node ids along the route, first to last. */
  ids: string[];
  title: string;
}

/**
 * Paths from where a flow starts (a UI event, or code nothing in the flow
 * calls) down to the state, most layers first. With `through`, only paths
 * that pass it. Mirrors are left out: they join layers, not steps.
 */
export function flowRoutes(flow: Flow, through: string | null = null, limit = 20): FlowRoute[] {
  const hasIn = new Set<string>();
  const next = new Map<string, FlowEdge[]>();
  for (const e of flow.edges) {
    if (e.kind === "mirrors" || e.from === e.to) continue;
    hasIn.add(e.to);
    next.set(e.from, [...(next.get(e.from) ?? []), e]);
  }
  const byId = new Map(flow.nodes.map((n) => [n.id, n]));
  const found: FlowEdge[][] = [];
  let budget = 20000;
  const go = (id: string, path: FlowEdge[], seen: Set<string>) => {
    if (found.length >= 200 || --budget < 0) return;
    if (byId.get(id)?.layer === "state") {
      found.push(path);
      return;
    }
    for (const e of next.get(id) ?? []) {
      if (seen.has(e.to)) continue;
      seen.add(e.to);
      go(e.to, [...path, e], seen);
      seen.delete(e.to);
    }
  };
  const roots = flow.nodes
    .filter((n) => n.layer !== "state" && !hasIn.has(n.id))
    .sort((a, b) => LAYERS.indexOf(a.layer) - LAYERS.indexOf(b.layer) || a.name.localeCompare(b.name));
  for (const r of roots) go(r.id, [], new Set([r.id]));
  const routes = found
    .filter((p) => p.length && (!through || p.some((e) => e.from === through || e.to === through)))
    .map((p) => {
      const ids = [p[0].from, ...p.map((e) => e.to)];
      return { p, ids, layers: new Set(ids.map((id) => byId.get(id)?.layer)).size };
    })
    .sort((a, b) => b.layers - a.layers || b.ids.length - a.ids.length || a.ids.join().localeCompare(b.ids.join()));
  const name = (id: string) => byId.get(id)?.name ?? id;
  return routes.slice(0, limit).map(({ p, ids }) => ({
    ids,
    steps: [{ type: "node", id: ids[0] } as FlowStep, ...p.flatMap((e): FlowStep[] => [
      { type: "edge", key: e.key },
      { type: "node", id: e.to },
    ])],
    title: `${name(ids[0])} → ${name(ids.at(-1)!)}`,
  }));
}

/** A sentence for one step of a walk. */
export function stepText(flow: Flow, step: FlowStep): string {
  const name = (id: string) => flow.nodes.find((n) => n.id === id)?.name ?? id;
  if (step.type === "node") {
    const n = flow.nodes.find((n) => n.id === step.id);
    if (!n) return step.id;
    const where = { ui: "a UI component", client: "code", endpoint: "an endpoint", server: "a handler", state: "the state" }[n.layer];
    return `${n.name} is ${where}`;
  }
  const e = flow.edges.find((e) => e.key === step.key);
  if (!e) return step.key;
  const [a, b] = [name(e.from), name(e.to)];
  switch (e.kind) {
    case "triggers":
      return `${a} runs ${b}${e.label ? ` on ${e.label}` : ""}`;
    case "requests":
      if (/^endpoint:(event|topic):/.test(e.to)) return `${a} publishes ${b}`;
      return `${a} requests ${b}${e.label ? ` through ${e.label}` : ""}`;
    case "serves":
      if (e.from.startsWith("endpoint:schedule:")) return `${a} runs ${b}`;
      return `${a} is handled by ${b}`;
    case "writes":
      return `${a} writes ${b}`;
    case "reads":
      return `${a} reads ${b}`;
    default:
      return `${a} calls ${b}`;
  }
}
