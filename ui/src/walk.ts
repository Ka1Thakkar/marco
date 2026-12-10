import type { Machine } from "./types";
import { layout, type LayoutEdge } from "./layout";
export type WalkStep =
  { type: "edge"; edge: LayoutEdge } | { type: "state"; state: string };
export function edgeSteps(edge: LayoutEdge): WalkStep[] {
  return [
    { type: "edge", edge },
    { type: "state", state: edge.to },
  ];
}
export function firstSteps(m: Machine): WalkStep[] {
  const first = layout(m).edges.find((e) => e.from === "[*]");
  return first
    ? edgeSteps(first)
    : m.states[0]
      ? [{ type: "state", state: m.states[0].value }]
      : [];
}
export function choicesAt(m: Machine, state: string) {
  return layout(m).edges.filter(
    (e) => e.from === state || (e.from === "*" && e.to !== state),
  );
}
export function scenarios(m: Machine) {
  const edges = layout(m).edges,
    out: WalkStep[][] = [];
  function go(state: string, steps: WalkStep[], seen: Set<string>) {
    if (out.length >= 17) return;
    const next = edges.filter(
      (e) => e.from === state && e.to !== state && !seen.has(e.to),
    );
    if (!next.length) {
      out.push(steps);
      return;
    }
    for (const e of next)
      go(e.to, [...steps, ...edgeSteps(e)], new Set([...seen, e.to]));
  }
  for (const e of edges.filter((e) => e.from === "[*]"))
    go(e.to, edgeSteps(e), new Set([e.to]));
  out.sort((a, b) => b.length - a.length);
  return out.map((steps, i) => {
    const states = steps.flatMap((s) => (s.type === "state" ? [s.state] : []));
    return {
      steps,
      states,
      title: (i === 0 ? "Main path to " : "Ends at ") + states.at(-1),
    };
  });
}
