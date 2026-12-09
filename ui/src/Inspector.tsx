import { Icon } from "./Icon";
import { keyHint } from "./shortcuts";
import { useMemo } from "react";
import { layout } from "./layout";
import { guardsOf, label } from "./model";
import { SchemaView } from "./SourcePane";
import { useStore } from "./store";
import type { Machine } from "./types";
export function Inspector({ machine }: { machine: Machine }) {
  const { s, dispatch } = useStore();
  const L=useMemo(()=>layout(machine),[machine]);
  const edge = L.edges.find((e) => e.key === s.edge);
  const ts =
    edge?.transitions ??
    (s.state
      ? machine.transitions.filter((t) => t.to.includes(s.state!))
      : machine.transitions);
  const shape = machine.shapes?.[0],
    selected = s.state ?? edge?.to ?? "*";
  const example = shape?.examples[selected] ?? shape?.examples["*"];
  return (
    <>
      <div className="ptabs">
        <button className="on">Inspector</button>
        <span className="sp" /><button className="x" data-toggle="right" aria-label="Hide right panel" title={"Hide right panel" + keyHint("panes.right", s.kover)} onClick={() => dispatch({ type: "pane", pane: "right" })}><Icon name="close" /></button>
      </div>
      <div className="pbody ins">
        <div className="head">
          <h2>
            {edge ? edge.from + " → " + edge.to : (s.state ?? machine.name)}
          </h2>
          <p>
            {machine.provenance.confidence} confidence:{" "}
            {machine.provenance.reason}
          </p>
        </div>
        <div className="statelist">
          {machine.states.map((v) => (
            <button
              key={v.value}
              onClick={() =>
                dispatch({
                  type: "patch",
                  value: { state: v.value, edge: null },
                })
              }
            >
              {v.value}
            </button>
          ))}
        </div>
        {s.state && (
          <>
            <h4>Leaves to</h4>
            {!L.edges.some((e) => e.from === s.state || e.from === "*") && <div className="none">Nothing leaves this state.</div>}
            {layout(machine)
              .edges.filter((e) => e.from === s.state || e.from === "*")
              .map((e) => (
                <button
                  key={e.key}
                  className="it"
                  onClick={() =>
                    dispatch({
                      type: "transition",
                      machine: machine.name,
                      transition: e.transitions[0],
                      edge: e.key,
                    })
                  }
                >
                  {e.to} via {[...e.labels].join(", ")}
                </button>
              ))}
            <h4>Arrives from</h4>
          </>
        )}
        {ts.map((t, i) => (
          <div key={i} className={"it " + (t.diff ?? "")}>
            <b>{label(t)}</b> {t.initial ? "starts it" : t.from.join(", ")} →{" "}
            {t.to.join(", ")}
            {guardsOf(t).length > 0 && (
              <div className="g">if {guardsOf(t).join("; ")}</div>
            )}
            {t.was && (
              <div className="was">
                {t.edited ? `${t.trigger} was edited; open the diff to see how` : `was ${t.was.from.join(", ")} in ${t.was.trigger}`}
              </div>
            )}
            <div className="meta">
              <button
                className="loc"
                onClick={() =>
                  dispatch({
                    type: "transition",
                    machine: machine.name,
                    transition: t,
                  })
                }
              >
                {t.write.file}:{t.write.line}
              </button>
              <span className={"conf " + t.provenance.confidence}>
                {t.provenance.confidence} confidence
              </span>
              {machine.kind === "inferred" && (
                <button
                  className="loc flowlink"
                  title="Show how this write is reached, from the UI to the state"
                  onClick={() =>
                    dispatch({
                      type: "patch",
                      value: {
                        view: "flow",
                        flowFocus: `fn:${t.write.file}:${t.trigger}`,
                        file: t.write.file,
                        line: t.write.line,
                        side: t.side ?? "head",
                      },
                    })
                  }
                >
                  Show flow
                </button>
              )}
            </div>
            {t.provenance.reason && (
              <div className="why">{t.provenance.reason}</div>
            )}
          </div>
        ))}
        <h4>Shape</h4>
        <SchemaView machine={machine} stateName={edge?.to ?? s.state} />
        <pre className="json">{JSON.stringify(example, null, 2)}</pre>
      </div>
    </>
  );
}
