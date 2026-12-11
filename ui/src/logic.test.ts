import type { Graph, Transition } from "./types";
import { describe, it, expect } from "vitest";
import { chordValid, chordOf, bindings, IS_MAC } from "./shortcuts";
import { THEMES, contrast, readable, themeProblems } from "./themes";
import { filterRefs } from "./refs";
import { MAX_WAIT_MS, MIN_GAP_MS, QUIET_MS, changeKey, edited, live, liveComparison, newerWatch, nextRun, watchNote, type WatchReport } from "./autoindex";
import { buildModel, normalize, schemaDiff, lineDiff } from "./model";

describe("shortcut chords", () => {
  it("requires canonical modifiers and rejects reserved/system chords", () => {
    for (const chord of ["Mod+Alt+Shift+K", "Shift+/", "F12", "0"])
      expect(chordValid(chord)).toBe(true);
    for (const chord of [
      "Alt+Mod+K",
      "Mod+Mod+K",
      "Mod+C",
      "Tab",
      "Escape",
      "shift+K",
      "",
    ])
      expect(chordValid(chord)).toBe(false);
  });
  it("uses physical punctuation and ignores lone modifiers", () => {
    expect(chordOf({ key: "?", code: "Slash", shiftKey: true })).toBe(
      "Shift+/",
    );
    expect(chordOf({ key: "Shift" })).toBe(null);
    expect(
      chordOf({ key: "k", code: "KeyK", metaKey: IS_MAC, ctrlKey: !IS_MAC }),
    ).toBe("Mod+K");
  });
  it("resolves overrides first, handles null, ignores invalid overrides", () => {
    const result = bindings({
      "panes.left": "Mod+J",
      "panes.right": null,
      "zoom.in": "Mod+C",
    });
    expect(result["panes.left"]).toBe("Mod+J");
    expect(result["panes.bottom"]).toBe(null);
    expect(result["panes.right"]).toBe(null);
    expect(result["zoom.in"]).toBe("=");
  });
});
describe("themes", () => {
  it("computes WCAG contrast and shades pale accents until readable", () => {
    expect(contrast("#ffffff", "#000000")).toBe(21);
    const c = readable("#ffd84d", ["#ffffff", "#fffdf8"], 4.5);
    expect(c).toBeTruthy();
    expect(contrast(c!, "#ffffff")).toBeGreaterThanOrEqual(4.5);
  });
  it("accepts Marco and rejects incomplete or low contrast imports", () => {
    expect(themeProblems(THEMES[0])).toEqual([]);
    expect(themeProblems({})).toHaveLength(2);
    expect(
      themeProblems({
        ...THEMES[0],
        light: { ...THEMES[0].light, ink: "#ffffff" },
      }).length,
    ).toBeGreaterThan(0);
  });
});
it("filters refs by name or detail, case-insensitively", () => {
  const refs = [
    { id: "1", name: "main", detail: "current branch" },
    { id: "2", name: "origin/feature", detail: "remote" },
  ];
  expect(filterRefs(refs, " REMOTE ")).toEqual([refs[1]]);
  expect(filterRefs(refs, "missing")).toEqual([]);
});
it("models added states and changed guards without mutating inputs", () => {
  const transition = {
    initial: true,
    from: [],
    to: ["draft"],
    trigger: "create",
    write: { file: "a.ts", line: 1 },
    guards: [],
    provenance: { confidence: "high" },
  };
  const base = {
    stateMachines: [
      { name: "book", states: [{ value: "draft" }], transitions: [transition] },
    ],
  };
  const head = {
    stateMachines: [
      {
        name: "book",
        states: [{ value: "draft" }, { value: "done" }],
        transitions: [
          { ...transition, guards: [{ aboutState: true, text: "allowed" }] },
        ],
      },
    ],
  };
  const result = buildModel(
    { ...head, compare: { base, head: "self" } } as unknown as Graph,
    "compare",
  );
  expect(result.machines[0].states[1].diff).toBe("add");
  expect(result.machines[0].transitions[0].diff).toBe("chg");
  expect(result.changes.some((c) => c.text.includes("done"))).toBe(true);
  expect(base.stateMachines[0].states[0]).toEqual({ value: "draft" });
});
it("diffs schema optionality and source lines", () => {
  const rows = schemaDiff(
    { type: "object", properties: { x: { type: "string" } } },
    { type: "object", required: ["x"], properties: { x: { type: "number" } } },
  );
  expect(rows[0]).toMatchObject({
    path: "x",
    diff: "chg",
    req: true,
    was: { type: "string", req: false },
  });
  expect(lineDiff(["a", "b"], ["a", "c"]).map((o) => o.t)).toEqual([
    " ",
    "-",
    "+",
  ]);
});

