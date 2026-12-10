import { invoke } from "./api";
import { machineMarkdown } from "./mermaid";
import { Icon } from "./Icon";
import { keyHint } from "./shortcuts";
import { useMemo, useState } from "react";
import { layout } from "./layout";
import { functionId, guardsOf, label } from "./model";
import { SchemaView } from "./SourcePane";
import { useStore } from "./store";
import type { Machine } from "./types";
import {
  isFiltering,
  matches,
  noFilter,
  toggle,
  type Confidence,
  type Kind,
} from "./transitionFilter";

const CONFIDENCES: Confidence[] = ["high", "medium", "low"];
/** States as small pills; `*` (any state) reads as "any". */
function States({ values }: { values: string[] }) {
  return (
    <>
      {values.map((v) => (
        <span key={v} className={"sp-state" + (v === "*" ? " any" : "")}>
          {v === "*" ? "any" : v}
        </span>
      ))}
    </>
  );
}
const base = (file: string) => file.slice(file.lastIndexOf("/") + 1);
const KINDS: [Kind, string][] = [
  ["starts", "Starts"],
  ["moves", "Moves"],
];
export function Inspector({ machine }: { machine: Machine }) {
  const { s, dispatch } = useStore();
  const [copied, setCopied] = useState("");
  const L=useMemo(()=>layout(machine),[machine]);
  const edge = L.edges.find((e) => e.key === s.edge);
  const ts =
    edge?.transitions ??
    (s.state
      ? machine.transitions.filter((t) => t.to.includes(s.state!))
      : machine.transitions);
  const [chosen, setFilter] = useState(noFilter);
  const comparing = machine.transitions.some((t) => t.diff || t.edited);
  // "Changed" means nothing outside compare mode, even if it was left on.
  const filter = comparing ? chosen : { ...chosen, changedOnly: false };
  const shown = ts.filter((t) => matches(t, filter));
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
        <button onClick={async () => {
          try {
            const source = await invoke<{repository?:string;headCommit?:string;baseCommit?:string}>("source_links", {base:s.dataset?.compare?.baseRef.commit ?? "WORKTREE", head:s.dataset?.compare?.headRef.commit ?? "WORKTREE"});
            await navigator.clipboard.writeText(machineMarkdown(machine, s.dataset?.workspace.root ?? "", source.repository, source.headCommit, source.baseCommit));
            setCopied("Copied");
          } catch(e) { setCopied(`Copy failed: ${String(e)}`); }
        }}>Copy Mermaid with sources</button><span role="status">{copied}</span>
        <div className="head">
          {(edge || s.state) && <div className="kicker">{machine.name}</div>}
          <h2>
            {edge ? (
              <>
                {edge.from === "*" ? "any" : edge.from} <span className="arrow">→</span> {edge.to}
              </>
            ) : (
              (s.state ?? machine.name)
            )}
          </h2>
          <div className="facts">
            <span className={"badge " + machine.provenance.confidence}>
              <i className={"cdot " + machine.provenance.confidence} />
              {machine.provenance.confidence} confidence
            </span>
            <span>{machine.states.length} states</span>
            <span>{machine.transitions.length} transitions</span>
          </div>
          {machine.provenance.reason && (
            <p className="reason">{machine.provenance.reason}</p>
          )}
        </div>
        <h4>States</h4>
        <div className="statelist">
          {machine.states.map((v) => (
            <button
              key={v.value}
              className={s.state === v.value ? "on" : ""}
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
                  className="it leave"
                  onClick={() =>
                    dispatch({
                      type: "transition",
                      machine: machine.name,
                      transition: e.transitions[0],
                      edge: e.key,
                    })
                  }
                >
                  <span className="sp-state">{e.to}</span>
                  <small>via {[...e.labels].join(", ")}</small>
                </button>
              ))}
          </>
        )}
        <h4>
          {s.state ? "Arrives from" : edge ? "On this edge" : "Transitions"}
          <span className="n">{ts.length}</span>
        </h4>
        <div className="tfilter">
          <input
            type="search"
            placeholder="Filter transitions"
            aria-label="Filter transitions by trigger, state, guard, file or code"
            value={filter.text}
            onChange={(e) => setFilter({ ...filter, text: e.target.value })}
          />
          <div className="chips">
            {CONFIDENCES.map((c) => (
              <button
                key={c}
                className={"chip " + c + (filter.confidence.has(c) ? " on" : "")}
                aria-pressed={filter.confidence.has(c)}
                onClick={() => setFilter({ ...filter, confidence: toggle(filter.confidence, c) })}
              >
                <i className={"cdot " + c} />
                {c}
              </button>
            ))}
            <span className="sep" />
            {KINDS.map(([k, name]) => (
              <button
                key={k}
                className={"chip" + (filter.kind.has(k) ? " on" : "")}
                aria-pressed={filter.kind.has(k)}
                onClick={() => setFilter({ ...filter, kind: toggle(filter.kind, k) })}
              >
                {name}
              </button>
            ))}
            {comparing && (
              <button
                className={"chip" + (filter.changedOnly ? " on" : "")}
                aria-pressed={filter.changedOnly}
                onClick={() => setFilter({ ...filter, changedOnly: !filter.changedOnly })}
              >
                Changed
              </button>
            )}
          </div>
          {isFiltering(filter) && (
            <div className="count">
              {shown.length} of {ts.length}
              <button className="clear" onClick={() => setFilter(noFilter())}>
                Clear
              </button>
            </div>
          )}
        </div>
        {isFiltering(filter) && shown.length === 0 && (
          <div className="none">No transitions match.</div>
        )}
        {shown.map((t, i) => (
          <div
            key={i}
            className={
              "it tr " +
              (t.diff ?? "") +
              (s.file === t.write.file &&
              s.line === t.write.line &&
              s.side === (t.side ?? "head")
                ? " on"
                : "")
            }
          >
            <div className="tr-top">
              <span className="trig" title={label(t)}>
                {label(t)}
              </span>
              <span className="tconf">
                <i className={"cdot " + t.provenance.confidence} />
                {t.provenance.confidence}
              </span>
            </div>
            <div className="tr-move">
              {t.initial ? (
                <span className="starts">starts</span>
              ) : (
                <States values={t.from} />
              )}
              <span className="arrow">→</span>
              <States values={t.to} />
            </div>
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
                title={`${t.write.file}:${t.write.line} (${t.provenance.confidence} confidence)`}
                onClick={() =>
                  dispatch({
                    type: "transition",
                    machine: machine.name,
                    transition: t,
                  })
                }
              >
                {base(t.write.file)}:{t.write.line}
              </button>
              {machine.kind === "inferred" && (
                <button
                  className="loc flowlink"
                  title="Show how this write is reached, from the UI to the state"
                  onClick={() =>
                    dispatch({
                      type: "patch",
                      value: {
                        view: "flow",
                        flowFocus: functionId(t),
                        file: t.write.file,
                        line: t.write.line,
                        side: t.side ?? "head",
                      },
                    })
                  }
                >
                  Flow ›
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
