import { useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "./api";
import { useAppearance } from "./appearance";
import {
  changeKey,
  edited,
  live,
  liveComparison,
  newerWatch,
  nextRun,
  watchNote,
  type Pending,
  type WatchReport,
} from "./autoindex";
import { Canvas, type CanvasAPI } from "./Canvas";
import { Explorer } from "./Explorer";
import { FlowView } from "./FlowView";
import { Inspector } from "./Inspector";
import { ShortcutSheet, useKeyboard } from "./keyboard";
import { layout } from "./layout";
import { buildModel, normalize } from "./model";
import { Handle, Pane } from "./Pane";
import { BootScreen, BusyToast, ErrorScreen } from "./Screens";
import { SHORTCUTS } from "./shortcuts";
import { SourcePane } from "./SourcePane";
import { MapInspector, SystemMapView } from "./MapView";
import { storage } from "./storage";
import { useStore, type AppState, type PaneName } from "./store";
import { ProjectMenu, Toolbar } from "./Toolbar";
import type { Change, Comparison, Graph } from "./types";
import {
  choicesAt,
  edgeSteps,
  firstSteps,
  scenarios,
  type WalkStep,
} from "./walk";
import { WalkBar, stepDelay } from "./WalkBar";
export function App() {
  const { s, dispatch } = useStore(),
    canvas = useRef<CanvasAPI>(null),
    /** Counts folder loads; only the latest one may show its result. */
    loads = useRef(0),
    lastAttempt = useRef<{command:string;args?:Record<string,unknown>;refresh:boolean} | null>(null),
    patch = (value: Partial<AppState>) => dispatch({ type: "patch", value });
  useAppearance();
  const [restore, setRestore] = useState(false);
  const [watchError, setWatchError] = useState<string | null>(null);
  const [watchStatus, setWatchStatus] = useState<WatchReport | null>(null);
  const showWatch = (w: WatchReport) => {
    const root = latest.current.root;
    if (w.root !== root) return;
    setWatchStatus((shown) => newerWatch(shown, w, root));
    setWatchError(w.state === "off" ? (w.message ?? "Live updates are off") : null);
  };
  const [lastRefresh, setLastRefresh] = useState<number | null>(null);
  useEffect(() => {
    void invoke<boolean>("restoration").then(setRestore).catch(() => {});
    const off = window.__TAURI__?.event?.listen("projects-changed", () => { void refreshProjects(); });
    return () => { void off?.then(f => f()); };
  }, []);

  const model = useMemo(
    () => (s.dataset ? buildModel(s.dataset, s.mode) : null),
    [s.dataset, s.mode],
  );
  const machine =
    model?.machines.find((m) => m.name === s.machine) ??
    model?.machines.find((m) => m.lifecycle) ??
    model?.machines[0];
  // A folder with services but no state machines still has a system map.
  const services = !!s.dataset?.nodes.some((n) => n.kind === "service");
  const view = machine ? s.view : "map";
  /** Show a folder's dataset; the graph when it is now shown. `refresh` keeps
   * the view, for the folder already shown. */
  async function load(
    command: string,
    args?: Record<string, unknown>,
    refresh = false,
  ): Promise<Graph | null> {
    const n = ++loads.current;
    lastAttempt.current = {command,args,refresh};
    patch({ busy: refresh ? "Updating…" : "Indexing…", error: null });
    try {
      const graph = normalize(await invoke<Graph>(command, args));
      if (n !== loads.current) return null;
      dispatch({ type: refresh ? "refresh" : "workspace", graph });
      setLastRefresh(graph.indexedAt ?? Date.now());
      const refs = await invoke<AppState["refs"]>("refs").catch(() => null);
      if (n === loads.current) patch({ refs });
      void refreshProjects();
      return n === loads.current ? graph : null;
    } catch (e) {
      if (n === loads.current) patch({ error: String(e), busy: null });
      return null;
    }
  }
  async function open() {
    try {
      const path = await window.__TAURI__?.dialog.open({
        directory: true,
        multiple: false,
        title: "Open a folder to index",
      });
      patch({ menu: null });
      if (path) await load("open_workspace", { path, reindex: true });
    } catch (e) {
      patch({ error: String(e) });
    }
  }
  async function refreshProjects() {
    const projects = await invoke<AppState["projects"]>("projects").catch(
      () => null,
    );
    if (projects) patch({ projects });
  }
  async function showProjects() {
    try {
      const projects = await invoke<AppState["projects"]>("projects");
      patch({ projects, menu: "projects", settings: false });
    } catch (e) {
      patch({ error: String(e) });
    }
  }
  /** Index the shown folder again, keeping the view: the picked machine and
   * selection, and Compare's sides. One the user asks for comes first: it
   * cancels a waiting automatic run and replaces one in progress. */
  async function reindex(auto = false) {
    // The shown dataset's own folder: the project list can lag a switch.
    const path = s.dataset?.workspace.root,
      c = s.mode === "compare" ? s.dataset?.compare : undefined,
      kind = auto ? "auto" : "user";
    if (!path || (s.busy && (auto || running.current !== "auto"))) return;
    if (!auto) cancelAuto();
    lastRun.current = Date.now();
    running.current = kind;
    // What following compares with: the graph before the first edit it saw.
    const before = live(s) ?? (s.dataset && liveComparison(s.dataset, new Date())),
      shown = live(s) ? (model?.changes ?? []) : [];
    try {
      const graph = await load("open_workspace", { path, reindex: !auto }, true);
      if (!graph) return;
      if (c?.baseRef.id && c.headRef.id) await compare(c.baseRef.id, c.headRef.id);
      else if (auto && s.follow && before) follow(graph, before, shown);
    } finally {
      if (running.current === kind) {
        running.current = null;
        schedule();
      }
    }
  }
  /** Compare the new graph with the one before the edits; when a state machine
   * changed, show the comparison and go to the newest change. */
  function follow(graph: Graph, comparison: Comparison, shown: Change[]) {
    const changes = buildModel({ ...graph, compare: comparison }, "compare").changes,
      seen = new Set(shown.map(changeKey)),
      i = changes.findIndex((c) => !seen.has(changeKey(c)));
    if (i < 0) return;
    dispatch({ type: "compare", comparison });
    following.current = i;
  }
  // Go to the change once Compare shows the new comparison.
  const following = useRef<number | null>(null);
  useEffect(() => {
    if (following.current === null || s.mode !== "compare") return;
    const i = following.current;
    following.current = null;
    change(i);
  }, [model]);
  // Edits to the shown folder index it again, on the schedule in autoindex.ts.
  // An edit during another index waits for it to finish.
  const running = useRef<"auto" | "user" | null>(null),
    pending = useRef<Pending | null>(null),
    lastRun = useRef(0),
    timer = useRef<number | undefined>(undefined),
    latest = useRef({ reindex, busy: s.busy, root: s.dataset?.workspace.root });
  latest.current = { reindex, busy: s.busy, root: s.dataset?.workspace.root };
  function cancelAuto() {
    window.clearTimeout(timer.current);
    pending.current = null;
  }
  function schedule() {
    window.clearTimeout(timer.current);
    const p = pending.current;
    if (!p) return;
    timer.current = window.setTimeout(
      () => {
        // A busy app, or a reindex still running Compare, schedules again when done.
        if (latest.current.busy || running.current) return;
        pending.current = null;
        void latest.current.reindex(true);
      },
      Math.max(0, nextRun(p, lastRun.current) - Date.now()),
    );
  }
  const root = s.dataset?.workspace.root;
  useEffect(() => {
    cancelAuto();
    setWatchError(null);
    setWatchStatus(null);
    if (root) void invoke<WatchReport>("watch", { path: root }).then(showWatch).catch(e => setWatchError(String(e)));
  }, [root]);
  useEffect(() => {
    // Large folders take a while to watch; the backend reports when it is ready.
    const off = window.__TAURI__?.event?.listen<WatchReport>(
      "watch-status",
      (e) => {
        if (e.payload.root === latest.current.root) showWatch(e.payload);
      },
    );
    return () => void off?.then((f) => f());
  }, []);
  useEffect(() => {
    const off = window.__TAURI__?.event?.listen<string>(
      "workspace-changed",
      (e) => {
        if (e.payload !== latest.current.root) return;
        pending.current = edited(pending.current, Date.now());
        schedule();
      },
    );
    return () => {
      window.clearTimeout(timer.current);
      void off?.then((f) => f());
    };
  }, []);
  useEffect(() => {
    if (!s.busy) schedule();
  }, [s.busy]);
  async function switchTo(path: string) {
    patch({ menu: null });
    await load("open_workspace", { path });
  }
  async function forget(path: string) {
    try {
      await invoke("forget_project", { path });
      patch({ projects: await invoke<AppState["projects"]>("projects") });
    } catch (e) {
      patch({ error: String(e) });
    }
  }
  async function compare(
    base = s.refs?.defaultBase ?? "HEAD",
    head = "WORKTREE",
  ) {
    // A folder load started meanwhile makes this comparison stale.
    const n = loads.current;
    patch({ busy: `Indexing ${base} and ${head}…`, menu: null });
    try {
      const c = await invoke<Comparison>("compare", { base, head });
      if (n !== loads.current) return;
      dispatch({
        type: "compare",
        comparison: {
          ...c,
          base: normalize(c.base),
          head: c.head === "self" ? "self" : normalize(c.head),
          baseRef: { ...c.baseRef, id: base },
          headRef: { ...c.headRef, id: head },
        },
      });
    } catch (e) {
      if (n === loads.current) patch({ busy: null, error: String(e) });
    }
  }
  async function save(next: Record<string, string | null>) {
    const o = Object.fromEntries(
      Object.entries(next).filter(
        ([id, value]) => SHORTCUTS.find((k) => k.id === id)?.keys !== value,
      ),
    );
    try {
      await invoke("save_shortcuts", { overrides: o });
      patch({ kover: o, rec: null, conflict: null, kprob: null });
    } catch (e) {
      patch({
        rec: null,
        conflict: null,
        kprob: "Could not save shortcuts: " + String(e),
      });
    }
  }
  function pick(name: string) {
    dispatch({ type: "pick", name });
    canvas.current?.fit(name);
  }
  function applyStep(steps: WalkStep[], i: number) {
    if (!machine || !steps[i]) return;
    const current = steps[i];
    patch({ walk: { steps, i } });
    if (current.type === "state") patch({ state: current.state, edge: null });
    else {
      const t =
        current.edge.transitions.find((t) => t.diff !== "rem") ??
        current.edge.transitions[0];
      dispatch({
        type: "transition",
        machine: machine.name,
        transition: t,
        edge: current.edge.key,
      });
    }
  }
  function start(steps: WalkStep[]) {
    if (!steps.length) return;
    patch({ playing: false, ci: null });
    applyStep(steps, 0);
    canvas.current?.fit(machine?.name);
  }
  function step(d: number) {
    if (!s.walk || !machine) return;
    let steps = s.walk.steps;
    let i = Math.max(0, s.walk.i + d);
    if (i >= steps.length) {
      const current = steps.at(-1)!;
      if (s.flow === "scenarios" || current.type !== "state") {
        patch({ playing: false });
        return;
      }
      const choices = choicesAt(machine, current.state);
      if (choices.length !== 1) {
        patch({ playing: false });
        return;
      }
      steps = [...steps, ...edgeSteps(choices[0])];
    }
    i = Math.min(i, steps.length - 1);
    applyStep(steps, i);
  }
  function change(index: number) {
    if (!model?.changes.length) return;
    const i = (index + model.changes.length) % model.changes.length,
      c = model.changes[i];
    patch({
      ci: i,
      machine: c.m,
      state: c.target?.state ?? null,
      edge: null,
      bottomTab: c.schema ? "schema" : "code",
      ...(c.file ? { file: c.file.file, line: c.file.line } : {}),
    });
    if (c.t) {
      const m = model.machines.find((m) => m.name === c.m)!;
      dispatch({
        type: "transition",
        machine: c.m,
        transition: c.t,
        edge: layout(m).edges.find((e) => e.transitions.includes(c.t!))?.key,
      });
    }
    // The flow view frames what changed itself; the map has no machines.
    if (view === "states") canvas.current?.fit(c.m);
  }
  useKeyboard((id) => {
    if (id.startsWith("panes."))
      dispatch({ type: "pane", pane: id.slice(6) as PaneName | "focus" });
    else if (id === "workspace.open") void open();
    else if (id === "workspace.reindex") void reindex();
    else if (id === "workspace.switch") {
      if (s.menu === "projects") patch({ menu: null });
      else void showProjects();
    }
    else if (id === "mode.compare") void compare();
    else if (id === "mode.explore") patch({ mode: "explore" });
    else if (id === "search.focus") document.getElementById("q")?.focus();
    else if (id === "help.shortcuts") patch({ settings: true, keys: true });
    else if (id === "settings.toggle") patch({ settings: !s.settings });
    else if (id === "zoom.in") canvas.current?.zoom(1.25);
    else if (id === "zoom.out") canvas.current?.zoom(0.8);
    else if (id === "zoom.fit") canvas.current?.fit();
    else if (id === "zoom.machine") canvas.current?.fit(machine?.name);
    else if (id.startsWith("walk.") && view === "map") return;
    else if (id.startsWith("walk.") && view === "flow")
      canvas.current?.walk?.(id === "walk.next" ? 1 : id === "walk.prev" ? -1 : "play");
    else if (id === "walk.next") {
      if (s.mode === "compare") change((s.ci ?? -1) + 1);
      else if (s.walk) step(1);
      else if (machine) start(firstSteps(machine));
    } else if (id === "walk.prev") {
      if (s.mode === "compare") change((s.ci ?? 1) - 1);
      else step(-1);
    } else if (id === "walk.play") {
      if (!s.walk && machine)
        start(scenarios(machine)[0]?.steps ?? firstSteps(machine));
      patch({ playing: !s.playing });
    }
  }, save);
  useEffect(() => {
    let alive = true;
    const set = (value: Partial<AppState>) => {
      if (alive) dispatch({ type: "patch", value });
    };
    // The folder shown last reopens at launch; indexing it takes a while, so
    // say so instead of asking for a folder meanwhile.
    void (async () => {
      const n = ++loads.current,
        latest = () => alive && n === loads.current;
      const projects = await invoke<AppState["projects"]>("projects").catch(
        () => null,
      );
      const name = projects?.current?.split(/[\\/]/).filter(Boolean).pop();
      if (!latest()) return;
      set(name ? { projects, busy: `Opening ${name}…` } : { projects });
      try {
        const g = await invoke<Graph | null>("workspace");
        if (!latest()) return;
        if (g) { dispatch({ type: "workspace", graph: normalize(g) }); setLastRefresh(g.indexedAt ?? Date.now()); }
        else set({ busy: null });
        const refs = await invoke<AppState["refs"]>("refs").catch(() => null);
        if (latest()) set({ refs });
        set({ projects: await invoke<AppState["projects"]>("projects") });
      } catch (e) {
        if (latest()) set({ error: String(e), busy: null });
      }
    })();
    invoke<AppState["kover"]>("shortcuts")
      .then((kover) => {
        if (alive) dispatch({ type: "patch", value: { kover } });
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [dispatch]);
  useEffect(() => {
    for (const k of [
      "panes",
      "sizes",
      "theme",
      "themeId",
      "accents",
      "imported",
      "flow",
      "follow",
      "mapOptions",
    ] as const)
      storage.set(k, s[k]);
  }, [s.panes, s.sizes, s.theme, s.themeId, s.accents, s.imported, s.flow, s.follow, s.mapOptions]);
  useEffect(() => {
    if (!s.playing || view !== "states") return;
    const timer = setInterval(() => step(1), stepDelay(s.speed));
    return () => clearInterval(timer);
  });
  // Without machines there is no toolbar, so the start screen lists the projects.
  const startList =
    !s.busy && s.projects && (s.projects.open.length || s.projects.recent.length) ? (
      <ProjectMenu
        inline
        list={s.projects}
        pick={(path) => void switchTo(path)}
        forget={(path) => void forget(path)}
        browse={() => void open()}
      />
    ) : null;
  const windowControls = <div className="window-controls">
    <button onClick={() => void invoke("new_window").catch(e => patch({error:String(e)}))}>New window</button>
    <button onClick={() => void invoke("reopen_window").catch(e => patch({error:String(e)}))}>Reopen closed window</button>
    <label><input type="checkbox" checked={restore} onChange={e => { const enabled=e.target.checked; void invoke<boolean>("restoration", {enabled}).then(setRestore).catch(e => patch({error:String(e)})); }} /> Restore windows at startup</label>
    <span role="status">{s.busy ?? (s.error || watchError || watchNote(watchStatus) || (lastRefresh ? `Updated ${new Date(lastRefresh).toLocaleTimeString()}` : "Ready"))}</span>
    {(s.error || watchError) && <button onClick={() => {
      if(s.error && lastAttempt.current) { const a=lastAttempt.current; void load(a.command, {...a.args,reindex:true}, a.refresh); }
      else if(root) { void invoke<WatchReport>("watch", {path:root}).then(showWatch).catch(e=>setWatchError(String(e))); void reindex(); }
      else if(s.projects?.current) void load("open_workspace", {path:s.projects.current,reindex:true});
      else void open();
    }}>Retry</button>}
  </div>;
  if (s.error && !s.dataset)
    return (
      <ErrorScreen message={s.error} open={() => void open()}>
        {windowControls}
        {startList}
      </ErrorScreen>
    );
  if (!model || (!machine && !services))
    return (
      <BootScreen
        title={s.dataset ? "No state machines or services found" : "marco"}
        open={() => void open()}
      >
        <p>{s.busy ?? "Open a folder to see its state machines and services."}</p>
        {windowControls}
        {startList}
      </BootScreen>
    );
  return (
    <div
      className="studio"
      onClick={(e) => {
        const target = e.target as Element;
        if (
          s.menu &&
          !target.closest(s.menu === "projects" ? ".ds" : ".refs")
        )
          patch({ menu: null });
        if (s.settings && !target.closest(".toggles"))
          patch({ settings: false });
      }}
    >
      <Toolbar
        machines={model.machines}
        open={() => void open()}
        projects={{
          show: () => void showProjects(),
          reindex: () => void reindex(),
          canReindex: !!s.dataset && (!s.busy || running.current === "auto"),
          pick: (path) => void switchTo(path),
          forget: (path) => void forget(path),
        }}
        compare={(b, h) => void compare(b, h)}
        pick={pick}
      />
      {windowControls}
      <main
        className="body"
        style={{
          gridTemplateColumns: `${s.panes.left ? s.sizes.left + "px 4px" : "0 0"} minmax(0,1fr) ${s.panes.right ? "4px " + s.sizes.right + "px" : "0 0"}`,
        }}
      >
        <Pane name="left">
          <Explorer
            model={model}
            machine={machine}
            pick={pick}
            change={change}
            walk={start}
          />
        </Pane>
        <Handle name="left" />
        <div
          className="center"
          style={{
            gridTemplateRows: `minmax(0,1fr) ${s.panes.bottom ? "4px " + s.sizes.bottom + "px" : "0 0"}`,
          }}
        >
          {view === "map" || !machine ? (
            <SystemMapView ref={canvas} graph={s.dataset!} mapOnly={!machine} />
          ) : view === "flow" ? (
            <FlowView ref={canvas} graph={s.dataset!} machine={machine} />
          ) : (
          <Canvas
            ref={canvas}
            machines={model.machines}
            focusChange={s.ci === null ? undefined : model.changes[s.ci]}
          >
            <WalkBar
              machine={machine}
              model={model}
              start={start}
              step={step}
              change={change}
              choose={(edge) => {
                if (s.walk)
                  applyStep(
                    [
                      ...s.walk.steps.slice(0, s.walk.i + 1),
                      ...edgeSteps(edge),
                    ],
                    s.walk.i + 1,
                  );
              }}
            />
          </Canvas>
          )}
          <Handle name="bottom" />
          <Pane name="bottom">
            <SourcePane machine={machine} />
          </Pane>
        </div>
        <Handle name="right" />
        <Pane name="right">
          {view === "map" || !machine ? (
            <MapInspector graph={s.dataset!} />
          ) : (
            <Inspector key={`${root}:${machine.name}`} machine={machine} />
          )}
        </Pane>
      </main>
      {s.settings && <ShortcutSheet save={save} />}
      <BusyToast text={s.busy ?? s.error} />
    </div>
  );
}
