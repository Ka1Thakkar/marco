import type { Change, Comparison, Graph } from "./types";

/** When edits to the shown folder index it again. Agents edit in bursts and
 * often for minutes, so automatic runs wait for a pause and stay apart;
 * a refresh the user asks for skips all of this. */

/** Edits must pause this long before an automatic run. */
export const QUIET_MS = 1000;
/** Automatic runs start at least this far apart. */
export const MIN_GAP_MS = 5000;
/** Edits that never pause still show up after this long. */
export const MAX_WAIT_MS = 10000;

export interface Pending {
  /** The first and last edit not yet indexed. */
  first: number;
  last: number;
}

/** When the next automatic run may start, in the same clock as the inputs.
 * `lastRun` is when the previous run (automatic or asked for) started. */
export function nextRun(p: Pending, lastRun: number): number {
  const settled = Math.min(p.last + QUIET_MS, p.first + MAX_WAIT_MS);
  return Math.max(settled, lastRun + MIN_GAP_MS);
}

/** Note an edit at `now`. */
export function edited(p: Pending | null, now: number): Pending {
  return { first: p?.first ?? now, last: now };
}

/** Following changes compares with the graph from before the edits. */
const LIVE = "live";

/** The comparison following shows, from `base` (the graph before the edits)
 * to the folder as it is now. */
export function liveComparison(base: Graph, since: Date): Comparison {
  const time = since.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  return {
    base: { ...base, compare: undefined },
    head: "self",
    baseRef: { name: `Before ${time}`, kind: LIVE },
    headRef: { name: "Now", kind: LIVE },
  };
}

/** The comparison following shows, while Compare shows it. */
export function live(s: { mode: string; dataset: Graph | null }): Comparison | null {
  const c = s.dataset?.compare;
  return s.mode === "compare" && c?.baseRef.kind === LIVE ? c : null;
}

/** Changes are the same change across updates when they say the same thing
 * about the same code: editing a transition again is a new change. */
export const changeKey = (c: Change) =>
  JSON.stringify([c.m, c.kind, c.text, c.t ?? null, c.file ?? null]);

/** Whether the shown folder's changes reach the page, from the backend. */
export type WatchStatus = {
  state: "pending" | "watching" | "polling" | "off";
  message?: string;
};

/** A report on a folder's watcher: the `watch` command's reply or a
 * `watch-status` event. `seq` orders reports on the same folder. */
export type WatchReport = WatchStatus & { root: string; seq: number };

/** The report to show for the folder shown now, `root`: a reply can arrive
 * after the event that replaced it, or after the window moved to another
 * folder, and must not take the page back to an old state. */
export const newerWatch = (
  shown: WatchReport | null,
  next: WatchReport,
  root: string | undefined,
) =>
  next.root !== root
    ? shown
    : !shown || shown.root !== root || next.seq >= shown.seq
      ? next
      : shown;

/** What the status line says about watching, if anything; `off` is an error
 * with a Retry and is shown as one. */
export const watchNote = (w: WatchStatus | null) =>
  w?.state === "pending"
    ? "Starting live updates…"
    : w?.state === "polling"
      ? (w.message ?? "Checking for changes on a timer")
      : null;
