import { forwardRef, useEffect, useImperativeHandle, useMemo, useRef, useState } from "react";
import { useCamera } from "./camera";
import { DiffKey, ZoomBar, type CanvasAPI } from "./Canvas";
import {
  FLOW_NODE_H,
  LAYER_NAMES,
  flowDiff,
  flowOf,
  flowPath,
  flowRoutes,
  layoutFlow,
  pathThrough,
  stepText,
  type Flow,
  type FlowRoute,
} from "./flowgraph";
import { Icon } from "./Icon";
import { storage } from "./storage";
import { useStore } from "./store";
import { WalkControls, stepDelay } from "./WalkBar";
import type { Graph, Machine } from "./types";

/** What each kind of arrow means, in the order a flow reads: from where it starts to the state. */
export const ARROWS: readonly (readonly [kind: string, name: string, meaning: string])[] = [
  ["triggers", "Triggers", "A UI event, such as a click or a submit, runs a function."],
  ["requests", "Requests", "Code reaches across a boundary: an HTTP call, a Tauri or IPC command, tRPC, Convex, or a published event."],
  ["serves", "Serves", "An endpoint, event or schedule runs its handler."],
  ["calls", "Calls", "One function calls another."],
  ["writes", "Writes", "A function moves the state."],
  ["reads", "Reads", "A function or component reads the state."],
  ["mirrors", "Mirrors", "Two layers hold the same set of states, such as a server enum and its client copy."],
];

const BOXES: readonly (readonly [layer: string, name: string])[] = [
  ["ui", "UI component"],
  ["endpoint", "Endpoint, event or schedule"],
  ["client", "Function"],
  ["state", "State"],
];

/** The arrow key: a toggle in the crumbs and a panel listing the kinds this flow uses. */
export function FlowKey({ flow }: { flow: Flow }) {
  const [open, setOpen] = useState(() => storage.get("flowkey", false));
  const toggle = () => {
    setOpen(!open);
    storage.set("flowkey", !open);
  };
  const kinds = new Set(flow.edges.map((e) => e.kind));
  const low = flow.edges.some((e) => e.confidence === "low");
  const sample = (cls: string) => (
    <svg className="sample" viewBox="0 0 40 12" aria-hidden="true">
      <g className={`fe ${cls}`}>
        <path d="M 1 6 H 39" />
      </g>
    </svg>
  );
  return (
    <>
      <button className={`crumb keybtn ${open ? "on" : ""}`} aria-pressed={open} onClick={toggle} title="What the arrows mean">
        Key
      </button>
      {open && (
        <div className="flowkey" role="region" aria-label="Arrow key">
          <dl>
            {ARROWS.filter(([kind]) => kinds.has(kind)).map(([kind, name, meaning]) => (
              <div key={kind}>
                <dt>
                  {sample(kind)}
                  {name}
                </dt>
                <dd>{meaning}</dd>
              </div>
            ))}
            {low && (
              <div>
                <dt>
                  {sample("calls low")}
                  Faint
                </dt>
                <dd>Low confidence: marco could not pin the link down, such as a URL it only partly knows.</dd>
              </div>
            )}
            <div>
              <dt>
                {sample("calls on")}
                Dark
              </dt>
              <dd>On the path through the step you picked or are walking.</dd>
            </div>
          </dl>
          <div className="boxes">
            {BOXES.map(([layer, name]) => (
              <span key={layer}>
                <svg className="sample" viewBox="0 0 24 16" aria-hidden="true">
                  <g className={`fn ${layer}`}>
                    <rect x="1" y="1" width="22" height="14" rx="3" />
                  </g>
                </svg>
                {name}
              </span>
            ))}
          </div>
        </div>
      )}
    </>
  );
}

/** Switch the canvas between the machines and the flow into the picked one. */
export function ViewSwitch({ mapOnly = false }: { mapOnly?: boolean }) {
  const { s, dispatch } = useStore();
  return (
    <span className="views" role="group" aria-label="Canvas view">
      {(["states", "flow", "map"] as const).map((v) => (
        <button
          key={v}
          data-view={v}
          className={s.view === v || (mapOnly && v === "map") ? "on" : ""}
          aria-pressed={s.view === v || (mapOnly && v === "map")}
          disabled={mapOnly && v !== "map"}
          title={v === "map" ? "Services and how they call each other" : mapOnly ? "No state machines were found in this folder" : undefined}
          onClick={() => dispatch({ type: "patch", value: { view: v, walk: null, flowWalk: null, playing: false } })}
        >
          {{ states: "States", flow: "Flow", map: "Map" }[v]}
        </button>
      ))}
    </span>
  );
}