it("bounds large source diffs and rejects malformed optional theme colors", () => {
  const lines = Array.from({ length: 2100 }, (_, n) => String(n));
  expect(lineDiff(lines, lines)).toHaveLength(4200);
  expect(
    themeProblems({ ...THEMES[0], light: { ...THEMES[0].light, keyword: 42 } })
      .length,
  ).toBeGreaterThan(0);
});
it("marks a write as changed when only the code that makes it was edited", () => {
  const transition = {
    initial: true,
    from: [],
    to: ["draft"],
    trigger: "create",
    write: { file: "a.ts", line: 1 },
    guards: [],
    provenance: { confidence: "high" },
  };
  const graph = (hash: string) => ({
    nodes: [{ id: "fn:a.ts:create", attrs: { hash } }],
    stateMachines: [{ name: "book", states: [{ value: "draft" }], transitions: [transition] }],
  });
  const model = (b: string, h: string) =>
    buildModel({ ...graph(h), compare: { base: graph(b), head: "self" } } as unknown as Graph, "compare");
  const edited = model("1", "2").machines[0].transitions[0];
  expect(edited.diff).toBe("chg");
  expect(edited.edited).toBe(true);
  expect(model("1", "2").changes[0].text).toContain("create edited");
  expect(model("1", "1").machines[0].transitions[0].diff).toBeFalsy();
});
const fetchMachine = (file: string | null, states: string[] = ["idle"]) => ({
  id: "machine:ts:Fetch.state",
  name: "Fetch.state",
  kind: "inferred",
  holders: [],
  states: states.map((value) => ({ value })),
  transitions: file ? [{ kind: "update", from: ["*"], to: [states[0]], trigger: "set", write: { file, line: 1 }, guards: [], provenance: { confidence: "high" } }] : [],
  provenance: { confidence: "high" },
});
it("gives machines that share a name the end of their path, whatever their order", () => {
  const g = normalize({
    stateMachines: [fetchMachine("a/index.ts"), fetchMachine("b/index.ts"), fetchMachine("src/C.tsx"), fetchMachine(null), fetchMachine(null)],
  } as unknown as Graph);
  expect(g.stateMachines.map((x) => x.name)).toEqual([
    "Fetch.state · a/index.ts",
    "Fetch.state · b/index.ts",
    "Fetch.state · src/C.tsx",
    "Fetch.state",
    "Fetch.state #2",
  ]);
  expect(new Set(g.stateMachines.map((x) => x.id)).size).toBe(5);
  const reversed = normalize({ stateMachines: [fetchMachine("b/index.ts"), fetchMachine("a/index.ts")] } as unknown as Graph);
  expect(reversed.stateMachines.map((x) => x.name)).toEqual(["Fetch.state · b/index.ts", "Fetch.state · a/index.ts"]);
  expect(normalize({ stateMachines: [fetchMachine("src/A.tsx")] } as unknown as Graph).stateMachines[0].name).toBe("Fetch.state");
  const same = normalize({ stateMachines: [fetchMachine("deep/dir/x.ts"), fetchMachine("deep/dir/x.ts")] } as unknown as Graph);
  expect(same.stateMachines.map((x) => x.name)).toEqual(["Fetch.state · x.ts", "Fetch.state · x.ts #2"]);
});
it("pairs same-named machines across Compare by the file that declares them", () => {
  const base = normalize({ nodes: [], stateMachines: [fetchMachine("A.ts", ["idle"])] } as unknown as Graph);
  const head = normalize({
    nodes: [],
    stateMachines: [fetchMachine("A.ts", ["idle", "done"]), fetchMachine("B.ts", ["idle"])],
  } as unknown as Graph);
  const model = buildModel(
    { ...head, compare: { base, head: "self", baseRef: { kind: "branch", name: "main" }, headRef: { kind: "worktree", name: "Working tree" } } } as unknown as Graph,
    "compare",
  );
  const byName = new Map(model.machines.map((m) => [m.name, m]));
  expect(byName.get("Fetch.state · A.ts")?.base?.states).toHaveLength(1);
  expect(byName.get("Fetch.state · A.ts")?.states.find((s) => s.value === "done")?.diff).toBe("add");
  expect(byName.get("Fetch.state · B.ts")?.diff).toBe("add");
  expect(model.machines).toHaveLength(2);
});
it("never pairs same-named machines from different files, and pairs fileless ones by their states", () => {
  const cmp = (base: unknown[], head: unknown[]) => {
    const b = normalize({ nodes: [], stateMachines: base } as unknown as Graph),
      h = normalize({ nodes: [], stateMachines: head } as unknown as Graph);
    return buildModel(
      { ...h, compare: { base: b, head: "self", baseRef: { kind: "branch", name: "main" }, headRef: { kind: "worktree", name: "Working tree" } } } as unknown as Graph,
      "compare",
    ).machines;
  };
  const moved = cmp([fetchMachine("A.ts"), fetchMachine("B.ts")], [fetchMachine("A.ts"), fetchMachine("C.ts")]);
  expect(moved.map((m) => m.diff).sort()).toEqual(["add", "rem", null].sort());
  const fileless = cmp([fetchMachine(null, ["a"]), fetchMachine(null, ["b"])], [fetchMachine(null, ["b"]), fetchMachine(null, ["a"])]);
  expect(fileless.every((m) => m.states.every((s) => !s.diff))).toBe(true);
});
it("keeps a machine paired when one of its writes goes away", () => {
  const twoWrites = (files: string[]) => ({
    ...fetchMachine(files[0]),
    shapes: [{ location: { file: "A.ts", line: 1 }, examples: {}, schema: {} }],
    transitions: files.map((file) => ({ kind: "update", from: ["*"], to: ["idle"], trigger: "set", write: { file, line: 1 }, guards: [], provenance: { confidence: "high" } })),
  });
  const other = { ...fetchMachine("z.ts"), shapes: [{ location: { file: "Z.ts", line: 1 }, examples: {}, schema: {} }] };
  const b = normalize({ nodes: [], stateMachines: [twoWrites(["a.ts", "b.ts"]), other] } as unknown as Graph),
    h = normalize({ nodes: [], stateMachines: [twoWrites(["b.ts"]), other] } as unknown as Graph);
  const machines = buildModel(
    { ...h, compare: { base: b, head: "self", baseRef: { kind: "branch", name: "main" }, headRef: { kind: "worktree", name: "Working tree" } } } as unknown as Graph,
    "compare",
  ).machines;
  expect(machines).toHaveLength(2);
  expect(machines.every((m) => m.diff !== "add" && m.diff !== "rem")).toBe(true);
});
it("leaves ties to later passes and pairs a machine that lost its writes", () => {
  const declared = (name: string, files: string[], states = ["idle"]) => ({
    ...fetchMachine(files[0] ?? null, states),
    shapes: [{ location: { file: "Types.ts", line: 1 }, examples: {}, schema: {} }],
    transitions: files.map((file) => ({ kind: "update", from: ["*"], to: [states[0]], trigger: name, write: { file, line: 1 }, guards: [], provenance: { confidence: "high" } })),
  });
  const cmp = (base: unknown[], head: unknown[]) =>
    buildModel(
      {
        ...normalize({ nodes: [], stateMachines: head } as unknown as Graph),
        compare: { base: normalize({ nodes: [], stateMachines: base } as unknown as Graph), head: "self", baseRef: { kind: "branch", name: "main" }, headRef: { kind: "worktree", name: "Working tree" } },
      } as unknown as Graph,
      "compare",
    ).machines;
  const tie = cmp(
    [declared("a", ["shared.ts", "a.ts"]), declared("b", ["shared.ts", "b.ts"])],
    [declared("b", ["shared.ts", "a.ts", "b.ts"]), declared("a", ["shared.ts", "a.ts"])],
  );
  expect(tie).toHaveLength(2);
  expect(tie.find((m) => m.transitions.some((t) => t.trigger === "a"))?.base?.transitions[0].trigger).toBe("a");
  const tied = (order: number[]) => {
    const heads = [declared("x", ["shared.ts"]), declared("y", ["shared.ts"])];
    return cmp([declared("a", ["shared.ts", "a.ts"]), declared("b", ["shared.ts", "b.ts"])], order.map((i) => heads[i]))
      .filter((m) => m.base && m.head)
      .map((m) => m.head!.transitions[0].trigger + "=" + m.base!.transitions[0].trigger);
  };
  expect(tied([0, 1])).toEqual([]);
  expect(tied([1, 0])).toEqual([]);
  const lost = cmp([declared("a", ["a.ts"]), declared("b", ["b.ts"])], [declared("a", [], ["gone"]), declared("b", ["b.ts"])]);
  expect(lost).toHaveLength(2);
  expect(lost.every((m) => m.diff !== "add" && m.diff !== "rem")).toBe(true);
});

