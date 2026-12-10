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
