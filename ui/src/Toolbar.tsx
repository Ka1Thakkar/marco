import { invoke } from "./api";
import { PaneIcon, Icon, Mark } from "./Icon";
import { useState } from "react";
import { keyHint } from "./shortcuts";
import { filterRefs, type Ref } from "./refs";
import { useStore, type Project, type ProjectList } from "./store";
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
/** The projects matching `q` by name or path, in the switcher's two sections. */
export function filterProjects(list: ProjectList, q: string) {
  const t = q.trim().toLowerCase(),
    hit = (p: Project) =>
      !t || (p.name + " " + p.path).toLowerCase().includes(t);
  return { open: list.open.filter(hit), recent: list.recent.filter(hit) };
}
export function ProjectMenu({
  list,
  pick,
  forget,
  browse,
  inline = false,
}: {
  list: ProjectList;
  pick: (path: string) => void;
  forget: (path: string) => void;
  browse: () => void;
  /** On the start screen: in the page, not a popover. */
  inline?: boolean;
}) {
  const { s } = useStore(),
    [q, setQ] = useState(""),
    [hi, setHi] = useState(0);
  const { open, recent } = filterProjects(list, q),
    rows = [...open, ...recent].filter((p) => p.exists !== false),
    active = rows[Math.min(hi, rows.length - 1)];
  const [actionError, setActionError] = useState<string | null>(null);
  const newWindow = async (path?: string) => { try { await invoke("new_window", {path}); setActionError(null); } catch(e) { setActionError(String(e)); } };
  const row = (p: Project) => {
    const cur = p.path === list.current,
      missing = p.exists === false;
    return (
      <div
        key={p.path}
        className={"prow" + (p === active ? " hi" : "")}
        onMouseEnter={() => !missing && setHi(rows.indexOf(p))}
      >
        <button
          disabled={missing}
          title={p.path}
          onClick={() => (cur ? null : pick(p.path))}
        >
          <span className="pcheck">{cur ? "✓" : ""}</span>
          <span className="pname">
            <span className={cur ? "cur" : ""}>{p.name}</span>
            <small>{missing ? "Folder not found" : p.path}</small>
          </span>
        </button>
        {!cur && (
          <button
            className="px"
            aria-label={"Remove " + p.name}
            title="Remove from the list"
            onClick={() => forget(p.path)}
          >
            ×
          </button>
        )}
        <button disabled={missing} title="Open in New Window" aria-label={`Open ${p.name} in new window`} onClick={() => void newWindow(p.path)}>↗</button>
      </div>
    );
  };
  return (
    <div className={"menu refmenu projmenu" + (inline ? " inline" : "")}>
      <input
        autoFocus={!inline}
        className="refq"
        placeholder="Search projects"
        value={q}
        onChange={(e) => {
          setQ(e.target.value);
          setHi(0);
        }}
        onKeyDown={(e) => {
          const n = rows.length;
          if (e.key === "ArrowDown" || e.key === "ArrowUp") {
            e.preventDefault();
            if (n) setHi((Math.min(hi, n - 1) + (e.key === "ArrowDown" ? 1 : n - 1)) % n);
          } else if (e.key === "Enter" && active && active.path !== list.current)
            pick(active.path);
        }}
      />
      <div className="reflist">
        {open.length > 0 && (
          <section>
            <h6>Open</h6>
            {open.map(row)}
          </section>
        )}
        {recent.length > 0 && (
          <section>
            <h6>Recent</h6>
            {recent.map(row)}
          </section>
        )}
        {!open.length && !recent.length && (
          <div className="none">
            {q ? "No project matches." : "No recent projects."}
          </div>
        )}
      </div>
      {actionError && <p role="alert">{actionError}</p>}
      <button onClick={() => void newWindow()}>New window</button>
      <button onClick={async () => { const path = await window.__TAURI__?.dialog.open({directory:true,multiple:false,title:"Open in New Window"}); if(path) await newWindow(path); }}>Open folder in new window…</button>
      {!inline && (
        <div className="pfoot">
          <button onClick={browse}>
            Open folder…
            <small>{keyHint("workspace.open", s.kover).trim().slice(1, -1)}</small>
          </button>
        </div>
      )}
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
  projects,
  compare,
  pick,
}: {
  machines: Machine[];
  open: () => void;
  projects: {
    show: () => void;
    reindex: () => void;
    /** False while another load runs; an automatic update can be replaced. */
    canReindex: boolean;
    pick: (path: string) => void;
    forget: (path: string) => void;
  };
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
      <div className="ds">
        <button
          className="ds-btn"
          data-projects
          title={"Switch project" + keyHint("workspace.switch", s.kover)}
          onClick={() =>
            s.menu === "projects"
              ? dispatch({ type: "patch", value: { menu: null } })
              : projects.show()
          }
        >
          {s.dataset?.workspace.name ?? "marco"}
          <span className="caret">▾</span>
        </button>
        <button
          className="ds-re"
          data-reindex
          aria-label="Index again"
          title={"Index again to pick up edits" + keyHint("workspace.reindex", s.kover)}
          disabled={!projects.canReindex}
          onClick={projects.reindex}
        >
          <Icon name="refresh" />
        </button>
        {s.menu === "projects" && s.projects && (
          <ProjectMenu
            list={s.projects}
            pick={projects.pick}
            forget={projects.forget}
            browse={open}
          />
        )}
      </div>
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
          {(s.menu === "base" || s.menu === "head") && (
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
