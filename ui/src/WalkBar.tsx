import type { ReactNode } from "react";
import { Icon } from "./Icon";
import type { LayoutEdge } from "./layout";
import { useStore } from "./store";
import type { Machine, Model } from "./types";
import { choicesAt, firstSteps, type WalkStep } from "./walk";

/** One mark on the scrubber: a labelled stop (a state, a node) or a move between stops. */
export interface Tick {
  label: string;
  stop: boolean;
}

const SPEEDS = [0.5, 1, 2];

/** How long one step shows while playing, at the chosen speed. */
export function stepDelay(speed: number) {
  return 1100 / speed;
}

/**
 * Controls shared by every walk: play or pause, step, a scrubber to drag
 * through the steps, the speed, and a sentence for the current step. Any
 * manual move pauses playback, so a step stays put while you read it.
 */
export function WalkControls({
  ticks,
  i,
  caption,
  seek,
  restart,
  end,
  extra,
}: {
  ticks: Tick[];
  i: number;
  caption: ReactNode;
  seek: (i: number) => void;
  restart: () => void;
  end: () => void;
  extra?: ReactNode;
}) {
  const { s, dispatch } = useStore();
  const last = ticks.length - 1;
  const pause = () => s.playing && dispatch({ type: "patch", value: { playing: false } });
  const go = (to: number) => {
    pause();
    seek(Math.max(0, Math.min(last, to)));
  };
  const play = () => {
    if (!s.playing && i >= last) restart();
    dispatch({ type: "patch", value: { playing: !s.playing } });
  };
  const speed = s.speed ?? 1;
  return (
    <>
      <div className="ctl">
        <button className="btn icon" data-step="-1" onClick={() => go(i - 1)} disabled={i <= 0} title="Previous step" aria-label="Previous step">
          <Icon name="back" />
        </button>
        <button className="btn icon play" data-walk="play" onClick={play} title={s.playing ? "Pause" : "Play"} aria-label={s.playing ? "Pause" : "Play"}>
          <Icon name={s.playing ? "pause" : "play"} />
        </button>
        <button className="btn icon" data-step="1" onClick={() => go(i + 1)} title="Next step" aria-label="Next step">
          <Icon name="next" />
        </button>
        <span className="count" aria-live="polite">
          {i + 1}
          <span>/{ticks.length}</span>
        </span>
        <span className="what">{caption}</span>
        {extra}
        <button
          className="btn speed"
          data-walk="speed"
          onClick={() => dispatch({ type: "patch", value: { speed: SPEEDS[(SPEEDS.indexOf(speed) + 1) % SPEEDS.length] } })}
          title="Playback speed"
        >
          {speed === 0.5 ? "½" : speed}×
        </button>
        <button className="btn icon" data-walk="restart" onClick={() => (pause(), restart())} title="Restart" aria-label="Restart">
          <Icon name="restart" />
        </button>
        <button className="btn icon" data-walk="end" onClick={end} title="End the walk" aria-label="End the walk">
          <Icon name="close" />
        </button>
      </div>
      <div className="scrub" style={{ "--n": Math.max(1, last) } as React.CSSProperties}>
        <input
          type="range"
          min={0}
          max={Math.max(0, last)}
          step={1}
          value={i}
          aria-label="Scrub through the walk"
          aria-valuetext={ticks[i]?.label}
          onChange={(e) => go(Number(e.target.value))}
          style={{ "--at": last > 0 ? i / last : 0 } as React.CSSProperties}
        />
        <div className="stops">
          {ticks.map((t, k) =>
            t.stop ? (
              <button
                key={k}
                className={`stop ${k < i ? "done" : k === i ? "cur" : ""}`}
                style={{ left: `${last > 0 ? (k / last) * 100 : 0}%` }}
                onClick={() => go(k)}
                title={t.label}
              >
                {t.label}
              </button>
            ) : null,
          )}
        </div>
      </div>
    </>
  );
}

function edgeText(edge: LayoutEdge) {
  const by = [...edge.labels].join(", ");
  return edge.from === "[*]" ? `${by || "Created"} → starts in ${edge.to}` : `${by || "A write"} moves ${edge.from} → ${edge.to}`;
}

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
  choose: (edge: LayoutEdge) => void;
  change: (i: number) => void;
}) {
  const { s, dispatch } = useStore();
  if (s.mode === "compare")
    return (
      <div className="walkbar">
        <div className="ctl">
          <button className="btn icon" data-cw="-1" onClick={() => change((s.ci ?? 1) - 1)} title="Previous change" aria-label="Previous change">
            <Icon name="back" />
          </button>
          <button className="btn icon" data-cw="1" onClick={() => change((s.ci ?? -1) + 1)} title="Next change" aria-label="Next change">
            <Icon name="next" />
          </button>
          <span className="count">
            {model.changes.length ? (s.ci ?? 0) + 1 : 0}
            <span>/{model.changes.length}</span>
          </span>
          <span className="what">{model.changes[s.ci ?? 0]?.text ?? "No changes"}</span>
        </div>
      </div>
    );
  const walk = s.walk;
  const current = walk?.steps[walk.i];
  return (
    <div className="walkbar">
      {!walk ? (
        <div className="ctl">
          <button
            className="btn pri"
            data-walk="start"
            onClick={() =>
              s.flow === "scenarios"
                ? dispatch({ type: "patch", value: { leftTab: "scenarios", panes: { ...s.panes, left: true } } })
                : start(firstSteps(machine))
            }
          >
            <Icon name="play" />
            Walk through
          </button>
          <span className="modes" role="group" aria-label="How to walk">
            {(["choices", "scenarios"] as const).map((flow) => (
              <button
                key={flow}
                data-flow={flow}
                className={s.flow === flow ? "on" : ""}
                aria-pressed={s.flow === flow}
                onClick={() => dispatch({ type: "patch", value: { flow, walk: null, playing: false } })}
              >
                {flow === "choices" ? "Pick each move" : "Scenarios"}
              </button>
            ))}
          </span>
          <span className="what hint">
            {s.flow === "choices" ? "Step from the first state, choosing where to go next." : "Play a path from start to end."}
          </span>
        </div>
      ) : (
        <WalkControls
          ticks={walk.steps.map((t) => (t.type === "state" ? { label: t.state, stop: true } : { label: edgeText(t.edge), stop: false }))}
          i={walk.i}
          seek={(i) => step(i - walk.i)}
          restart={() => start(walk.steps)}
          end={() => dispatch({ type: "patch", value: { walk: null, playing: false } })}
          caption={current?.type === "state" ? <>In <b>{current.state}</b></> : current ? <b>{edgeText(current.edge)}</b> : null}
        />
      )}
      {current?.type === "state" && s.flow === "choices" && (
        <div className="choices">
          <span className="lbl">{choicesAt(machine, current.state).length ? "Next:" : `Nothing leaves ${current.state}; the walk ends here.`}</span>
          {choicesAt(machine, current.state).map((e) => (
            <button key={e.key} data-choose={e.key} onClick={() => choose(e)}>
              {[...e.labels].join(", ")} → {e.to}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
