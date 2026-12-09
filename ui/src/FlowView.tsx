import { forwardRef, useEffect, useImperativeHandle, useMemo } from "react";
import { useCamera } from "./camera";
import type { CanvasAPI } from "./Canvas";
import {
  FLOW_NODE_H,
  LAYER_NAMES,
  flowDiff,
  flowOf,
  flowPath,
  layoutFlow,
  pathThrough,
  subflow,
  type Flow,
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
          onClick={() => dispatch({ type: "patch", value: { view: v } })}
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
  const clearFocus = () => dispatch({ type: "patch", value: { flowFocus: null } });
  const fit = () => fitBox({ x: 0, y: 0, w: L.width, h: L.height + 20 });
  useImperativeHandle(ref, () => ({ zoom, fit }));
  useEffect(fit, [L]);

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
            const on = focus !== null && (e.from === focus || e.to === focus);
            const marker = s.mode === "compare" && e.diff ? e.diff : on ? "on" : "n";
            return (
              <g
                key={e.key}
                className={`fe ${e.kind} ${e.confidence === "low" ? "low" : ""} ${s.mode === "compare" ? (e.diff ?? "") : ""} ${on ? "on" : ""}`}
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
              className={`fn ${node.layer} ${s.flowFocus === node.id ? "sel" : ""} ${s.mode === "compare" ? (node.diff ?? "") : ""}`}
              data-node={node.id}
              onClick={() =>
                dispatch({
                  type: "patch",
                  value: {
                    flowFocus: focus === node.id ? null : node.id,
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
      <div className="zoom">
        {(
          [
            ["1.25", "plus", "Zoom in"],
            ["0.8", "minus", "Zoom out"],
            ["fit", "fit", "Fit the flow"],
          ] as const
        ).map(([action, icon, label]) => (
          <button key={action} title={label} aria-label={label} onClick={() => (action === "fit" ? fit() : zoom(Number(action)))}>
            <Icon name={icon} />
          </button>
        ))}
      </div>
    </div>
  );
});
