import {
  createContext,
  useContext,
  useReducer,
  type Dispatch,
  type ReactNode,
} from "react";
import type { Ref } from "./refs";
import { storage } from "./storage";
import { DEFAULT_OPTIONS, type MapOptions } from "./mapgraph";
import type { Theme } from "./themes";
import type { Comparison, Graph, Transition } from "./types";
import type { WalkStep } from "./walk";
export type PaneName = "left" | "right" | "bottom";
export interface Project {
  name: string;
  path: string;
  /** Recent projects only: whether the folder is still there. */
  exists?: boolean;
}
/** Folders indexed this session (instant to switch to) and ones opened before. */
export interface ProjectList {
  current: string | null;
  open: Project[];
  recent: Project[];
}
export interface AppState {
  dataset: Graph | null;
  error: string | null;
  busy: string | null;
  mode: "explore" | "compare";
  refs: {
    defaultBase: string;
    branches: Ref[];
    remotes?: Ref[];
    commits: Ref[];
  } | null;
  panes: Record<PaneName, boolean>;
  sizes: Record<PaneName, number>;
  machine: string | null;
  state: string | null;
  edge: string | null;
  file: string | null;
  line: number;
  side: "head" | "base";
  leftTab: "machines" | "files" | "changes" | "scenarios";
  bottomTab: "code" | "schema";
  srcView: "diff" | "file";
  query: string;
  settings: boolean;
  menu: "base" | "head" | "projects" | null;
  projects: ProjectList | null;
  keys: boolean;
  rec: string | null;
  conflict: { id: string; c: string; other: string } | null;
  kprob: string | null;
  kover: Record<string, string | null>;
  theme: string;
  themeId: string;
  accents: Record<string, string>;
  imported: Theme[];
  themeProblem: string | null;
  flow: string;
  /** What the canvas shows: the machines, how state flows to the picked machine, or the services and how they call each other. */
  view: "states" | "flow" | "map";
  /** On the system map: the service, topic or link (`from->to`) picked. */
  mapFocus: string | null;
  /** What the system map shows: protocols, confidence, services with no links. */
  mapFilters: MapOptions;
  /** The flow node a transition's "Show flow" points at, highlighted with its path. */
  flowFocus: string | null;
  walk: { steps: WalkStep[]; i: number } | null;
  /** A walk along one flow route: which route, and the current step. */
  flowWalk: { route: number; i: number } | null;
  playing: boolean;
  /** Playback speed of walks: 0.5, 1 or 2. */
  speed: number;
  /** In compare mode, fade everything that did not change. */
  fadeSame: boolean;
  /** After an automatic update, compare with before the edits and go to the newest change. */
  follow: boolean;
  ci: number | null;
}
export function initialState(): AppState {
  const params = new URLSearchParams(
    typeof location === "undefined" ? "" : location.search,
  );
  return {
    dataset: null,
    error: null,
    busy: null,
    mode: "explore",
    refs: null,
    panes: storage.get("panes", { left: true, right: true, bottom: true }),
    sizes: storage.get("sizes", { left: 250, right: 340, bottom: 230 }),
    machine: params.get("m"),
    state: null,
    edge: null,
    file: null,
    line: 1,
    side: "head",
    leftTab: "machines",
    bottomTab: "code",
    srcView: "diff",
    query: "",
    settings: false,
    menu: null,
    projects: null,
    keys: false,
    rec: null,
    conflict: null,
    kprob: null,
    kover: {},
    theme: params.get("theme") ?? storage.get("theme", "system"),
    themeId: params.get("variant") ?? storage.get("themeId", "marco"),
    accents: storage.get("accents", {}),
    imported: storage.get("imported", []),
    themeProblem: null,
    flow: params.get("flow") ?? storage.get("flow", "choices"),
    view: params.get("view") === "flow" ? "flow" : params.get("view") === "map" ? "map" : "states",
    mapFocus: null,
    mapFilters: storage.get("mapFilters", DEFAULT_OPTIONS),
    flowFocus: null,
    walk: null,
    flowWalk: null,
    playing: false,
    speed: 1,
    fadeSame: false,
    follow: storage.get("follow", true),
    ci: null,
  };
}
export type Action =
  | { type: "patch"; value: Partial<AppState> }
  | { type: "workspace"; graph: Graph }
  /** The same folder indexed again: the view and selection stay. */
  | { type: "refresh"; graph: Graph }
  | { type: "compare"; comparison: Comparison }
  | { type: "pick"; name: string }
  | { type: "pane"; pane: PaneName | "focus" }
  | {
      type: "transition";
      machine: string;
      transition: Transition;
      edge?: string;
    };
export function reducer(s: AppState, a: Action): AppState {
  switch (a.type) {
    case "patch":
      return { ...s, ...a.value };
    case "workspace":
      return {
        ...s,
        dataset: a.graph,
        error: null,
        busy: null,
        mode: "explore",
        machine: null,
        mapFocus: null,
        state: null,
        edge: null,
        file: null,
        walk: null,
        flowWalk: null,
        playing: false,
      };
    case "refresh":
      // Compare's sides stay until it runs again on the new index.
      return {
        ...s,
        dataset: { ...a.graph, compare: s.dataset?.compare },
        error: null,
        busy: null,
        walk: null,
        flowWalk: null,
        playing: false,
      };
    case "compare":
      return s.dataset
        ? {
            ...s,
            dataset: { ...s.dataset, compare: a.comparison },
            mode: "compare",
            leftTab: "changes",
            menu: null,
            busy: null,
            state: null,
            edge: null,
            walk: null,
            flowWalk: null,
            playing: false,
            ci: null,
          }
        : s;
    case "pick":
      return {
        ...s,
        machine: a.name,
        state: null,
        edge: null,
        flowFocus: null,
        query: "",
        walk: null,
        flowWalk: null,
        playing: false,
      };
    case "pane": {
      const on = Object.values(s.panes).some(Boolean);
      return {
        ...s,
        panes:
          a.pane === "focus"
            ? { left: !on, right: !on, bottom: !on }
            : { ...s.panes, [a.pane]: !s.panes[a.pane] },
      };
    }
    case "transition":
      return {
        ...s,
        machine: a.machine,
        edge: a.edge ?? null,
        state: null,
        file: a.transition.write.file,
        line: a.transition.write.line,
        side: a.transition.side ?? "head",
        panes: { ...s.panes, right: true },
      };
  }
}
const Context = createContext<{
  s: AppState;
  dispatch: Dispatch<Action>;
} | null>(null);
export function StoreProvider({ children }: { children: ReactNode }) {
  const [s, dispatch] = useReducer(reducer, undefined, initialState);
  return (
    <Context.Provider value={{ s, dispatch }}>{children}</Context.Provider>
  );
}
export function useStore() {
  const value = useContext(Context);
  if (!value) throw Error("Missing store");
  return value;
}