describe("automatic reindex", () => {
  it("waits for edits to pause", () => {
    const p = edited(edited(null, 100_000), 100_400);
    expect(p).toEqual({ first: 100_000, last: 100_400 });
    expect(nextRun(p, 0)).toBe(100_400 + QUIET_MS);
  });
  it("keeps automatic runs apart", () => {
    const p = edited(null, 100_000);
    expect(nextRun(p, 99_000)).toBe(99_000 + MIN_GAP_MS);
  });
  it("still runs during edits that never pause", () => {
    let p = edited(null, 100_000);
    for (let t = 100_000; t < 130_000; t += 200) p = edited(p, t);
    expect(nextRun(p, 0)).toBe(100_000 + MAX_WAIT_MS);
  });
});

describe("following changes", () => {
  const g = { compare: { baseRef: { kind: "branch" } } } as unknown as Graph;
  it("compares with the graph before the edits, without its old comparison", () => {
    const c = liveComparison(g, new Date(2026, 0, 1, 9, 5));
    expect(c.base.compare).toBeUndefined();
    expect(c.head).toBe("self");
    expect(live({ mode: "compare", dataset: { ...g, compare: c } })).toBe(c);
  });
  it("is not a Git comparison, nor Explore", () => {
    const c = liveComparison(g, new Date());
    expect(live({ mode: "compare", dataset: g })).toBeNull();
    expect(live({ mode: "explore", dataset: { ...g, compare: c } })).toBeNull();
  });
  it("knows a change it showed before", () => {
    const a = { m: "Order", kind: "add", text: "+ refunded", target: null } as const;
    expect(changeKey(a)).toBe(changeKey({ ...a, target: { state: "refunded" } }));
    expect(changeKey(a)).not.toBe(changeKey({ ...a, m: "Job" }));
    const t = { from: ["delivered"], to: ["returned"] } as unknown as Transition;
    expect(changeKey({ ...a, t })).not.toBe(
      changeKey({ ...a, t: { ...t, guards: ["edited"] } as unknown as Transition }),
    );
  });
});

