import type {
  Transition,
  Machine,
  Schema,
  SchemaRow,
  Graph,
  Model,
  Change,
  State,
} from "./types";
/** The graph id of the function that makes a write. Older exports lack `function`. */
const functionId = (t: Transition): string =>
  t.function || `fn:${t.write.file}:${t.trigger}`;
const label = (t: Transition) => {
  if (t.event) return t.event;
  const p = t.trigger.split(" > ");
  // `mutation:setStatus` names an entry; a route's `:id` is a path parameter.
  const e = p.find((x) => /^\w+:/.test(x));
  return e ? e.split(":")[1] : p[p.length - 1];
};
const tkey = (t: Transition) =>
  `${t.initial ? "start" : ""}|${[...t.to].sort().join(",")}|${label(t)}`;
const guardsOf = (t: Transition) => [
  ...(t.guards || []).filter((g) => g.aboutState).map((g) => g.text),
  ...(t.excludesSelfLoop ? ["value must change"] : []),
];
const short = (f: string) => f.split("/").pop();
/** The schema of one state: the oneOf branch for it, or the single shape every state shares. */
function stateSchema(mm: Machine | null | undefined, state: string | null) {
  const sh = mm?.shapes?.[0];
  if (!sh) return null;
  const field = (mm!.holders?.[0] || "").split(".").pop(),
    s = sh.schema;
  if (
    s.oneOf &&
    s.oneOf.every((b) => b.properties?.[field || ""]?.const !== undefined)
  )
    return (
      s.oneOf.find((b) => b.properties![field || ""].const === state) || null
    );
  return s;
}
/** True when each state has its own schema, so diffs are per state. */
const perState = (mm: Machine | null | undefined) => {
  const s = mm?.shapes?.[0]?.schema,
    f = (mm?.holders?.[0] || "").split(".").pop();
  return !!(
    s?.oneOf &&
    s.oneOf.every((b) => b.properties?.[f || ""]?.const !== undefined)
  );
};
function typeText(n: Schema | null | undefined): string {
  if (!n) return "";
  if (n.const !== undefined) return JSON.stringify(n.const);
  if (n.enum) return n.enum.map((v) => JSON.stringify(v)).join(" | ");
  if (n.oneOf)
    return n.oneOf
      .map((b) => {
        const c = Object.entries(b.properties || {}).find(
          ([, v]) => v.const !== undefined,
        );
        return c ? `{ ${c[0]}: ${JSON.stringify(c[1].const)} }` : typeText(b);
      })
      .join(" | ");
  if (n.type === "array")
    return n.items?.type === "object" ? "list" : typeText(n.items) + "[]";
  return n.type || "any";
}
function schemaRows(
  n: Schema | null | undefined,
  path = "",
  req = true,
  out: SchemaRow[] = [],
): SchemaRow[] {
  if (!n) return out;
  if (n.type === "object" && n.properties) {
    if (path) out.push({ path, type: "object", req });
    for (const [k, v] of Object.entries(n.properties))
      schemaRows(
        v,
        path ? path + "." + k : k,
        (n.required || []).includes(k),
        out,
      );
  } else if (
    n.type === "array" &&
    n.items?.type === "object" &&
    n.items.properties
  ) {
    out.push({ path, type: "list", req, enumv: null });
    for (const [k, v] of Object.entries(n.items.properties))
      schemaRows(
        v,
        path + "[]." + k,
        (n.items.required || []).includes(k),
        out,
      );
  } else out.push({ path, type: typeText(n), req, enumv: n.enum || null });
  return out;
}
/** Field by field: unchanged, added, removed, or changed (type or optionality), in head order. */
function schemaDiff(
  bNode: Schema | null | undefined,
  hNode: Schema | null | undefined,
): SchemaRow[] {
  const B = new Map(schemaRows(bNode).map((r) => [r.path, r])),
    H = schemaRows(hNode),
    out: SchemaRow[] = [];
  const hp = new Set(H.map((r) => r.path));
  for (const r of H) {
    const w = B.get(r.path);
    out.push(
      !w
        ? { ...r, diff: "add" }
        : w.type !== r.type || w.req !== r.req
          ? { ...r, diff: "chg", was: w }
          : { ...r, diff: null },
    );
  }
  for (const [p, r] of B)
    if (!hp.has(p)) {
      const parent = p.replace(/(\[\])?\.[^.]+$/, "");
      const at = out.findIndex((x) => x.path === parent);
      const row: SchemaRow = { ...r, diff: "rem" };
      let i = at < 0 ? out.length : at + 1;
      while (i < out.length && out[i].path.startsWith(parent + ".")) i++;
      out.splice(i, 0, row);
    }
  return out;
}

