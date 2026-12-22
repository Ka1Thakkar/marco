import { Icon } from "./Icon";
import { keyHint } from "./shortcuts";
import { lazy, Suspense, useMemo } from "react";
import { invoke } from "./api";
import { layout } from "./layout";
import {
  lineDiff,
  schemaDiff,
  schemaRows,
  stateSchema,
  perState,
} from "./model";
import { useStore } from "./store";
import type { Machine } from "./types";
const SourceView = lazy(() =>
  import("./SourceView").then((m) => ({ default: m.SourceView })),
);
export function SourcePane({ machine }: { machine?: Machine }) {
  const { s, dispatch } = useStore(),
    g = s.dataset!,
    head =
      s.mode === "compare" && g.compare?.head !== "self" ? g.compare?.head : g,
    base = g.compare?.base;
  const a = base?.sources?.[s.file ?? ""],
    b = head?.sources?.[s.file ?? ""];
  const ops = useMemo(
    () =>
      s.mode === "compare" &&
      s.srcView === "diff" &&
      a !== undefined &&
      b !== undefined &&
      a !== b
        ? lineDiff(a.split("\n"), b.split("\n"))
        : null,
    [a, b, s.mode, s.srcView],
  );
  return (
    <>
      <div className="ptabs">
        {(["code", "schema"] as const).map((tab) => (
          <button
            key={tab}
            data-btab={tab}
            className={s.bottomTab === tab ? "on" : ""}
            onClick={() =>
              dispatch({ type: "patch", value: { bottomTab: tab } })
            }
          >
            {tab}
          </button>
        ))}
        <span className="title">{s.file}</span>
        {s.file && (
          <button
            data-editor
            onClick={() => {
              const path =
                s
                  .dataset!.workspace.root.replace(/\\/g, "/")
                  .replace(/\/$/, "") +
                "/" +
                s.file;
              void invoke("plugin:opener|open_url", {
                url:
                  "vscode://file/" +
                  path
                    .split("/")
                    .map(encodeURIComponent)
                    .join("/")
                    .replace(/^\//, "") +
                  ":" +
                  s.line,
              }).catch((e) =>
                dispatch({
                  type: "patch",
                  value: { busy: "Could not open editor: " + String(e) },
                }),
              );
            }}
          >
            Open in editor
          </button>
        )}

        <span className="sp" />
        {s.mode === "compare" && s.bottomTab === "code" && (
          <span className="seg2 srcview">
            {(["diff", "file"] as const).map((v) => (
              <button
                key={v}
                data-srcview={v}
                className={s.srcView === v ? "on" : ""}
                onClick={() => dispatch({ type: "patch", value: { srcView: v } })}
              >
                {v === "diff" ? "Diff" : "File"}
              </button>
            ))}
          </span>
        )}
        <button className="x" data-toggle="bottom" aria-label="Hide bottom panel" title={"Hide bottom panel" + keyHint("panes.bottom", s.kover)} onClick={() => dispatch({ type: "pane", pane: "bottom" })}><Icon name="close" /></button>
      </div>
      {s.bottomTab === "schema" ? (
        <div className="pbody">
          {machine ? <SchemaView machine={machine} /> : <div className="empty">Shapes belong to state machines, and this folder has none.</div>}
        </div>
      ) : s.file ? (
        <Suspense fallback={<div className="empty">Loading source…</div>}>
          <SourceView
            key={s.file + ":" + s.side}
            file={s.file}
            side={s.side}
            line={
              ops
                ? ops.findIndex((o) =>
                    s.side === "base" ? o.a === s.line : o.b === s.line,
                  ) + 1
                : s.line
            }
            marks={
              ops || s.side === "base"
                ? []
                : (machine?.transitions ?? [])
                    .filter((t) => t.write.file === s.file)
                    .map((t) => t.write.line)
            }
            text={
              ops
                ? ops.map((o) => o.s).join("\n")
                : ((s.side === "base" ? (a ?? b) : (b ?? a)) ?? "")
            }
            onJump={(line) => {
              for (const m of s.dataset!.stateMachines) {
                const t = m.transitions.find(
                  (t) => t.write.file === s.file && t.write.line === line,
                );
                if (t) {
                  dispatch({
                    type: "transition",
                    machine: m.name,
                    transition: t,
                    edge: layout(m).edges.find((e) => e.transitions.includes(t))
                      ?.key,
                  });
                  break;
                }
              }
            }}
            ops={ops}
          />
        </Suspense>
      ) : (
        <div className="empty">
          {machine
            ? "Walk the flow or click a transition, and its code shows here."
            : "Pick a call on the map, and its code shows here."}
        </div>
      )}
    </>
  );
}
export function SchemaView({
  machine,
  stateName,
}: {
  machine: Machine;
  stateName?: string | null;
}) {
  const { s, dispatch } = useStore();
  const selected = stateName ?? s.state;
  if (!selected && perState(machine.head ?? machine))
    return (
      <>
        {machine.states.map((state) => (
          <section key={state.value}>
            <h4>
              <button
                onClick={() =>
                  dispatch({
                    type: "patch",
                    value: { state: state.value, edge: null },
                  })
                }
              >
                {state.value}
              </button>
            </h4>
            <SchemaView machine={machine} stateName={state.value} />
          </section>
        ))}
      </>
    );
  const rows =
    s.mode === "compare"
      ? schemaDiff(
          stateSchema(machine.base, selected),
          stateSchema(machine.head, selected),
        )
      : schemaRows(stateSchema(machine, selected));
  if (!rows.length) return <div className="none">No shape recorded.</div>;
  return (
    <div className="schema">
      {rows.map((r) => (
        <div className={"r " + (r.diff ?? "")} key={r.path}>
          <span className="sg">
            {r.diff ? { add: "+", rem: "−", chg: "~" }[r.diff] : ""}
          </span>
          <span className="p">
            {r.path}
            {r.req ? "" : "?"}
          </span>
          <span className="t">
            {r.enumv && r.was?.enumv ? (
              <>
                {r.enumv.map((v) =>
                  r.was!.enumv!.includes(v) ? (
                    JSON.stringify(v) + " "
                  ) : (
                    <ins key={JSON.stringify(v)}>{JSON.stringify(v)} </ins>
                  ),
                )}
                {r.was.enumv
                  .filter((v) => !r.enumv!.includes(v))
                  .map((v) => (
                    <del key={JSON.stringify(v)}>{JSON.stringify(v)} </del>
                  ))}
              </>
            ) : (
              r.type
            )}
            {r.was && (
              <span className="was">
                {" "}
                was {r.was.type}
                {r.was.req !== r.req
                  ? r.was.req
                    ? ", required"
                    : ", optional"
                  : ""}
              </span>
            )}
          </span>
        </div>
      ))}
    </div>
  );
}
