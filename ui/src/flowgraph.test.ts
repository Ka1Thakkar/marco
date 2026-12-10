import { expect, it } from "vitest";
import { flowDiff, flowOf, flowRoutes, layoutFlow, pathThrough, stepText } from "./flowgraph";
import type { Graph } from "./types";

const p = { source: "syntax" as const, confidence: "high" as const };
const node = (id: string, kind: string) => ({ id, kind, name: id.split(":").pop()!, locations: [{ file: "a.ts", line: 1 }], provenance: p });
const edge = (kind: string, from: string, to: string, attrs?: Record<string, unknown>) => ({
  id: `${kind}:${from}->${to}:${Math.random()}`,
  kind,
  from,
  to,
  locations: [{ file: "a.ts", line: 2 }],
  attrs,
  provenance: p,
});
function graph(extra: Graph["edges"] = []): Graph {
  return {
    schemaVersion: "0.2",
    workspace: { root: ".", files: 1, recognizers: [] },
    nodes: [
      node("fn:ui.tsx:Card", "uiComponent"),
      node("fn:ui.tsx:Card > save", "function"),
      node("endpoint:convex:books.finish", "endpoint"),
      node("fn:convex/books.ts:mutation:finish > handler", "function"),
      node("fn:convex/model.ts:markRead", "function"),
      node("domain:convex:books.status", "stateDomain"),
      node("domain:ts:BookStatus", "stateDomain"),
      node("fn:other.ts:unrelated", "function"),
    ],
    edges: [
      edge("triggers", "fn:ui.tsx:Card", "fn:ui.tsx:Card > save", { event: "onClick" }),
      edge("requests", "fn:ui.tsx:Card > save", "endpoint:convex:books.finish", { via: "useMutation" }),
      edge("serves", "endpoint:convex:books.finish", "fn:convex/books.ts:mutation:finish > handler"),
      edge("calls", "fn:convex/books.ts:mutation:finish > handler", "fn:convex/model.ts:markRead"),
      edge("writes", "fn:convex/model.ts:markRead", "domain:convex:books.status"),
      edge("mirrors", "domain:convex:books.status", "domain:ts:BookStatus"),
      edge("calls", "fn:other.ts:unrelated", "fn:ui.tsx:Card"),
      ...extra,
    ],
    stateMachines: [],
  };
}

it("walks back from a state to the UI event that starts it, one row per layer", () => {
  const f = flowOf(graph(), "domain:convex:books.status");
  const layer = Object.fromEntries(f.nodes.map((n) => [n.id, n.layer]));
  expect(layer).toMatchObject({
    "fn:ui.tsx:Card": "ui",
    "fn:ui.tsx:Card > save": "client",
    "endpoint:convex:books.finish": "endpoint",
    "fn:convex/books.ts:mutation:finish > handler": "server",
    "fn:convex/model.ts:markRead": "server",
    "domain:convex:books.status": "state",
    "domain:ts:BookStatus": "state",
  });
  // Callers of the UI are upstream too; the walk has no layer cut-off.
  expect(layer["fn:other.ts:unrelated"]).toBe("client");
  expect(f.edges.find((e) => e.kind === "triggers")?.label).toBe("onClick");
  expect(f.truncated).toBe(false);
  expect(flowOf(graph(), "domain:convex:books.status", 3).truncated).toBe(true);
});

it("lays rows out without overlapping nodes", () => {
  const L = layoutFlow(flowOf(graph(), "domain:convex:books.status"));
  expect(L.rows.map((r) => r.layer)).toEqual(["ui", "client", "endpoint", "server", "state"]);
  const placed = [...L.placed.values()];
  for (const a of placed)
    for (const b of placed)
      if (a !== b && a.y === b.y) expect(a.x + a.w <= b.x || b.x + b.w <= a.x).toBe(true);
  expect(L.width).toBeGreaterThan(0);
});

