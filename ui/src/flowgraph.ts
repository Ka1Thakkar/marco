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
  const baseEdges = new Set(base.edges.map((e) => e.key));
  return {
    nodes: [
      ...head.nodes.map((n) => ({ ...n, diff: baseNodes.has(n.id) ? null : ("add" as Diff) })),
      ...base.nodes.filter((n) => !headNodes.has(n.id)).map((n) => ({ ...n, diff: "rem" as Diff })),
    ],
    edges: [
      ...head.edges.map((e) => ({ ...e, diff: baseEdges.has(e.key) ? null : ("add" as Diff) })),
      ...base.edges.filter((e) => !headEdges.has(e.key)).map((e) => ({ ...e, diff: "rem" as Diff })),
    ],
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

/** Only the nodes in `keep`, and the edges between them. */
export function subflow(flow: Flow, keep: Set<string>): Flow {
  return {
    nodes: flow.nodes.filter((n) => keep.has(n.id)),
    edges: flow.edges.filter((e) => keep.has(e.from) && keep.has(e.to)),
    truncated: flow.truncated,
  };
}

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
