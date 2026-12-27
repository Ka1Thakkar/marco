import type { Diff, Graph, Location } from "./types";

type Confidence = "high" | "medium" | "low";
export type Protocol = "http" | "event" | "data" | "other" | "infra";
export const PROTOCOLS: readonly (readonly [Protocol, string])[] = [
  ["http", "HTTP"],
  ["event", "Events"],
  ["data", "Data"],
  ["other", "Other"],
  ["infra", "Infrastructure"],
];

/** A service, a database, or a topic that services publish to and handle. */
export interface MapNode {
  id: string;
  name: string;
  kind: "service" | "datastore" | "topic";
  /** The database a datastore runs: postgres, redis… */
  engine?: string;
  /** What a service is for the others when it is infrastructure: config, registry, broker or monitoring. */
  role?: string;
  /** The infrastructure product: kafka, eureka… */
  product?: string;
  location?: Location;
  /** How the service was found: compose, package, helm, kubernetes or dockerfile. */
  source?: string;
  hosts: string[];
  ports: number[];
  /** Endpoints the service serves. */
  endpoints: { id: string; name: string; location?: Location }[];
  /** Calls from this service that marco could not match to another service. */
  unlinked: Call[];
  diff?: Diff;
}

/**
 * One call behind a link: the code that makes it, what it asks for, and the
 * code that answers. For a database or infrastructure link, a setting that names it;
 * for a reverse proxy, the rule that forwards to it; for a compose `links` entry, the entry.
 */
export interface Call {
  setting?: boolean;
  client: { name: string; location?: Location };
  endpoint: { id: string; name: string };
  handler?: { name: string; location?: Location };
  /** Its URL names the service, but no single endpoint found there fits. */
  unmatched?: boolean;
  confidence: Confidence;
  /** The client library or mechanism: fetch, feign, gateway… */
  via?: string;
  /** The URL as written, when it differs from the endpoint. */
  code?: string;
  /** Deployment settings that filled in the URL. */
  config?: { variable: string; value: string; file: string; line: number }[];
}

/** All calls from one node to another, drawn as one arrow. */
export interface MapLink {
  key: string;
  from: string;
  to: string;
  protocol: Protocol;
  calls: Call[];
  /** The best confidence among its calls: one sure call makes the link sure. */
  confidence: Confidence;
  diff?: Diff;
}

export interface SystemMap {
  nodes: MapNode[];
  links: MapLink[];
}

export interface MapOptions {
  /** Protocols switched off; new ones start on. */
  hidden: Protocol[];
  /**
   * Draw links to config servers, registries, brokers and monitoring. Off unless
   * asked for: nearly every service has them, and they bury the rest.
   */
  infra?: boolean;
  /** Leave out low-confidence calls. */
  sureOnly: boolean;
  /** Keep services that have no links. */
  isolated: boolean;
}
export const DEFAULT_OPTIONS: MapOptions = {
  hidden: [],
  infra: false,
  sureOnly: false,
  isolated: false,
};

/** Is a protocol drawn? */
export function shows(o: MapOptions, p: Protocol): boolean {
  return p === "infra" ? !!o.infra : !o.hidden.includes(p);
}
/** The options with one protocol switched. */
export function toggled(o: MapOptions, p: Protocol): MapOptions {
  if (p === "infra") return { ...o, infra: !o.infra };
  return { ...o, hidden: o.hidden.includes(p) ? o.hidden.filter((q) => q !== p) : [...o.hidden, p] };
}

const RANK: Record<Confidence, number> = { high: 2, medium: 1, low: 0 };
/** Links between two services that come from settings, and how each is drawn. */
const SETTINGS: Record<string, Protocol | undefined> = { persistsTo: "data", uses: "infra", requests: "http" };
const MESSAGES = new Set(["event", "topic", "queue", "stream", "channel", "message"]);

/** `endpoint:http:svc:GET /x` -> `http`. */
function protocolOf(endpointId: string): string {
  return endpointId.split(":")[1] ?? "";
}
function groupOf(endpointId: string): Protocol | null {
  const p = protocolOf(endpointId);
  if (p === "schedule") return null;
  if (p === "http") return "http";
  return MESSAGES.has(p) ? "event" : "other";
}