/** The flow into a machine, from one graph or, in compare mode, both refs merged. */
export function machineFlow(graph: Graph, machine: Machine, mode: string): Flow {
  const compare = graph.compare;
  if (mode !== "compare" || !compare) return flowOf(graph, machine.domain);
  const head = compare.head === "self" ? graph : compare.head;
  const empty: Flow = { nodes: [], edges: [], truncated: false };
  const b = machine.base ? flowOf(compare.base, machine.base.domain) : empty,
    h = machine.head ? flowOf(head, machine.head.domain) : empty;
  return flowDiff(b, h);
}

/**
 * How state flows into one machine: UI events, client code, endpoints, server
 * handlers and the state itself, one row each. Clicking a node opens its code.
 */
export const FlowView = forwardRef<CanvasAPI, { graph: Graph; machine: Machine }>(function FlowView({ graph, machine }, ref) {
  const { s, dispatch } = useStore();
  const { svg, world, zoom, fitBox, handlers } = useCamera(".fn");
  const all = useMemo(() => machineFlow(graph, machine, s.mode), [graph, machine, s.mode]);
  // A focus (from "Show flow" or a click) lights the paths through it and fades
  // the rest; the layout never changes, so nothing moves under the pointer.
  const flow = all;
  const focus = s.flowFocus && all.nodes.some((n) => n.id === s.flowFocus) ? s.flowFocus : null;
  const lit = useMemo(() => (focus ? pathThrough(all, focus) : null), [all, focus]);
  const L = useMemo(() => layoutFlow(flow), [flow]);
  const focusName = focus ? all.nodes.find((n) => n.id === focus)?.name : null;
  const clearFocus = () => dispatch({ type: "patch", value: { flowFocus: null, flowWalk: null, playing: false } });
  const fit = () => fitBox({ x: 0, y: 0, w: L.width, h: L.height + 20 });
  /** Frame some nodes with a margin; false when none of them is placed. */
  const frame = (ids: Iterable<string>) => {
    const boxes = [...ids].map((id) => L.placed.get(id)).filter((p) => p !== undefined);
    if (!boxes.length) return false;
    const x0 = Math.min(...boxes.map((b) => b.x)),
      y0 = Math.min(...boxes.map((b) => b.y)),
      x1 = Math.max(...boxes.map((b) => b.x + b.w)),
      y1 = Math.max(...boxes.map((b) => b.y + FLOW_NODE_H));
    fitBox({ x: x0 - 60, y: y0 - 50, w: x1 - x0 + 120, h: y1 - y0 + 100 });
    return true;
  };

  // Walks: paths from where the flow starts down to the state.
  const routes = useMemo(() => flowRoutes(flow, focus), [flow, focus]);
  const walk = s.flowWalk && routes[s.flowWalk.route] ? s.flowWalk : null;
  const route = walk ? routes[walk.route] : null;
  const current = route?.steps[walk!.i] ?? null;
  const walked = useMemo(() => {
    const ids = new Set<string>(),
      keys = new Set<string>();
    for (const st of route?.steps.slice(0, walk!.i + 1) ?? []) (st.type === "node" ? ids : keys).add(st.type === "node" ? st.id : st.key);
    return { ids, keys, on: new Set(route?.ids ?? []) };
  }, [route, walk]);
  const goTo = (r: number, i: number) => {
    const steps = routes[r]?.steps;
    if (!steps) return;
    const at = Math.max(0, Math.min(i, steps.length - 1));
    const st = steps[at];
    const item = st.type === "node" ? flow.nodes.find((n) => n.id === st.id) : flow.edges.find((e) => e.key === st.key);
    dispatch({
      type: "patch",
      value: {
        flowWalk: { route: r, i: at },
        ...(at === steps.length - 1 && i >= steps.length - 1 ? { playing: false } : {}),
        ...(item?.location ? { file: item.location.file, line: item.location.line, side: item.diff === "rem" ? "base" : "head" } : {}),
      },
    });
  };
  const startWalk = (r: number) => {
    goTo(r, 0);
    // Frame the whole route, so every step stays in view.
    frame(routes[r].ids);
  };
  const stepBy = (d: 1 | -1) => (walk ? goTo(walk.route, walk.i + d) : routes.length && startWalk(0));
  const latest = useRef({ stepBy, walk, routes, s, startWalk });
  latest.current = { stepBy, walk, routes, s, startWalk };
  useImperativeHandle(ref, () => ({
    zoom,
    fit,
    walk: (action) => {
      const { stepBy, walk, routes, s, startWalk } = latest.current;
      if (action !== "play") return stepBy(action);
      if (!walk && routes.length) startWalk(0);
      dispatch({ type: "patch", value: { playing: !s.playing } });
    },
  }));
  // Arriving with a focus frames its path, readable, rather than the whole flow.
  // In Compare, open on what changed (a followed edit lands on it), else on everything.
  const changed = useMemo(() => (s.mode === "compare" ? flow.nodes.filter((n) => n.diff).map((n) => n.id) : []), [flow, s.mode]);
  useEffect(() => void ((lit && frame(lit)) || frame(changed) || fit()), [L, lit, changed]);
  useEffect(() => {
    if (!s.playing) return;
    const timer = setInterval(() => latest.current.stepBy(1), stepDelay(s.speed));
    return () => clearInterval(timer);
  }, [s.playing, s.speed]);

  const fade = s.mode === "compare" && s.fadeSame;
  const only = flow.nodes.length <= 1;
  return (
    <div className="canvas flowview">
      <div className="crumbs">
        <button className="crumb" onClick={fit}>
          Flow
        </button>
        <span className="sepa">/</span>
        {focusName ? (
          <>
            <button className="crumb" onClick={clearFocus} title="Show the whole flow">
              {machine.name}
            </button>
            <span className="sepa">/</span>
            <span className="crumb cur">{focusName}</span>
            <button className="crumb" onClick={clearFocus} aria-label="Show the whole flow" title="Show the whole flow">
              <Icon name="close" />
            </button>
          </>
        ) : (
          <span className="crumb cur">{machine.name}</span>
        )}
        {flow.truncated && <span className="note">showing the nearest {flow.nodes.length} steps</span>}
        <ViewSwitch />
        <FlowKey flow={flow} />
        <DiffKey />
      </div>
      {only && (
        <div className="empty">
          No code was found that leads to <b>{machine.name}</b> beyond its own writes. Calls, endpoints and UI events show here
          once marco links them.
        </div>
      )}
      <svg ref={svg} className="world" {...handlers}>
        <defs>
          {["n", "on", "add", "rem", "chg"].map((id) => (
            <marker key={id} id={"fa-" + id} viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse">
              <path d="M 0 0 L 10 5 L 0 10 z" fill={`var(--${{ n: "eline", on: "ink", add: "add", rem: "rem", chg: "chg" }[id]})`} />
            </marker>
          ))}
        </defs>
        <g ref={world}>
          {L.rows.map((r) => (
            <g key={r.layer} className="lane">
              <rect x={0} y={r.y - 12} width={L.width} height={r.h + 24} rx={10} />
              <text x={12} y={r.y + FLOW_NODE_H / 2 + 4}>
                {LAYER_NAMES[r.layer]}
              </text>
            </g>
          ))}
          {flow.edges.map((e) => {
            const a = L.placed.get(e.from),
              b = L.placed.get(e.to);
            if (!a || !b) return null;
            const p = flowPath(a, b);
            const onPath = lit !== null && lit.has(e.from) && lit.has(e.to);
            const on = route ? walked.keys.has(e.key) : onPath;
            const off = route
              ? !route.steps.some((st) => st.type === "edge" && st.key === e.key)
              : lit !== null ? !onPath : fade && !e.diff;
            const marker = s.mode === "compare" && e.diff ? e.diff : on ? "on" : "n";
            return (
              <g
                key={e.key}
                className={`fe ${e.kind} ${e.confidence === "low" ? "low" : ""} ${s.mode === "compare" ? (e.diff ?? "") : ""} ${on ? "on" : ""} ${off ? "dim" : ""}`}
              >
                <title>{`${e.kind}${e.label ? ` (${e.label})` : ""}, ${e.confidence} confidence`}</title>
                <path d={p.d} markerEnd={`url(#fa-${marker})`} />
                {e.label && (
                  <text x={p.x} y={p.y} textAnchor="middle">
                    {e.label.length > 22 ? e.label.slice(0, 21) + "…" : e.label}
                  </text>
                )}
              </g>
            );
          })}
          {[...L.placed.values()].map(({ node, x, y, w, text }) => (
            <g
              key={node.id}
              className={`fn ${node.layer} ${s.flowFocus === node.id && !route ? "sel" : ""} ${s.mode === "compare" ? (node.diff ?? "") : ""} ${route ? (current?.type === "node" && current.id === node.id ? "sel" : walked.ids.has(node.id) ? "walked" : walked.on.has(node.id) ? "" : "dim") : lit ? (lit.has(node.id) ? "" : "dim") : fade && !node.diff ? "dim" : ""}`}
              data-node={node.id}
              onClick={() =>
                dispatch({
                  type: "patch",
                  value: {
                    flowFocus: focus === node.id ? null : node.id,
                    flowWalk: null,
                    playing: false,
                    ...(node.location
                      ? { file: node.location.file, line: node.location.line, side: node.diff === "rem" ? "base" : "head" }
                      : {}),
                  },
                })
              }
            >
              <title>{`${node.name}\n${node.kind}${node.location ? `\n${node.location.file}:${node.location.line}` : ""}`}</title>
              <rect x={x} y={y} width={w} height={FLOW_NODE_H} rx={node.layer === "state" ? 15 : 6} />
              <text x={x + w / 2} y={y + 19.5} textAnchor="middle">
                {text}
              </text>
            </g>
          ))}
        </g>
      </svg>
      <ZoomBar zoom={zoom} fits={[["fit", "fit", "Fit the flow", () => fit()]]} />
      {routes.length > 0 && (
        <FlowWalkBar
          flow={flow}
          routes={routes}
          walk={walk}
          start={startWalk}
          go={goTo}
          end={() => dispatch({ type: "patch", value: { flowWalk: null, playing: false } })}
        />
      )}
    </div>
  );
});