/** The machines to show: in explore mode the dataset's; in compare mode a merge of base and head with diff flags. */
function buildModel(workspace: Graph, mode = "explore"): Model {
  let model: Model;
  const dataset = () => workspace;
  const headGraph = () =>
    workspace.compare!.head === "self" ? workspace : workspace.compare!.head;
  const baseGraph = () => workspace.compare!.base;
  if (mode === "explore" || !workspace.compare) {
    const g = dataset();
    model = {
      graph: g,
      machines: g.stateMachines.map((m) => ({ ...m, diff: null })),
      changes: [],
    };
    return model;
  }
  const head = headGraph(),
    base = baseGraph();
  // Pair each head machine with its base. A name only one machine has on each
  // side pairs by name, which survives file moves; same-named machines pair by
  // the file that declares them. Unpaired base machines keep their own key.
  const origin = (m: Machine) => m.origin ?? m.name;
  const H = new Map<string, Machine>(head.stateMachines.map((m) => [m.name, m]));
  const B = new Map<string, Machine>();
  const paired = new Set<Machine>(),
    done = new Set<Machine>();
  const files = (m: Machine) => new Set(m.transitions.map((t) => t.write.file));
  const pair = (hm: Machine, bm: Machine) => {
    paired.add(bm);
    done.add(hm);
    B.set(hm.name, bm);
  };
  // Passes repeat, so a pair made in one can settle another in the next; a tie
  // is never broken by order and stays unpaired.
  for (let progress = true; progress; ) {
    progress = false;
    for (const hm of head.stateMachines) {
      if (done.has(hm)) continue;
      const n = origin(hm),
        sameB = base.stateMachines.filter((b) => origin(b) === n),
        sameH = head.stateMachines.filter((h) => origin(h) === n);
      if (sameB.length === 1 && sameH.length === 1) {
        if (!paired.has(sameB[0])) {
          pair(hm, sameB[0]);
          progress = true;
        }
        continue;
      }
      if (hm.where === undefined) continue;
      const thereB = sameB.filter((b) => !paired.has(b) && b.where === hm.where),
        thereH = sameH.filter((h) => !done.has(h) && h.where === hm.where);
      if (thereB.length === 1 && thereH.length === 1) {
        pair(hm, thereB[0]);
        progress = true;
        continue;
      }
      // Several declared in one file: the one writing in the most of the same files.
      const mine = files(hm),
        score = (b: Machine) => [...files(b)].filter((f) => mine.has(f)).length,
        ranked = thereB.map((b) => [score(b), b] as const).sort((a, b) => b[0] - a[0]);
      if (ranked.length && ranked[0][0] > 0 && (ranked.length === 1 || ranked[0][0] > ranked[1][0])) {
        pair(hm, ranked[0][1]);
        progress = true;
      }
    }
  }
  for (const bm of base.stateMachines)
    if (!paired.has(bm)) {
      let key = bm.name;
      for (let i = 2; H.has(key) || B.has(key); i++) key = `${bm.name} (base #${i})`;
      B.set(key, bm);
    }
  // Fingerprints of each function's code, to spot a write whose code was edited.
  const hashes = (g: Graph) => new Map((g.nodes ?? []).filter((n) => n.attrs?.hash).map((n) => [n.id, String(n.attrs!.hash)]));
  const hashH = hashes(head),
    hashB = hashes(base);
  const edited = (t: Transition, was: Transition) => {
    const a = hashB.get(functionId(was)),
      b = hashH.get(functionId(t));
    return a !== undefined && b !== undefined && a !== b;
  };
  // Identity survives file moves because it is the machine's name (type or table + field).
  // A renamed machine falls back to an identical set of states.
  const sig = (m: Machine) =>
    m.states
      .map((s) => s.value)
      .sort()
      .join("|");
  const renamed = new Map<string, string>();
  for (const [hn, hm] of H)
    if (!B.has(hn))
      for (const [bn, bm] of B)
        if (
          !H.has(bn) &&
          sig(bm) === sig(hm) &&
          // Same-named machines with files were paired above or left as a tie;
          // matching states would only pick one by order. Fileless ones still pair here.
          !(origin(bm) === origin(hm) && bm.where && hm.where) &&
          ![...renamed.values()].includes(bn)
        ) {
          renamed.set(hn, bn);
          break;
        }
  for (const [hn, bn] of renamed) {
    B.set(hn, B.get(bn)!);
    B.delete(bn);
  }
  const names = [...new Set([...H.keys(), ...B.keys()])];
  const machines: Machine[] = [],
    changes: Change[] = [];
  for (const name of names) {
    const h = H.get(name),
      b = B.get(name),
      m: Machine = { ...structuredClone((h || b)!), name };
    m.base = b || null;
    m.head = h || null;
    m.diff = !b ? "add" : !h ? "rem" : null;
    if (renamed.has(name)) m.renamedFrom = renamed.get(name)!;
    m.side = h ? "head" : "base";
    const hs = new Set((h?.states || []).map((s) => s.value)),
      bs = new Set((b?.states || []).map((s) => s.value));
    m.states = [
      ...(h?.states || []).map((s): State => ({
        ...s,
        diff: b && !bs.has(s.value) ? "add" : null,
      })),
      ...(h
        ? (b?.states || [])
            .filter((s) => !hs.has(s.value))
            .map((s): State => ({ ...s, diff: "rem" }))
        : []),
    ];
    if (!h) m.states.forEach((s) => (s.diff = "rem"));
    if (!b) m.states.forEach((s) => (s.diff = "add"));
    const bt = new Map<string, Transition>(
        (b?.transitions || []).map((t: Transition) => [tkey(t), t]),
      ),
      ht = new Map((h?.transitions || []).map((t: Transition) => [tkey(t), t]));
    m.transitions = [];
    for (const t of h?.transitions || []) {
      const was = bt.get(tkey(t));
      const x: Transition = { ...t, side: "head" };
      if (!b) x.diff = "add";
      else if (!was) x.diff = "add";
      else if (
        [...was.from].sort().join() !== [...t.from].sort().join() ||
        guardsOf(was).join() !== guardsOf(t).join()
      ) {
        x.diff = "chg";
        x.was = was;
      } else if (edited(t, was)) {
        x.diff = "chg";
        x.was = was;
        x.edited = true;
      }
      m.transitions.push(x);
    }
    for (const t of b?.transitions || [])
      if (!ht.has(tkey(t)))
        m.transitions.push({ ...t, side: "base", diff: "rem" });
    // A write that moved: same states before and after, now in other code. One change, not two.
    for (const r of m.transitions.filter((t: Transition) => t.diff === "rem")) {
      const a = m.transitions.find(
        (t: Transition) =>
          t.diff === "add" &&
          !t.was &&
          t.to.join() === r.to.join() &&
          t.from.join() === r.from.join(),
      );
      if (a) {
        a.diff = "chg";
        a.moved = true;
        a.was = r;
        m.transitions.splice(m.transitions.indexOf(r), 1);
      }
    }
    // States that could be reached in base but no longer in head.
    if (h && b) {
      const reach = (mm: Machine) => {
        const r = new Set<string>();
        const ts = mm.transitions.filter(
          (t: Transition) => t.kind !== "produce",
        );
        ts.filter((t: Transition) => t.initial).forEach((t: Transition) =>
          t.to.forEach((v) => r.add(v)),
        );
        let grew = true;
        while (grew) {
          grew = false;
          for (const t of ts)
            if (
              !t.initial &&
              (t.from.includes("*") ? r.size : t.from.some((f) => r.has(f)))
            )
              for (const v of t.to)
                if (v !== "*" && !r.has(v)) {
                  r.add(v);
                  grew = true;
                }
        }
        return r;
      };
      const rb = reach(b),
        rh = reach(h);
      for (const s of m.states)
        if (!s.diff && rb.has(s.value) && !rh.has(s.value))
          s.unreachable = true;
    }
    // Shape fields per state.
    const shapeDiff: (SchemaRow & { state: string })[] = [];
    if (h?.shapes?.[0] && b?.shapes?.[0]) {
      // Per-state schemas compare state by state (only states on both sides: a new state's
      // fields belong to "state added"). A shared schema compares once, as "*".
      const keys =
        perState(h) && perState(b)
          ? h.states.map((s) => s.value).filter((v) => stateSchema(b, v))
          : ["*"];
      for (const k of keys)
        for (const r of schemaDiff(
          stateSchema(b, k === "*" ? null : k) ||
            (k === "*" ? b.shapes[0].schema : null),
          stateSchema(h, k === "*" ? null : k) ||
            (k === "*" ? h.shapes[0].schema : null),
        ))
          if (r.diff)
            shapeDiff.push({
              state: k,
              path: r.path,
              diff: r.diff,
              was: r.was,
              type: r.type,
              req: r.req,
            });
    }
    m.shapeDiff = shapeDiff;
    if (
      !m.diff &&
      (m.states.some((s) => s.diff) ||
        m.transitions.some((t: Transition) => t.diff) ||
        shapeDiff.length)
    )
      m.diff = "chg";
    machines.push(m);
    // The change list, in a readable order.
    if (m.diff === "add")
      changes.push({
        m: name,
        kind: "add",
        text: m.renamedFrom
          ? `Renamed from ${m.renamedFrom}`
          : `New machine with ${m.states.length} states`,
        target: null,
        t:
          drawn(m).find((t: Transition) => t.kind !== "produce") || drawn(m)[0],
      });
    if (m.diff === "rem")
      changes.push({
        m: name,
        kind: "rem",
        text: `Machine removed`,
        target: null,
        t: drawn(m)[0],
      });
    if (m.diff === "chg") {
      for (const s of m.states.filter((s) => s.diff))
        changes.push({
          m: name,
          kind: s.diff!,
          text: `State ${s.value} ${s.diff === "add" ? "added" : "removed"}`,
          target: { state: s.value },
          t: m.transitions.find((t: Transition) => t.to.includes(s.value)),
        });
      for (const s of m.states.filter((s) => s.unreachable))
        changes.push({
          m: name,
          kind: "rem",
          text: `${s.value} can no longer be reached`,
          target: { state: s.value },
          t: m.transitions.find((t: Transition) => t.to.includes(s.value)),
        });
      for (const t of m.transitions.filter((t: Transition) => t.diff))
        changes.push({
          m: name,
          kind: t.diff!,
          text: t.moved
            ? `Write of ${t.to.join(", ")} moved to ${label(t)}`
            : t.edited
              ? `${label(t)} edited; it still moves ${t.initial ? "start" : t.from.join(", ")} → ${t.to.join(", ")}`
            : `${t.initial ? "start" : t.from.map((f) => (f === "*" ? "any" : f)).join(", ")} → ${t.to.join(", ")} (${label(t)}) ${t.diff === "add" ? "added" : t.diff === "rem" ? "removed" : "changed"}`,
          target: { t },
          t,
        });
      const stateField = (m.holders?.[0] || "").split(".").pop();
      const fields = shapeDiff
        .filter((f) => f.path !== stateField)
        .filter(
          (f, i, a) =>
            a.findIndex((x) => x.path === f.path && x.diff === f.diff) === i,
        );
      for (const f of fields)
        changes.push({
          m: name,
          kind: f.diff!,
          text: `Field ${f.path} ${f.diff === "add" ? "added" : f.diff === "rem" ? "removed" : f.was?.type !== f.type ? `now ${f.type}, was ${f.was?.type}` : f.req ? "now required" : "now optional"}${f.state !== "*" && shapeDiff.filter((x) => x.path === f.path && x.diff === f.diff).length === 1 && Object.keys(m.shapes?.[0]?.examples || {}).length > 1 ? ` in ${f.state}` : ""}`,
          target: { field: f.path, state: f.state === "*" ? null : f.state },
          t: null,
          file: m.shapes?.[0]?.location,
          schema: true,
        });
    }
  }
  const rank: Record<string, number> = { chg: 0, add: 1, rem: 2 };
  machines.sort(
    (a, b) =>
      (a.diff ? rank[a.diff] : 9) - (b.diff ? rank[b.diff] : 9) ||
      Number(b.lifecycle) - Number(a.lifecycle),
  );
  model = { graph: head, machines, changes };
  return model;
}