/**
 * Services and how they reach each other, from the code graph. A call belongs
 * to the service that owns its code: the service whose folder holds the file,
 * the deepest one when they nest. Endpoints belong to the service that declares
 * them. A request to an endpoint in another service is a link, and so is one
 * whose URL names a service where no single endpoint fits; a published
 * event goes to its topic, and the topic to every service that handles it.
 * Calls within one service are left out.
 */
export function systemMap(graph: Graph): SystemMap {
  const byId = new Map(graph.nodes.map((n) => [n.id, n]));
  const services = graph.nodes.filter((n) => n.kind === "service");
  const owner = new Map<string, string>();
  const handlers = new Map<string, string[]>();
  for (const e of graph.edges) {
    if (e.kind === "contains" && byId.get(e.from)?.kind === "service") owner.set(e.to, e.from);
    if (e.kind === "serves") handlers.set(e.from, [...(handlers.get(e.from) ?? []), e.to]);
  }
  const roots = services
    .flatMap((s) => (typeof s.attrs?.root === "string" ? [{ id: s.id, root: s.attrs.root.replace(/\/$/, "") }] : []))
    .sort((a, b) => b.root.length - a.root.length);
  const fileOwner = new Map<string, string | undefined>();
  const ofFile = (file: string | undefined) => {
    if (file === undefined) return undefined;
    if (!fileOwner.has(file))
      fileOwner.set(file, roots.find((r) => r.root === "" || file === r.root || file.startsWith(r.root + "/"))?.id);
    return fileOwner.get(file);
  };
  const serviceOf = (id: string) => owner.get(id) ?? ofFile(byId.get(id)?.locations[0]?.file);

  const nodes = new Map<string, MapNode>();
  for (const s of services) {
    const a = s.attrs ?? {};
    nodes.set(s.id, {
      id: s.id,
      name: s.name,
      kind: typeof a.datastore === "string" ? "datastore" : "service",
      engine: typeof a.datastore === "string" ? a.datastore : undefined,
      role: typeof a.infrastructure === "string" ? a.infrastructure : undefined,
      product: typeof a.product === "string" ? a.product : undefined,
      location: s.locations[0],
      source: typeof a.source === "string" ? a.source : undefined,
      hosts: Array.isArray(a.hosts) ? a.hosts.map(String) : [],
      ports: Array.isArray(a.ports) ? a.ports.map(Number) : [],
      endpoints: [],
      unlinked: [],
    });
  }
  for (const [endpoint, service] of owner) {
    const n = byId.get(endpoint);
    if (n?.kind === "endpoint") nodes.get(service)?.endpoints.push({ id: n.id, name: n.name, location: n.locations[0] });
  }
  for (const n of nodes.values()) n.endpoints.sort((a, b) => a.name.localeCompare(b.name));

  const links = new Map<string, MapLink>();
  const handlerOf = (id: string) => {
    const h = byId.get(id);
    return h ? { name: h.name, location: h.locations[0] } : undefined;
  };
  const add = (from: string, to: string, protocol: Protocol, call: Call) => {
    if (from === to) return;
    // Settings are kept apart from calls between the same two, so hiding one hides none of the other.
    const key = `${from}${protocol === "infra" || protocol === "data" ? "=>" : "->"}${to}`;
    let link = links.get(key);
    if (!link) links.set(key, (link = { key, from, to, protocol, calls: [], confidence: call.confidence }));
    const same = (c: Call) =>
      c.endpoint.id === call.endpoint.id &&
      c.endpoint.name === call.endpoint.name &&
      c.client.location?.file === call.client.location?.file &&
      c.client.location?.line === call.client.location?.line;
    if (link.calls.some(same)) return;
    link.calls.push(call);
    if (RANK[call.confidence] > RANK[link.confidence]) link.confidence = call.confidence;
  };

  // A service whose settings name a database keeps data in it, and one whose
  // settings name infrastructure runs on it: one call per setting. A reverse
  // proxy's configuration forwards requests to a service: one call per rule.
  // Compose `links` stand in for calls that marco did not find.
  for (const e of graph.edges) {
    const protocol = SETTINGS[e.kind];
    if (!protocol || !nodes.has(e.from) || !nodes.has(e.to)) continue;
    const config = Array.isArray(e.attrs?.config) ? (e.attrs.config as NonNullable<Call["config"]>) : [];
    for (const c of config)
      add(e.from, e.to, protocol, {
        setting: true,
        client: { name: c.value, location: { file: c.file, line: c.line } },
        endpoint: { id: e.to, name: c.variable },
        confidence: e.provenance.confidence,
        via: typeof e.attrs?.via === "string" ? e.attrs.via : undefined,
      });
  }
  for (const e of graph.edges) {
    if (e.kind !== "requests") continue;
    const target = byId.get(e.to);
    const protocol = groupOf(e.to);
    if (!target || target.kind !== "endpoint" || !protocol) continue;
    const from = serviceOf(e.from);
    if (!from) continue;
    const client = byId.get(e.from);
    const a = e.attrs ?? {};
    const call: Call = {
      client: { name: client?.name ?? e.from, location: e.locations[0] ?? client?.locations[0] },
      endpoint: { id: target.id, name: target.name },
      confidence: e.provenance.confidence,
      via: typeof a.via === "string" ? a.via : undefined,
      code: typeof a.code === "string" ? a.code : undefined,
      config: Array.isArray(a.config) ? (a.config as Call["config"]) : undefined,
    };
    const served = handlers.get(target.id) ?? [];
    if (protocol === "event") {
      const topic = `topic:${target.id}`;
      if (!nodes.has(topic))
        nodes.set(topic, { id: topic, name: target.name.replace(/^(event|topic|queue|stream|channel|message) /, ""), kind: "topic", location: target.locations[0], hosts: [], ports: [], endpoints: [], unlinked: [] });
      add(from, topic, protocol, call);
      continue;
    }
    const to = owner.get(target.id) ?? (served[0] ? serviceOf(served[0]) : undefined);
    if (!to) {
      if (served.length) continue;
      const named = typeof a.service === "string" && nodes.has(a.service) ? a.service : undefined;
      if (named && named !== from)
        add(from, named, protocol, { ...call, unmatched: true, confidence: call.confidence === "high" ? "medium" : call.confidence });
      else nodes.get(from)?.unlinked.push(call);
      continue;
    }
    add(from, to, protocol, { ...call, handler: served[0] ? handlerOf(served[0]) : undefined });
  }
  // A topic reaches every service that handles it.
  for (const topic of [...nodes.values()].filter((n) => n.kind === "topic")) {
    const endpoint = topic.id.slice("topic:".length);
    for (const h of handlers.get(endpoint) ?? []) {
      const to = serviceOf(h);
      if (to)
        add(topic.id, to, "event", {
          client: { name: topic.name, location: topic.location },
          endpoint: { id: endpoint, name: topic.name },
          handler: handlerOf(h),
          confidence: "high",
        });
    }
  }
  for (const n of nodes.values()) n.unlinked.sort((a, b) => a.endpoint.name.localeCompare(b.endpoint.name));
  return {
    nodes: [...nodes.values()].sort((a, b) => a.name.localeCompare(b.name) || a.id.localeCompare(b.id)),
    links: [...links.values()].sort((a, b) => a.key.localeCompare(b.key)),
  };
}

