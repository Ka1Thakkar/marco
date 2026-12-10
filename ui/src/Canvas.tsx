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
import { edgeLabel, packClusters } from "./layout";
import { useStore } from "./store";
import type { Change, Diff, Machine, Transition } from "./types";
import { label } from "./model";
import type { LayoutEdge } from "./layout";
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
  // One app names nothing; its frames say how big each machine is instead.
  const oneApp = new Set(machines.map((m) => m.app)).size <= 1;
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
  const fade = s.mode === "compare" && s.fadeSame;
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
        <DiffKey />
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
                (s.mode === "compare" && c.m.diff ? " " + c.m.diff : "") +
                (fade && !c.m.diff ? " dim" : "") +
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
                {oneApp
                  ? `${c.m.states.length} states · ${c.m.transitions.length} transitions`
                  : c.m.app}
                {s.mode === "compare" && c.m.diff && <tspan className={c.m.diff}> · {DIFF_WORDS[c.m.diff]}</tspan>}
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
                      className={`ed ${e.low ? "low" : ""} ${fade && !e.diff ? "dim2" : ""} ${focusChange && !(focusChange.t && e.transitions.includes(focusChange.t)) && !(focusChange.target?.state === e.to) ? "dim2" : ""} ${s.mode === "compare" ? (e.diff ?? "") : ""} ${s.edge === e.key && s.machine === c.m.name ? "sel" : s.walk && s.machine === c.m.name && s.walk.steps.slice(0, s.walk.i + 1).some((step) => step.type === "edge" && step.edge.key === e.key) ? "walked" : ""}`}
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
                        {s.mode === "compare" && e.diff ? labelParts(e).map((part, k) => (
                          <tspan key={k} className={part.diff ?? "same"}>{part.text}</tspan>
                        )) : t}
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
                      className={`st ${fade && !c.m.states.find((v) => v.value === id)?.diff && !c.L.edges.some((e) => e.diff && (e.from === id || e.to === id)) ? "dim2" : ""} ${c.m.states.find(v=>v.value===id)?.initial?"ini":""} ${c.m.states.find(v=>v.value===id)?.neverWritten?"nev":""} ${id === "*" ? "any" : ""} ${focusChange?.target?.state && focusChange.target.state !== id ? "dim2" : ""} ${s.mode === "compare" ? (c.m.states.find((v) => v.value === id)?.diff ?? "") : ""} ${s.state === id && s.machine === c.m.name ? "sel" : s.walk && s.machine === c.m.name && s.walk.steps.slice(0, s.walk.i + 1).some((step) => step.type === "state" && step.state === id) ? "walked" : ""}`}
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

export const DIFF_WORDS = { add: "added", rem: "removed", chg: "changed" } as const;

/** An edge's label split by transition, so each name keeps its own change colour, cut at `max` characters like the plain label. */
/** The edge's label as `edgeLabel` writes it, each trigger coloured by its change. */
function labelParts(e: LayoutEdge) {
  const parts: { text: string; diff: Diff }[] = [];
  const seen = new Set<string>();
  for (const t of e.transitions) {
    const text = label(t);
    if (seen.has(text)) continue;
    seen.add(text);
    parts.push({ text: (parts.length ? ", " : "") + text, diff: t.diff ?? null });
  }
  const { text, full } = edgeLabel(e);
  if (text === full) return parts;
  // Shortened: the first trigger as the label shows it, then how many more.
  const first = parts[0],
    more = parts.length - 1;
  return [
    { ...first, text: more ? text.slice(0, text.lastIndexOf(" +")) : text },
    ...(more ? [{ text: ` +${more}`, diff: null }] : []),
  ];
}

/** What the change colours mean, and a switch to fade everything that did not change. */
export function DiffKey() {
  const { s, dispatch } = useStore();
  if (s.mode !== "compare") return null;
  return (
    <span className="diffkey">
      {(["add", "rem", "chg"] as const).map((d) => (
        <span key={d} className={d}>
          <i />
          {DIFF_WORDS[d]}
        </span>
      ))}
      <button
        className={s.fadeSame ? "on" : ""}
        aria-pressed={s.fadeSame}
        data-fade="same"
        onClick={() => dispatch({ type: "patch", value: { fadeSame: !s.fadeSame } })}
        title="Fade everything that did not change"
      >
        Fade unchanged
      </button>
    </span>
  );
}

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