const drawn = (m: Machine) => m.transitions;
function lineDiff(
  a: string[],
  b: string[],
): { t: string; a?: number; b?: number; s: string }[] {
  // Bound the LCS allocation for large sources (the shell accepts files up to 2 MiB).
  // Fall back to a whole-file replacement rather than blocking or exhausting memory.
  if ((a.length + 1) * (b.length + 1) > 4_000_000)
    return [
      ...a.map((s, i) => ({ t: "-", a: i + 1, s })),
      ...b.map((s, i) => ({ t: "+", b: i + 1, s })),
    ];
  const n = a.length,
    m = b.length,
    w = m + 1,
    T = new Uint32Array((n + 1) * w);
  for (let i = n - 1; i >= 0; i--)
    for (let j = m - 1; j >= 0; j--)
      T[i * w + j] =
        a[i] === b[j]
          ? T[(i + 1) * w + j + 1] + 1
          : Math.max(T[(i + 1) * w + j], T[i * w + j + 1]);
  const ops = [];
  let i = 0,
    j = 0;
  while (i < n && j < m) {
    if (a[i] === b[j]) {
      ops.push({ t: " ", a: i + 1, b: j + 1, s: b[j] });
      i++;
      j++;
    } else if (T[(i + 1) * w + j] >= T[i * w + j + 1]) {
      ops.push({ t: "-", a: i + 1, s: a[i] });
      i++;
    } else {
      ops.push({ t: "+", b: j + 1, s: b[j] });
      j++;
    }
  }
  while (i < n) {
    ops.push({ t: "-", a: i + 1, s: a[i] });
    i++;
  }
  while (j < m) {
    ops.push({ t: "+", b: j + 1, s: b[j] });
    j++;
  }
  return ops;
}

