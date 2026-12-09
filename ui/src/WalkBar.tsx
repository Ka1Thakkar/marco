import { Icon } from "./Icon";
import { useStore } from "./store";
import type { Machine, Model } from "./types";
import { choicesAt, firstSteps, type WalkStep } from "./walk";
export function WalkBar({
  machine,
  model,
  start,
  step,
  change,
  choose,
}: {
  machine: Machine;
  model: Model;
  start: (steps: WalkStep[]) => void;
  step: (delta: number) => void;
  choose: (edge: import("./layout").LayoutEdge) => void;
  change: (i: number) => void;
}) {
  const { s, dispatch } = useStore();
  return (
    <div className="walkbar">
      <div className="ctl">
        {s.mode === "compare" ? (
          <>
            <button data-cw="-1" onClick={() => change((s.ci ?? 1) - 1)} title="Previous" aria-label="Previous">
              <Icon name="back" />
            </button>
            <span>{model.changes[s.ci ?? 0]?.text ?? "No changes"}</span>
            <button data-cw="1" onClick={() => change((s.ci ?? -1) + 1)} title="Next change" aria-label="Next change">
              <Icon name="next" />
            </button>
          </>
        ) : (
          <>
            <button
              data-walk="start"
              onClick={() =>
                s.flow === "scenarios"
                  ? dispatch({
                      type: "patch",
                      value: {
                        leftTab: "scenarios",
                        panes: { ...s.panes, left: true },
                      },
                    })
                  : start(firstSteps(machine))
              }
            >
              Walk through
            </button>
            {["choices", "scenarios"].map((flow) => (
              <button
                key={flow}
                data-flow={flow}
                onClick={() =>
                  dispatch({
                    type: "patch",
                    value: { flow, walk: null, playing: false },
                  })
                }
              >
                {flow}
              </button>
            ))}
            {s.walk && (
              <>
                <button data-step="-1" onClick={() => step(-1)} title="Previous" aria-label="Previous">
                  <Icon name="back" />
                </button>
                <button data-step="1" onClick={() => step(1)} title="Next" aria-label="Next">
                  <Icon name="next" />
                </button>
                <button
                  data-walk="play"
                  onClick={() =>
                    dispatch({ type: "patch", value: { playing: !s.playing } })
                  }
                >
                  <Icon name={s.playing ? "pause" : "play"} />{s.playing ? "Pause" : "Play"}
                </button>
                <button
                  data-walk="restart"
                  onClick={() => start(s.walk!.steps)}
                 title="Restart" aria-label="Restart">
                  <Icon name="restart" />
                </button>
                <button
                  data-walk="end"
                  onClick={() =>
                    dispatch({
                      type: "patch",
                      value: { walk: null, playing: false },
                    })
                  }
                 title="End" aria-label="End">
                  <Icon name="close" />
                </button>
              </>
            )}
          </>
        )}
      </div>
      {s.walk?.steps[s.walk.i]?.type === "state" && s.flow === "choices" && (
        <div className="choices">
          {choicesAt(
            machine,
            (s.walk.steps[s.walk.i] as { type: "state"; state: string }).state,
          ).map((e) => (
            <button key={e.key} data-choose={e.key} onClick={() => choose(e)}>
              {[...e.labels].join(", ")} → {e.to}
            </button>
          ))}
        </div>
      )}
      {s.walk && (
        <div className="timeline">
          {s.walk.steps.map((t, i) => (
            <button key={i} onClick={() => step(i - s.walk!.i)}>
              {t.type === "state" ? t.state : t.edge.to}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
