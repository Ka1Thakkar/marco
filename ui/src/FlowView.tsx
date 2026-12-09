import { forwardRef, useEffect, useImperativeHandle, useMemo, useRef } from "react";
import { useCamera } from "./camera";
import { ZoomBar, type CanvasAPI } from "./Canvas";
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
  subflow,
  type Flow,
  type FlowRoute,
} from "./flowgraph";
import { Icon } from "./Icon";
import { useStore } from "./store";
import type { Graph, Machine } from "./types";

/** Switch the canvas between the machines and the flow into the picked one. */
export function ViewSwitch() {
  const { s, dispatch } = useStore();
  return (
    <span className="views" role="group" aria-label="Canvas view">
      {(["states", "flow"] as const).map((v) => (
        <button
          key={v}
          data-view={v}
          className={s.view === v ? "on" : ""}
          aria-pressed={s.view === v}
          onClick={() => dispatch({ type: "patch", value: { view: v, walk: null, flowWalk: null, playing: false } })}
        >
          {v === "states" ? "States" : "Flow"}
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
  // A focus (from "Show flow" or a click) narrows the view to the paths through it.
  const focus = s.flowFocus && all.nodes.some((n) => n.id === s.flowFocus) ? s.flowFocus : null;
  const flow = useMemo(() => (focus ? subflow(all, pathThrough(all, focus)) : all), [all, focus]);
  const L = useMemo(() => layoutFlow(flow), [flow]);
  const focusName = focus ? all.nodes.find((n) => n.id === focus)?.name : null;
  const clearFocus = () => dispatch({ type: "patch", value: { flowFocus: null, flowWalk: null, playing: false } });
  const fit = () => fitBox({ x: 0, y: 0, w: L.width, h: L.height + 20 });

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
    const boxes = routes[r].ids.map((id) => L.placed.get(id)).filter((p) => p !== undefined);
    if (boxes.length) {
      const x0 = Math.min(...boxes.map((b) => b.x)),
        y0 = Math.min(...boxes.map((b) => b.y)),
        x1 = Math.max(...boxes.map((b) => b.x + b.w)),
        y1 = Math.max(...boxes.map((b) => b.y + FLOW_NODE_H));
      fitBox({ x: x0 - 60, y: y0 - 50, w: x1 - x0 + 120, h: y1 - y0 + 100 });
    }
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
  useEffect(fit, [L]);
  useEffect(() => {
    if (!s.playing) return;
    const timer = setInterval(() => latest.current.stepBy(1), 1100);
    return () => clearInterval(timer);
  }, [s.playing]);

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
      </div>
      {only && (
        <div className="empty">
          No code was found that leads to <b>{machine.name}</b> beyond its own writes. Calls, endpoints and UI events show here
          once marco links them.
        </div>
      )}
      <svg ref={svg} className="world" {...handlers}>
        <defs>
          {["n", "on", "add", "rem"].map((id) => (
            <marker key={id} id={"fa-" + id} viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse">
              <path d="M 0 0 L 10 5 L 0 10 z" fill={`var(--${{ n: "eline", on: "acc", add: "add", rem: "rem" }[id]})`} />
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
            const on = route ? walked.keys.has(e.key) : focus !== null && (e.from === focus || e.to === focus);
            const off = route !== null && !(walked.on.has(e.from) && walked.on.has(e.to) && route.steps.some((st) => st.type === "edge" && st.key === e.key));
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
              className={`fn ${node.layer} ${s.flowFocus === node.id && !route ? "sel" : ""} ${s.mode === "compare" ? (node.diff ?? "") : ""} ${route ? (current?.type === "node" && current.id === node.id ? "sel" : walked.ids.has(node.id) ? "walked" : walked.on.has(node.id) ? "" : "dim") : ""}`}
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
          playing={s.playing}
          start={startWalk}
          go={goTo}
          play={() => dispatch({ type: "patch", value: { playing: !s.playing } })}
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
  playing,
  start,
  go,
  play,
  end,
}: {
  flow: Flow;
  routes: FlowRoute[];
  walk: { route: number; i: number } | null;
  playing: boolean;
  start: (route: number) => void;
  go: (route: number, i: number) => void;
  play: () => void;
  end: () => void;
}) {
  const r = walk?.route ?? 0;
  const route = routes[r];
  const name = (id: string) => flow.nodes.find((n) => n.id === id)?.name ?? id;
  return (
    <div className="walkbar flowwalk">
      <div className="ctl">
        {!walk ? (
          <button className="btn pri" data-fwalk="start" onClick={() => start(r)}>
            Walk through
          </button>
        ) : (
          <>
            <button className="btn" data-fstep="-1" onClick={() => go(r, walk.i - 1)} title="Previous" aria-label="Previous">
              <Icon name="back" />
            </button>
            <button className="btn" data-fstep="1" onClick={() => go(r, walk.i + 1)} title="Next" aria-label="Next">
              <Icon name="next" />
            </button>
            <button className="btn" data-fwalk="play" onClick={play}>
              <Icon name={playing ? "pause" : "play"} />
              {playing ? "Pause" : "Play"}
            </button>
            <button className="btn" data-fwalk="end" onClick={end} title="End" aria-label="End">
              <Icon name="close" />
            </button>
          </>
        )}
        <span className="what">
          {walk ? (
            <>
              <span className="n">
                {walk.i + 1}/{route.steps.length}
              </span>
              <b>{stepText(flow, route.steps[walk.i])}</b>
            </>
          ) : (
            `${routes.length === 1 ? "One path" : `${routes.length} paths`} lead${routes.length === 1 ? "s" : ""} to the state`
          )}
        </span>
        {routes.length > 1 && (
          <select
            className="routes"
            aria-label="Path to walk"
            value={r}
            onChange={(e) => start(Number(e.target.value))}
          >
            {routes.map((rt, i) => (
              <option key={i} value={i}>
                {rt.title} ({rt.ids.length} steps)
              </option>
            ))}
          </select>
        )}
      </div>
      {walk && (
        <div className="timeline">
          {route.ids.map((id) => {
            const at = route.steps.findIndex((st) => st.type === "node" && st.id === id);
            return (
              <button key={id} className={`tick ${at < walk.i ? "done" : at === walk.i ? "cur" : ""}`} onClick={() => go(r, at)}>
                <i />
                <span>{name(id)}</span>
              </button>
            );
          })}
        </div>
      )}
    </div>
  );
}