export {
  functionId,
  buildModel,
  label,
  guardsOf,
  short,
  perState,
  stateSchema,
  schemaRows,
  schemaDiff,
  typeText,
  lineDiff,
};

/**
 * Prepare a graph from the engine for the page: creations become initial
 * transitions, and machines that share a name (two local types of the same
 * name in different files) get the shortest end of their file's path that
 * tells them apart, so each can be picked and keyed on its own. `origin` and
 * `where` keep the engine's name and the full file for Compare to pair them.
 */
export function normalize(g: Graph): Graph {
  // Identity is the file that declares the machine, which a write coming or
  // going does not change; labels name the file that writes it, since several
  // machines can share a declaring file.
  const where = (m: Machine) => m.shapes?.[0]?.location.file ?? m.transitions[0]?.write.file;
  const shown = (m: Machine) => m.transitions[0]?.write.file ?? where(m);
  const groups = new Map<string, Machine[]>();
  for (const m of g.stateMachines) groups.set(m.name, [...(groups.get(m.name) ?? []), m]);
  const labels = new Map<Machine, string>();
  for (const [name, ms] of groups) {
    if (ms.length < 2) continue;
    const paths = ms.map((m) => (shown(m) ?? "").split("/"));
    // The fewest trailing segments that tell the distinct files apart; machines
    // in the same file (or none) are numbered below.
    const files = [...new Set(paths.map((p) => p.join("/")))].map((f) => f.split("/"));
    const deepest = Math.max(...files.map((p) => p.length));
    let k = 1;
    const tail = (p: string[]) => p.slice(-k).join("/");
    while (k < deepest && new Set(files.map(tail)).size < files.length) k++;
    ms.forEach((m, i) => labels.set(m, tail(paths[i]) ? `${name} · ${tail(paths[i])}` : name));
  }
  // Only machines in the same file with the same name are left alike; number those.
  const taken = new Set<string>();
  return {
    ...g,
    stateMachines: g.stateMachines.map((m) => {
      const first = labels.get(m) ?? m.name;
      let name = first;
      for (let i = 2; taken.has(name); i++) name = `${first} #${i}`;
      taken.add(name);
      return {
        ...m,
        id: name === m.name ? m.id : `${m.id}#${name}`,
        name,
        origin: m.name,
        where: where(m),
        transitions: m.transitions.map((t) =>
          t.kind === "produce" ? { ...t, initial: true, from: [] } : t,
        ),
      };
    }),
  };
}