/** The map with the options applied: protocols, confidence, and whether services with no links stay. */
export function filterMap(map: SystemMap, o: MapOptions): SystemMap & { hidden: number } {
  const links = map.links
    .filter((l) => shows(o, l.protocol))
    .map((l) => (o.sureOnly ? { ...l, calls: l.calls.filter((c) => c.confidence !== "low") } : l))
    .filter((l) => l.calls.length);
  const linked = new Set(links.flatMap((l) => [l.from, l.to]));
  // Infrastructure that is in use is hidden by its own switch, not for want of links.
  const inUse = new Set(o.infra ? [] : map.links.filter((l) => l.protocol === "infra").map((l) => l.to));
  // A topic is only worth showing when something reaches it.
  const kept = (n: MapNode) => n.kind !== "topic" && !(inUse.has(n.id) && !linked.has(n.id));
  const nodes = map.nodes.filter((n) => linked.has(n.id) || (o.isolated && kept(n)));
  return { nodes, links, hidden: map.nodes.filter(kept).length - nodes.filter(kept).length };
}

/** The map in two refs, merged: what only head has is added, what only base has removed. */
export function mapDiff(base: SystemMap, head: SystemMap): SystemMap {
  const baseNodes = new Map(base.nodes.map((n) => [n.id, n]));
  const headNodes = new Set(head.nodes.map((n) => n.id));
  const baseLinks = new Map(base.links.map((l) => [l.key, l]));
  const headLinks = new Set(head.links.map((l) => l.key));
  const callKeys = (l: MapLink) =>
    l.calls
      // A setting is what it says, so a new value on the same line is a change.
      .map((c) => `${c.endpoint.id}@${c.client.location?.file}:${c.client.location?.line}:${c.confidence}${c.setting ? `:${c.endpoint.name}=${c.client.name}` : ""}`)
      .sort().join("|");
  const links: MapLink[] = [
    ...head.links.map((l) => {
      const was = baseLinks.get(l.key);
      return { ...l, diff: (!was ? "add" : callKeys(was) !== callKeys(l) ? "chg" : null) as Diff };
    }),
    ...base.links.filter((l) => !headLinks.has(l.key)).map((l) => ({ ...l, diff: "rem" as Diff })),
  ];
  return {
    nodes: [
      ...head.nodes.map((n) => ({ ...n, diff: (baseNodes.has(n.id) ? null : "add") as Diff })),
      ...base.nodes.filter((n) => !headNodes.has(n.id)).map((n) => ({ ...n, diff: "rem" as Diff })),
    ],
    links: links.sort((a, b) => a.key.localeCompare(b.key)),
  };
}