describe("watch status", () => {
  it("says when live updates are starting or degraded, and nothing once watching", () => {
    expect(watchNote(null)).toBeNull();
    expect(watchNote({ state: "pending" })).toBe("Starting live updates…");
    expect(watchNote({ state: "watching" })).toBeNull();
    expect(watchNote({ state: "polling", message: "Too many folders. Checking every few seconds instead." })).toContain("every few seconds");
  });

  it("keeps the ready event when the watch reply arrives after it", () => {
    const reply: WatchReport = { root: "/a", seq: 1, state: "pending" };
    const event: WatchReport = { root: "/a", seq: 2, state: "watching" };
    const shown = newerWatch(newerWatch(null, event, "/a"), reply, "/a");
    expect(shown).toBe(event);
    expect(watchNote(shown)).toBeNull();
    expect(newerWatch(newerWatch(null, reply, "/a"), event, "/a")).toBe(event);
  });

  it("ignores a late report on the folder the window left", () => {
    const onB: WatchReport = { root: "/b", seq: 5, state: "watching" };
    const lateForA: WatchReport = { root: "/a", seq: 9, state: "polling", message: "slow" };
    expect(newerWatch(onB, lateForA, "/b")).toBe(onB);
    expect(newerWatch(null, lateForA, "/b")).toBeNull();
    // A stale report on another folder never blocks the current one.
    expect(newerWatch(lateForA, { root: "/b", seq: 1, state: "pending" }, "/b")?.root).toBe("/b");
  });
});
