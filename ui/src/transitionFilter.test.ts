import { describe, it, expect } from "vitest";
import { isFiltering, matches, noFilter, toggle } from "./transitionFilter";
import type { Transition } from "./types";

const t = (over: Partial<Transition>): Transition => ({
  id: "t",
  from: ["open"],
  to: ["paid"],
  initial: false,
  kind: "update",
  fromSource: "",
  trigger: "pay",
  write: { file: "shop/stripe.py", line: 3, column: 1 } as Transition["write"],
  code: 'order.status = "paid"',
  provenance: { source: "recognizer", confidence: "high", reason: "" } as Transition["provenance"],
  ...over,
});

describe("inspector transition filter", () => {
  it("shows everything until something is chosen", () => {
    expect(isFiltering(noFilter())).toBe(false);
    expect(matches(t({}), noFilter())).toBe(true);
  });
  it("needs every search word somewhere in the transition", () => {
    const f = { ...noFilter(), text: "PAID stripe" };
    expect(isFiltering(f)).toBe(true);
    expect(matches(t({}), f)).toBe(true);
    expect(matches(t({ write: { file: "shop/cash.py", line: 1, column: 1 } as Transition["write"] }), f)).toBe(false);
    expect(matches(t({ guards: [{ text: "amount > 0", aboutState: true, location: t({}).write }] }), { ...noFilter(), text: "amount" })).toBe(true);
  });
  it("keeps the chosen confidences and kinds", () => {
    const medium = t({ provenance: { ...t({}).provenance, confidence: "medium" } });
    const f = { ...noFilter(), confidence: toggle(noFilter().confidence, "high" as const) };
    expect(matches(t({}), f)).toBe(true);
    expect(matches(medium, f)).toBe(false);
    const starts = { ...noFilter(), kind: new Set(["starts" as const]) };
    expect(matches(t({ initial: true, from: [] }), starts)).toBe(true);
    expect(matches(t({}), starts)).toBe(false);
  });
  it("shows only changes when asked", () => {
    const f = { ...noFilter(), changedOnly: true };
    expect(matches(t({}), f)).toBe(false);
    expect(matches(t({ diff: "add" as Transition["diff"] }), f)).toBe(true);
    expect(matches(t({ edited: true }), f)).toBe(true);
  });
  it("toggles a value off again", () => {
    const once = toggle(new Set<string>(), "high");
    expect(once.has("high")).toBe(true);
    expect(toggle(once, "high").size).toBe(0);
  });
});