it("marks what a change added and removed, matching edges by kind and ends", () => {
  const base = flowOf(graph(), "domain:convex:books.status");
  const head = flowOf(
    graph([edge("calls", "fn:convex/books.ts:mutation:finish > handler", "fn:convex/model.ts:audit"), edge("writes", "fn:convex/model.ts:audit", "domain:convex:books.status")]),
    "domain:convex:books.status",
  );
  // Same edges with new ids (byte offsets move) are not changes.
  const d = flowDiff(base, flowOf(graph(), "domain:convex:books.status"));
  expect(d.edges.every((e) => e.diff === null)).toBe(true);
  const added = flowDiff(base, head);
  expect(added.nodes.find((n) => n.id === "fn:convex/model.ts:audit")?.diff).toBe("add");
  expect(added.edges.filter((e) => e.diff === "add")).toHaveLength(2);
  const removed = flowDiff(head, base);
  expect(removed.edges.filter((e) => e.diff === "rem")).toHaveLength(2);
  // Nodes in both refs whose connections changed are changed, not unchanged.
  expect(added.nodes.find((n) => n.id === "fn:convex/books.ts:mutation:finish > handler")?.diff).toBe("chg");
  expect(added.nodes.find((n) => n.id === "domain:convex:books.status")?.diff).toBe("chg");
  expect(added.nodes.find((n) => n.id === "fn:ui.tsx:Card")?.diff).toBe(null);
  // A function in both whose code was edited is changed.
  const hashed = (h: string) => {
    const g = graph();
    g.nodes = g.nodes.map((n) => (n.id === "fn:ui.tsx:Card" ? { ...n, attrs: { hash: h } } : n));
    return flowOf(g, "domain:convex:books.status");
  };
  expect(flowDiff(hashed("a"), hashed("b")).nodes.find((n) => n.id === "fn:ui.tsx:Card")?.diff).toBe("chg");
  expect(flowDiff(hashed("a"), hashed("a")).nodes.find((n) => n.id === "fn:ui.tsx:Card")?.diff).toBe(null);
  // An edge in both whose confidence changed is changed.
  const unsure = flowOf(graph(), "domain:convex:books.status");
  unsure.edges[0] = { ...unsure.edges[0], confidence: "low" };
  expect(flowDiff(base, unsure).edges.find((e) => e.key === unsure.edges[0].key)?.diff).toBe("chg");
});

it("lights the path through a focused node", () => {
  const f = flowOf(graph(), "domain:convex:books.status");
  const lit = pathThrough(f, "endpoint:convex:books.finish");
  expect(lit.has("fn:ui.tsx:Card")).toBe(true);
  expect(lit.has("domain:convex:books.status")).toBe(true);
  expect(lit.has("domain:ts:BookStatus")).toBe(true);
});

it("keeps upstream callers of a node in a cycle with the focus", () => {
  const f = {
    nodes: [],
    edges: [
      { kind: "calls", from: "focus", to: "helper", key: "a" },
      { kind: "calls", from: "helper", to: "focus", key: "b" },
      { kind: "calls", from: "caller", to: "helper", key: "c" },
    ],
    truncated: false,
  } as unknown as Parameters<typeof pathThrough>[0];
  expect(pathThrough(f, "focus").has("caller")).toBe(true);
});

it("walks from where a flow starts down to the state, one sentence per step", () => {
  const f = flowOf(graph(), "domain:convex:books.status");
  const [main, ...rest] = flowRoutes(f);
  expect(rest).toHaveLength(0);
  expect(main.ids).toEqual([
    "fn:other.ts:unrelated",
    "fn:ui.tsx:Card",
    "fn:ui.tsx:Card > save",
    "endpoint:convex:books.finish",
    "fn:convex/books.ts:mutation:finish > handler",
    "fn:convex/model.ts:markRead",
    "domain:convex:books.status",
  ]);
  // Nodes and the edges between them alternate.
  expect(main.steps.map((s) => s.type)).toEqual(["node", ...Array(6).fill(["edge", "node"]).flat()]);
  const text = main.steps.map((s) => stepText(f, s));
  expect(text).toContain("Card runs Card > save on onClick");
  expect(text).toContain("Card > save requests books.finish through useMutation");
  expect(text).toContain("markRead writes books.status");
  expect(text.at(-1)).toBe("books.status is the state");
  // A focus keeps only routes through it.
  expect(flowRoutes(f, "fn:convex/model.ts:markRead")).toHaveLength(1);
  expect(flowRoutes(f, "domain:ts:BookStatus")).toHaveLength(0);
});

it("words events and schedules as publishing and running", () => {
  const f = {
    nodes: [
      { id: "fn:a", name: "pay", layer: "server" },
      { id: "endpoint:event:OrderPaid", name: "event OrderPaid", layer: "endpoint" },
      { id: "endpoint:schedule:S.sweep", name: "S.sweep (every 60000 ms)", layer: "endpoint" },
      { id: "fn:b", name: "sweep", layer: "server" },
    ],
    edges: [
      { key: "r", kind: "requests", from: "fn:a", to: "endpoint:event:OrderPaid", label: "publishEvent" },
      { key: "s", kind: "serves", from: "endpoint:schedule:S.sweep", to: "fn:b", label: "" },
    ],
  } as unknown as Parameters<typeof stepText>[0];
  expect(stepText(f, { type: "edge", key: "r" } as Parameters<typeof stepText>[1])).toBe("pay publishes event OrderPaid");
  expect(stepText(f, { type: "edge", key: "s" } as Parameters<typeof stepText>[1])).toBe("S.sweep (every 60000 ms) runs sweep");
});