export interface PlacedNode {
  node: MapNode;
  x: number;
  y: number;
  w: number;
  text: string;
}
export const MAP_NODE_H = 44;
const GAP_X = 110,
  GAP_Y = 26,
  MARGIN = 40;

function short(name: string) {
  return name.length > 30 ? name.slice(0, 29) + "…" : name;
}
function nodeWidth(n: MapNode) {
  return Math.max(130, 28 + 7.2 * short(n.name).length);
}

/**
 * Columns from left to right in the direction calls go: a node sits one column
 * right of the furthest node that calls it, with cycles broken where a
 * depth-first walk meets them. Within a column, nodes are ordered by the mean
 * position of their neighbours, a few sweeps each way, which keeps most arrows
 * short. Nodes with no links go in a grid below.
 */
export function layoutMap(map: SystemMap, maxWidth = 1200) {
  const linked = new Set(map.links.flatMap((l) => [l.from, l.to]));
  const out = new Map<string, string[]>();
  for (const l of map.links) out.set(l.from, [...(out.get(l.from) ?? []), l.to]);
  const ids = map.nodes.filter((n) => linked.has(n.id)).map((n) => n.id);
  // Drop back edges, then take each node's longest path from a source.
  const state = new Map<string, 1 | 2>();
  const forward = new Map<string, string[]>();
  const order: string[] = [];
  const visit = (id: string) => {
    state.set(id, 1);
    for (const to of out.get(id) ?? []) {
      if (state.get(to) === 1) continue;
      forward.set(id, [...(forward.get(id) ?? []), to]);
      if (!state.has(to)) visit(to);
    }
    state.set(id, 2);
    order.push(id);
  };
  const incoming = new Set(map.links.map((l) => l.to));
  for (const id of [...ids.filter((i) => !incoming.has(i)), ...ids]) if (!state.has(id)) visit(id);
  const rank = new Map<string, number>(ids.map((i) => [i, 0]));
  for (const id of order.reverse())
    for (const to of forward.get(id) ?? []) rank.set(to, Math.max(rank.get(to)!, rank.get(id)! + 1));

  const byId = new Map(map.nodes.map((n) => [n.id, n]));
  const columns: MapNode[][] = [];
  for (const id of ids) (columns[rank.get(id)!] ??= []).push(byId.get(id)!);
  for (const c of columns) c.sort((a, b) => a.name.localeCompare(b.name) || a.id.localeCompare(b.id));
  const pos = new Map<string, number>();
  columns.forEach((c) => c.forEach((n, i) => pos.set(n.id, i)));
  const neighbours = new Map<string, string[]>();
  for (const l of map.links) {
    neighbours.set(l.from, [...(neighbours.get(l.from) ?? []), l.to]);
    neighbours.set(l.to, [...(neighbours.get(l.to) ?? []), l.from]);
  }
  for (let sweep = 0; sweep < 6; sweep++) {
    for (const c of sweep % 2 ? [...columns].reverse() : columns) {
      const score = new Map(
        c.map((n) => {
          const ns = (neighbours.get(n.id) ?? []).map((m) => pos.get(m)!).filter((v) => v !== undefined);
          return [n.id, ns.length ? ns.reduce((a, b) => a + b, 0) / ns.length : pos.get(n.id)!];
        }),
      );
      c.sort((a, b) => score.get(a.id)! - score.get(b.id)! || a.id.localeCompare(b.id));
      c.forEach((n, i) => pos.set(n.id, i));
    }
  }

  const placed = new Map<string, PlacedNode>();
  const tallest = Math.max(0, ...columns.map((c) => c.length));
  const height = tallest * (MAP_NODE_H + GAP_Y) - GAP_Y;
  let x = MARGIN;
  for (const c of columns) {
    const w = Math.max(...c.map(nodeWidth));
    let y = MARGIN + (height - (c.length * (MAP_NODE_H + GAP_Y) - GAP_Y)) / 2;
    for (const node of c) {
      placed.set(node.id, { node, x: x + (w - nodeWidth(node)) / 2, y, w: nodeWidth(node), text: short(node.name) });
      y += MAP_NODE_H + GAP_Y;
    }
    x += w + GAP_X;
  }
  let width = Math.max(x - GAP_X + MARGIN, MARGIN * 2);
  let bottom = MARGIN + Math.max(height, 0) + (columns.length ? MARGIN : 0);

  // Services with no links, in rows under the graph.
  const rest = map.nodes.filter((n) => !linked.has(n.id));
  const limit = Math.max(maxWidth, width - MARGIN);
  let rx = MARGIN,
    ry = bottom + (columns.length ? 20 : 0);
  const restTop = ry;
  for (const node of rest) {
    const w = nodeWidth(node);
    if (rx + w > limit && rx > MARGIN) {
      rx = MARGIN;
      ry += MAP_NODE_H + GAP_Y;
    }
    placed.set(node.id, { node, x: rx, y: ry, w, text: short(node.name) });
    rx += w + 24;
    width = Math.max(width, rx - 24 + MARGIN);
  }
  if (rest.length) bottom = ry + MAP_NODE_H + MARGIN;
  return { placed, width, height: bottom, rest: rest.length ? restTop : null, rank };
}

