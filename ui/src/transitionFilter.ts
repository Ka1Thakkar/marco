import { guardsOf, label } from "./model";
import type { Transition } from "./types";

export type Confidence = "high" | "medium" | "low";
export type Kind = "starts" | "moves";

/** What the inspector's transition list shows; an empty set means "any". */
export interface TransitionFilter {
  text: string;
  confidence: Set<Confidence>;
  kind: Set<Kind>;
  changedOnly: boolean;
}

export const noFilter = (): TransitionFilter => ({
  text: "",
  confidence: new Set(),
  kind: new Set(),
  changedOnly: false,
});

export const isFiltering = (f: TransitionFilter) =>
  f.text.trim() !== "" || f.confidence.size > 0 || f.kind.size > 0 || f.changedOnly;

/** Words a search matches: the trigger, its states, guards, file and code. */
function haystack(t: Transition): string {
  return [label(t), t.trigger, ...t.from, ...t.to, ...guardsOf(t), t.write.file, t.code, t.event ?? ""]
    .join("\n")
    .toLowerCase();
}

export function matches(t: Transition, f: TransitionFilter): boolean {
  if (f.confidence.size > 0 && !f.confidence.has(t.provenance.confidence)) return false;
  if (f.kind.size > 0 && !f.kind.has(t.initial ? "starts" : "moves")) return false;
  if (f.changedOnly && !t.diff && !t.edited && !t.moved) return false;
  const hay = haystack(t);
  // Every word must appear somewhere: `paid stripe` finds a write to paid in a stripe file.
  return f.text
    .toLowerCase()
    .split(/\s+/)
    .filter(Boolean)
    .every((w) => hay.includes(w));
}

/** Toggle one value in a set, returning a new set. */
export function toggle<T>(set: Set<T>, value: T): Set<T> {
  const next = new Set(set);
  if (!next.delete(value)) next.add(value);
  return next;
}