/** Pick a route and step along it: each step names what happens and opens its code. */
function FlowWalkBar({
  flow,
  routes,
  walk,
  start,
  go,
  end,
}: {
  flow: Flow;
  routes: FlowRoute[];
  walk: { route: number; i: number } | null;
  start: (route: number) => void;
  go: (route: number, i: number) => void;
  end: () => void;
}) {
  const r = walk?.route ?? 0;
  const route = routes[r];
  const name = (id: string) => flow.nodes.find((n) => n.id === id)?.name ?? id;
  const picker = routes.length > 1 && (
    <select className="routes" aria-label="Path to walk" value={r} onChange={(e) => start(Number(e.target.value))}>
      {routes.map((rt, i) => (
        <option key={i} value={i}>
          {rt.title} · {rt.ids.length} steps
        </option>
      ))}
    </select>
  );
  return (
    <div className="walkbar flowwalk">
      {!walk ? (
        <div className="ctl">
          <button className="btn pri" data-walk="start" onClick={() => start(r)}>
            <Icon name="play" />
            Walk through
          </button>
          {picker}
          <span className="what hint">
            {routes.length === 1 ? "One path leads" : `${routes.length} paths lead`} to the state. Each step opens its code.
          </span>
        </div>
      ) : (
        <WalkControls
          ticks={route.steps.map((st) => (st.type === "node" ? { label: name(st.id), stop: true } : { label: stepText(flow, st), stop: false }))}
          i={walk.i}
          seek={(i) => go(r, i)}
          restart={() => go(r, 0)}
          end={end}
          caption={<b>{stepText(flow, route.steps[walk.i])}</b>}
          extra={picker}
        />
      )}
    </div>
  );
}
