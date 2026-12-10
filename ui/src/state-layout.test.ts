import { packClusters } from "./layout";
import { scenarios, choicesAt, firstSteps } from "./walk";
import { expect, it } from "vitest";
import { initialState, reducer } from "./store";
import { layout, edgesOf, path } from "./layout";
import type { Machine, Transition } from "./types";
const transition = (
  from: string[],
  to: string[],
  initial = false,
): Transition => ({
  id: from.join() + to.join(),
  from,
  to,
  initial,
  kind: "update",
  fromSource: "unknown",
  trigger: "write",
  write: { file: "a.ts", line: 1 },
  code: "",
  provenance: { source: "inference", confidence: "low", reason: "dynamic" },
});
const machine: Machine = {
  id: "m",
  name: "m",
  domain: "m",
  kind: "inferred",
  holders: [],
  lifecycle: true,
  states: [{ value: "a" }, { value: "b" }],
  transitions: [
    transition([], ["a"], true),
    transition(["a"], ["b"]),
    transition(["b"], ["a"]),
    transition(["*"], ["b"]),
    transition(["a"], ["b"]),
  ],
  provenance: { source: "inference", confidence: "high" },
};
it("groups parallel writes and lays out cycles and wildcard nodes deterministically", () => {
  const L = layout(machine);
  expect(
    edgesOf(machine).find((e) => e.key === "a→b")?.transitions,
  ).toHaveLength(2);
  expect(L.pos.has("*")).toBe(true);
  expect(layout(machine)).toEqual(L);
  for (const e of L.edges) {
    expect(path(L.pos.get(e.from)!, L.pos.get(e.to)!).d).not.toContain("NaN");
  }
  expect(L.width).toBeGreaterThan(0);
});
it("keeps selections and pane changes immutable and clears stale selections on picking", () => {
  const s = initialState();
  s.state = "a";
  s.edge = "a→b";
  const picked = reducer(s, { type: "pick", name: "other" });
  expect(picked).toMatchObject({
    machine: "other",
    state: null,
    edge: null,
    query: "",
  });
  expect(s.state).toBe("a");
  const collapsed = reducer(picked, { type: "pane", pane: "focus" });
  expect(Object.values(collapsed.panes)).toEqual([false, false, false]);
  expect(reducer(collapsed, { type: "pane", pane: "focus" }).panes).toEqual({
    left: true,
    right: true,
    bottom: true,
  });
});
it("selects source and provenance side from a transition", () => {
  const s = reducer(initialState(), {
    type: "transition",
    machine: "m",
    transition: { ...machine.transitions[0], side: "base" },
    edge: "[*]→a",
  });
  expect(s).toMatchObject({
    machine: "m",
    side: "base",
    file: "a.ts",
    line: 1,
    edge: "[*]→a",
  });
});

it("packs clusters without overlap and routes every grouped edge", () => {
  const cs = packClusters([machine, { ...machine, name: "second" }]);
  expect(cs[1].x).toBeGreaterThanOrEqual(cs[0].x + cs[0].w);
  expect(cs[0].geometry.size).toBe(cs[0].L.edges.length);
  for (const g of cs[0].geometry.values())
    expect([g.x, g.y, g.tw].every(Number.isFinite)).toBe(true);
});
it("walks alternate scenario branches and bounds cyclic paths", () => {
  const m = {
    ...machine,
    transitions: [...machine.transitions, transition(["a"], ["terminal"])],
    states: [...machine.states, { value: "terminal" }],
  };
  const paths = scenarios(m);
  expect(paths.some((p) => p.states.includes("terminal"))).toBe(true);
  expect(paths.length).toBeLessThanOrEqual(17);
  expect(choicesAt(m, "a")).toHaveLength(3);
  expect(firstSteps(m)[0].type).toBe("edge");
});

it("keeps every edge and label inside its card, below the header", () => {
  // A self-loop and a back edge both arc upward, toward the header.
  const loops: Machine = {
    ...machine,
    transitions: [...machine.transitions, transition(["a"], ["a"]), transition(["b"], ["a"])],
  };
  for (const c of packClusters([loops])) {
    for (const g of c.geometry.values()) {
      expect(g.y - 11 + c.oy).toBeGreaterThanOrEqual(60);
      expect(g.x - g.tw / 2 + c.ox).toBeGreaterThanOrEqual(0);
      expect(g.x + g.tw / 2 + c.ox).toBeLessThanOrEqual(c.w);
      const [, y0, , y1, , y2, , y3] = g.c;
      // The curve stays within its control points' hull, which must clear the header.
      expect(Math.min(y0, y1, y2, y3) + c.oy).toBeGreaterThanOrEqual(60 - 12);
      expect(Math.max(y0, y1, y2, y3) + c.oy).toBeLessThanOrEqual(c.h);
    }
  }
});

it("colours a shared edge by what changed on it: all added, all removed, or a mix", async () => {
  const { edgesOf } = await import("./layout");
  const t = (trigger: string, diff: "add" | "rem" | null) =>
    ({ from: ["a"], to: ["b"], initial: false, trigger, diff, provenance: { confidence: "high" } }) as never;
  const m = (ts: unknown[]) => ({ states: [{ value: "a" }, { value: "b" }], transitions: ts }) as never;
  expect(edgesOf(m([t("x", "add"), t("y", "add")]))[0].diff).toBe("add");
  expect(edgesOf(m([t("x", "rem"), t("y", "rem")]))[0].diff).toBe("rem");
  expect(edgesOf(m([t("x", null), t("y", "rem")]))[0].diff).toBe("chg");
  expect(edgesOf(m([t("x", null), t("y", null)]))[0].diff).toBe(null);
});
