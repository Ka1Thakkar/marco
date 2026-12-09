import { Icon } from "./Icon";
import {
  forwardRef,
  useEffect,
  useImperativeHandle,
  useMemo,
  type ReactNode,
  type ComponentProps,
} from "react";
import { useCamera } from "./camera";
import { ViewSwitch } from "./FlowView";
import { packClusters } from "./layout";
import { useStore } from "./store";
import type { Change, Machine, Transition } from "./types";
export interface CanvasAPI {
  zoom(factor: number): void;
  fit(machine?: string): void;
  /** Step a walk forward or back, or toggle playing it (flow view only). */
  walk?(action: 1 | -1 | "play"): void;
}
export const Canvas = forwardRef<
  CanvasAPI,
  { machines: Machine[]; children: ReactNode; focusChange?: Change }
>(function Canvas({ machines, children, focusChange }, ref) {
  const { s, dispatch } = useStore();
  const { svg, world, moved, zoom, fitBox, handlers } = useCamera(".st,.ed");
  const clusters = useMemo(() => packClusters(machines), [machines]);
  function fit(name?: string) {
    const cs = name ? clusters.filter((c) => c.m.name === name) : clusters;
    if (!cs.length) return;
    const x = Math.min(...cs.map((c) => c.x)),
      y = Math.min(...cs.map((c) => c.y));
    fitBox({
      x,
      y,
      w: Math.max(...cs.map((c) => c.x + c.w)) - x,
      h: Math.max(...cs.map((c) => c.y + c.h)) - y,
    });
  }
  useImperativeHandle(ref, () => ({ zoom, fit }));
  useEffect(() => {
    fit(s.machine ?? machines.find((m) => m.lifecycle)?.name ?? machines[0]?.name);
  }, [clusters, s.machine]);
  function select(m: Machine, t: Transition, key: string) {
    dispatch({ type: "transition", machine: m.name, transition: t, edge: key });
  }
  return (
    <div className="canvas">
      <div className="crumbs">
        <button className="crumb" onClick={() => fit()}>
          Workspace
        </button>
        <span className="sepa">/</span>
        <button
          className="crumb cur"
          onClick={() =>
            fit(
              s.machine ??
                machines.find((m) => m.lifecycle)?.name ??
                machines[0]?.name,
            )
          }
        >
          {s.machine ??
            machines.find((m) => m.lifecycle)?.name ??
            machines[0]?.name}
        </button>
        <ViewSwitch />
      </div>
      <svg
        ref={svg}
        id="world"
        className="world"
        {...handlers}
      >
        <defs>
          {["n", "on", "add", "rem", "chg"].map((id) => (
            <marker
              key={id}
              id={"ar-" + id}
              viewBox="0 0 10 10"
              refX="9"
              refY="5"
              markerWidth="7"
              markerHeight="7"
              orient="auto-start-reverse"
            >
              <path
                d="M 0 0 L 10 5 L 0 10 z"
                fill={`var(--${{ n: "eline", on: "acc", add: "add", rem: "rem", chg: "chg" }[id]})`}
              />
            </marker>
          ))}
        </defs>
        <g ref={world} transform="translate(30,30) scale(.65)">
          {clusters.map((c) => (
            <g
              key={c.m.name}
              className={
                "cl" +
                ((s.walk || focusChange) && c.m.name !== s.machine
                  ? " dim"
                  : "") +
                (c.m.name ===
                (s.machine ??
                  machines.find((m) => m.lifecycle)?.name ??
                  machines[0]?.name)
                  ? " on"
                  : "")
              }
              transform={`translate(${c.x},${c.y})`}
              onClick={(e) => {
                if (moved.current || (e.target as Element).closest(".st,.ed"))
                  return;
                dispatch({ type: "pick", name: c.m.name });
              }}
              onDoubleClick={() => {
                dispatch({ type: "pick", name: c.m.name });
                fit(c.m.name);
              }}
            >
              <rect className="frame" width={c.w} height={c.h} rx="16" />
              <text className="title" x="22" y="30">
                {c.m.name}
              </text>
              <text className="sub" x="22" y="48">
                {c.m.app} {c.m.diff}
              </text>
              <line className="div" x2={c.w} y1="60" y2="60" />
              <g transform={`translate(${c.ox},${c.oy})`}>
                {c.L.edges.map((e, i) => {
                  const p = c.geometry.get(e.key);
                  if (!p) return null;
                  const text = p.full,
                    t = p.text,
                    tw = p.tw;
                  return (
                    <g
                      key={e.key}
                      className={`ed ${e.low ? "low" : ""} ${focusChange && !(focusChange.t && e.transitions.includes(focusChange.t)) && !(focusChange.target?.state === e.to) ? "dim2" : ""} ${s.mode === "compare" ? (e.diff ?? "") : ""} ${s.edge === e.key && s.machine === c.m.name ? "sel" : s.walk && s.machine === c.m.name && s.walk.steps.slice(0, s.walk.i + 1).some((step) => step.type === "edge" && step.edge.key === e.key) ? "walked" : ""}`}
                      data-edge={e.key}
                      onClick={() => select(c.m, e.transitions.find(t=>t.diff!=="rem")??e.transitions[0], e.key)}
                    >
                      <title>{text}</title>
                      <path
                        className="v"
                        d={p.d}
                        markerEnd={`url(#ar-${s.mode === "compare" && e.diff ? e.diff : "n"})`}
                      />
                      <path
                        d={p.d}
                        stroke="transparent"
                        strokeWidth="12"
                        fill="none"
                      />
                      <rect
                        x={p.x - tw / 2}
                        y={p.y - 11}
                        width={tw}
                        height="15"
                        rx="3"
                      />
                      <text x={p.x} y={p.y} textAnchor="middle">
                        {t}
                      </text>
                    </g>
                  );
                })}
                {[...c.L.pos].map(([id, p]) =>
                  id === "[*]" ? (
                    <circle
                      key={id}
                      className="dotw"
                      cx={p.x + 8}
                      cy={p.y + 17}
                      r="6"
                    />
                  ) : (
                    <g
                      key={id}
                      className={`st ${c.m.states.find(v=>v.value===id)?.initial?"ini":""} ${c.m.states.find(v=>v.value===id)?.neverWritten?"nev":""} ${id === "*" ? "any" : ""} ${focusChange?.target?.state && focusChange.target.state !== id ? "dim2" : ""} ${s.mode === "compare" ? (c.m.states.find((v) => v.value === id)?.diff ?? "") : ""} ${s.state === id && s.machine === c.m.name ? "sel" : s.walk && s.machine === c.m.name && s.walk.steps.slice(0, s.walk.i + 1).some((step) => step.type === "state" && step.state === id) ? "walked" : ""}`}
                      onClick={() => {
                        const t = c.m.transitions.find((t) =>
                          t.to.includes(id),
                        );
                        dispatch({
                          type: "patch",
                          value: {
                            machine: c.m.name,
                            state:
                              s.state === id && s.machine === c.m.name
                                ? null
                                : id,
                            edge: null,
                            walk: s.machine !== c.m.name ? null : s.walk,
                            panes: { ...s.panes, right: true },
                            ...(t
                              ? { file: t.write.file, line: t.write.line, side:t.side??"head" }
                              : {}),
                          },
                        });
                      }}
                    >
                      <rect x={p.x} y={p.y} width={p.w} height={p.h} rx="10" />
                      {c.m.states.find((v) => v.value === id)
                        ?.terminalCandidate && (
                        <rect
                          className="in"
                          x={p.x + 3}
                          y={p.y + 3}
                          width={p.w - 6}
                          height={p.h - 6}
                          rx="7"
                        />
                      )}
                      <text
                        x={p.x + p.w / 2}
                        y={p.y + 21.5}
                        textAnchor="middle"
                      >
                        {id === "*" ? "any state" : id}
                      </text>
                    </g>
                  ),
                )}
              </g>
            </g>
          ))}
        </g>
      </svg>
      <ZoomBar zoom={zoom} fits={[
        ["machine", "target", "Fit this machine", () => fit(s.machine ?? machines.find(m => m.lifecycle)?.name ?? machines[0]?.name)],
        ["fit", "fit", "Fit everything", () => fit()],
      ]}/>
      {children}
    </div>
  );
});

type Fit = readonly [action: string, icon: ComponentProps<typeof Icon>["name"], label: string, run: () => void];

/** Zoom in and out, then each way to fit the view. */
export function ZoomBar({ zoom, fits }: { zoom: (factor: number) => void; fits: Fit[] }) {
  const buttons: Fit[] = [["1.25", "plus", "Zoom in", () => zoom(1.25)], ["0.8", "minus", "Zoom out", () => zoom(0.8)], ...fits];
  return (
    <div className="zoom">
      {buttons.map(([action, icon, label, run]) => (
        <button key={action} data-zoom={action} title={label} aria-label={label} onClick={run}><Icon name={icon} /></button>
      ))}
    </div>
  );
}
