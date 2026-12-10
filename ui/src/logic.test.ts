import type { Graph } from "./types";
import { describe, it, expect } from "vitest";
import { chordValid, chordOf, bindings, IS_MAC } from "./shortcuts";
import { THEMES, contrast, readable, themeProblems } from "./themes";
import { filterRefs } from "./refs";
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
it("gives machines that share a name their file, so each stays pickable", () => {
  const m = (file: string | null) => ({
    id: "machine:ts:Fetch.state",
    name: "Fetch.state",
    transitions: file ? [{ kind: "update", write: { file, line: 1 } }] : [],
  });
  const g = normalize({
    stateMachines: [m("src/A.tsx"), m("src/B.tsx"), m(null), m(null)],
  } as unknown as Graph);
  expect(g.stateMachines.map((x) => x.name)).toEqual([
    "Fetch.state · A",
    "Fetch.state · B",
    "Fetch.state",
    "Fetch.state #2",
  ]);
  expect(new Set(g.stateMachines.map((x) => x.id)).size).toBe(4);
  const single = normalize({ stateMachines: [m("src/A.tsx")] } as unknown as Graph);
  expect(single.stateMachines[0].name).toBe("Fetch.state");
});
