import { PaneIcon, Icon, Mark } from "./Icon";
import { useState } from "react";
import { keyHint } from "./shortcuts";
import { filterRefs, type Ref } from "./refs";
import { useStore } from "./store";
import type { Machine } from "./types";
export function RefChip({
  side,
  name,
}: {
  side: "base" | "head";
  name: string;
}) {
  const { s, dispatch } = useStore();
  return (
    <button
      className={"ref " + side}
      data-menu={side}
      onClick={() =>
        dispatch({
          type: "patch",
          value: { menu: s.menu === side ? null : side },
        })
      }
    >
      {name}
    </button>
  );
}
export function RefMenu({
  side,
  pick,
}: {
  side: "base" | "head";
  pick: (id: string) => void;
}) {
  const { s } = useStore(),
    [q, setQ] = useState("");
  const groups: [string, Ref[]][] = [
    ...(side === "head"
      ? [
          [
            "Local",
            [
              {
                id: "WORKTREE",
                name: "Working tree",
                detail: "the folder on disk",
              },
            ],
          ] as [string, Ref[]],
        ]
      : []),
    ["Branches", s.refs?.branches ?? []],
    ["Remote branches", s.refs?.remotes ?? []],
    ["Commits", s.refs?.commits ?? []],
  ];
  const filtered = groups.map(
    ([name, refs]) => [name, filterRefs(refs, q)] as const,
  );
  return (
    <div className="menu refmenu">
      <input
        autoFocus
        id="refq"
        className="refq"
        placeholder="Filter branches and commits"
        value={q}
        onChange={(e) => setQ(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Enter") {
            const first = filtered.flatMap((g) => g[1])[0];
            if (first) pick(first.id);
          }
        }}
      />
      <div className="reflist">
        {filtered.map(([name, refs]) =>
          refs.length ? (
            <section key={name}>
              <h6>{name}</h6>
              {refs.map((r) => (
                <button key={r.id} onClick={() => pick(r.id)}>
                  <span
                    className={
                      s.dataset?.compare?.[
                        (side + "Ref") as "baseRef" | "headRef"
                      ].name === r.name
                        ? "cur"
                        : ""
                    }
                  >
                    {r.name}
                  </span>
                  <small>{r.detail}</small>
                </button>
              ))}
            </section>
          ) : null,
        )}
        {!filtered.some((g) => g[1].length) && (
          <div className="none">No branch or commit matches.</div>
        )}
      </div>
    </div>
  );
}
export function Search({
  machines,
  pick,
}: {
  machines: Machine[];
  pick: (name: string) => void;
}) {
  const { s, dispatch } = useStore();
  const results = machines.filter((m) =>
    (m.name + " " + m.states.map((v) => v.value).join(" "))
      .toLowerCase()
      .includes(s.query.toLowerCase()),
  );
  return (
    <div className="search"><Icon name="search" />
      <input
        id="q"
        placeholder="Go to machine or state"
        value={s.query}
        onChange={(e) =>
          dispatch({ type: "patch", value: { query: e.target.value } })
        }
        onKeyDown={(e) => {
          if (e.key === "Enter" && results[0]) pick(results[0].name);
        }}
      />
      {s.query && (
        <div className="results">
          {results.map((m) => (
            <button key={m.name} onClick={() => pick(m.name)}>
              {m.name}
              <small>{m.states.length} states</small>
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
export function Toolbar({
  machines,
  open,
  compare,
  pick,
}: {
  machines: Machine[];
  open: () => void;
  compare: (base?: string, head?: string) => void;
  pick: (name: string) => void;
}) {
  const { s, dispatch } = useStore();
  const c = s.dataset?.compare;
  return (
    <header className="top" data-tauri-drag-region>
      <span className="logo">
        <Mark />
        marco
      </span>
      <button className="ds-btn" data-openws onClick={open}>
        {s.dataset?.workspace.name ?? "marco"}
      </button>
      <div className="seg">
        {(["explore", "compare"] as const).map((mode) => (
          <button
            key={mode}
            data-mode={mode}
            className={s.mode === mode ? "on" : ""}
            disabled={mode === "compare" && !s.refs}
            onClick={() =>
              mode === "compare"
                ? compare()
                : dispatch({
                    type: "patch",
                    value: {
                      mode,
                      state: null,
                      edge: null,
                      walk: null,
                      playing: false,
                      ci: null,
                    },
                  })
            }
          >
            {mode === "explore" ? "Explore" : "Compare"}
          </button>
        ))}
      </div>
      {s.mode === "compare" && c && (
        <div className="refs">
          <RefChip side="base" name={c.baseRef.name} />
          <span>→</span>
          <RefChip side="head" name={c.headRef.name} />
          {s.menu && (
            <RefMenu
              key={s.menu}
              side={s.menu}
              pick={(id) =>
                compare(
                  s.menu === "base" ? id : (c.baseRef.id ?? c.baseRef.name),
                  s.menu === "head"
                    ? id
                    : (c.headRef.id ??
                        (c.headRef.kind === "worktree"
                          ? "WORKTREE"
                          : c.headRef.name)),
                )
              }
            />
          )}
        </div>
      )}
      <Search machines={machines} pick={pick} />
      <span className="sp" data-tauri-drag-region />
      <div className="toggles">
        {(["left", "bottom", "right"] as const).map((p) => (
          <button
            key={p}
            data-toggle={p}
            aria-label={"Toggle " + p}
            title={"Toggle " + p + keyHint("panes." + p, s.kover)}
            className={s.panes[p] ? "on" : ""}
            onClick={() => dispatch({ type: "pane", pane: p })}
          >
            <PaneIcon pane={p} />
          </button>
        ))}
        <button
          data-settings
          aria-label="Settings"
          title={"Settings" + keyHint("settings.toggle", s.kover)}
          onClick={() =>
            dispatch({ type: "patch", value: { settings: !s.settings } })
          }
        >
          <Icon name="gear" />
        </button>

      </div>
    </header>
  );
}