/**
 * The curve for a link: rightward between columns, a loop underneath when it goes
 * back or stays in a column. `shift` sets a second link between the same two apart.
 */
export function mapPath(a: PlacedNode, b: PlacedNode, shift = 0) {
  if (b.x > a.x + a.w) {
    const ax = a.x + a.w,
      ay = a.y + MAP_NODE_H / 2 + shift,
      bx = b.x,
      by = b.y + MAP_NODE_H / 2 + shift,
      mx = (ax + bx) / 2;
    return { d: `M${ax} ${ay} C${mx} ${ay},${mx} ${by},${bx} ${by}`, x: mx, y: (ay + by) / 2 - 5 };
  }
  const ax = a.x + a.w / 2,
    bx = b.x + b.w / 2,
    ay = a.y + MAP_NODE_H,
    by = b.y + MAP_NODE_H,
    low = Math.max(ay, by) + 30 + Math.min(80, Math.abs(ax - bx) / 5) + 2 * shift;
  return { d: `M${ax} ${ay} C${ax} ${low},${bx} ${low},${bx} ${by}`, x: (ax + bx) / 2, y: low - 6 };
}

/** What a focus lights: a node with its links and neighbours, or a link with its two ends. */
export function lit(map: SystemMap, focus: string | null): { nodes: Set<string>; links: Set<string> } | null {
  if (!focus) return null;
  const link = map.links.find((l) => l.key === focus);
  if (link) return { nodes: new Set([link.from, link.to]), links: new Set([link.key]) };
  if (!map.nodes.some((n) => n.id === focus)) return null;
  const links = map.links.filter((l) => l.from === focus || l.to === focus);
  return { nodes: new Set([focus, ...links.flatMap((l) => [l.from, l.to])]), links: new Set(links.map((l) => l.key)) };
}
