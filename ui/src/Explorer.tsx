import { Icon } from "./Icon";
import { keyHint } from "./shortcuts";
import { useStore } from "./store";
import type { Machine, Model } from "./types";
import { scenarios, type WalkStep } from "./walk";
export function Explorer({
  model,
  machine,
  pick,
  change,
  walk,
}: {
  model: Model;
  machine: Machine;
  pick: (name: string) => void;
  change: (i: number) => void;
  walk: (t: WalkStep[]) => void;
}) {
  const { s, dispatch } = useStore();
  const files = [
    ...new Set(
      model.machines.flatMap((m) => m.transitions.map((t) => t.write.file)),
    ),
  ].sort();
  return (
    <>
      <div className="ptabs">
        {(["machines", "files", "changes", "scenarios"] as const)
          .filter((t) => s.mode === "compare" || t !== "changes")
          .map((t) => (
            <button
              key={t}
              data-ltab={t}
              className={s.leftTab === t ? "on" : ""}
              onClick={() => dispatch({ type: "patch", value: { leftTab: t } })}
            >
              {t}
            </button>
          ))}
        <span className="sp" /><button className="x" data-toggle="left" aria-label="Hide left panel" title={"Hide left panel" + keyHint("panes.left", s.kover)} onClick={() => dispatch({ type: "pane", pane: "left" })}><Icon name="close" /></button>
      </div>
      <div className="pbody">
        {s.leftTab === "machines"
          ? model.machines.map((m) => (
              <button
                className={"row" + (m.name === machine.name ? " on" : "")}
                key={m.name}
                data-pick={m.name}
                onClick={() => pick(m.name)}
              >
                <span className={"mk " + (s.mode === "compare" ? (m.diff ?? "") : m.lifecycle ? "life" : "")} />
                <span className="n mono">{m.name}</span>
                <small>{m.states.length}</small>
              </button>
            ))
          : s.leftTab === "files"
            ? files.map((f) => (
                <button
                  className="row"
                  data-file={f}
                  key={f}
                  onClick={() =>
                    dispatch({
                      type: "patch",
                      value: {
                        file: f,
                        line: Math.min(
                          ...model.machines.flatMap((m) =>
                            m.transitions
                              .filter((t) => t.write.file === f)
                              .map((t) => t.write.line),
                          ),
                        ),
                        side: "head",
                        panes: { ...s.panes, bottom: true },
                      },
                    })
                  }
                >
                  {f}
                </button>
              ))
            : s.leftTab === "changes"
              ? model.changes.map((c, i) => (
                  <button
                    className="row"
                    data-change={i}
                    key={i}
                    onClick={() => change(i)}
                  >
                    <span className={"mk " + c.kind} />
                    {c.text}
                  </button>
                ))
              : scenarios(machine).map((sc, i) => (
                  <button
                    className="row"
                    data-scenario={i}
                    key={i}
                    onClick={() => walk(sc.steps)}
                  >
                    {sc.title}
                    <span className="two">{sc.states.join(" → ")}</span>
                  </button>
                ))}
      </div>
    </>
  );
}
