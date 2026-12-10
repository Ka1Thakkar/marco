export type Diff = "add" | "rem" | "chg" | null;
export interface Location {
  file: string;
  line: number;
  column?: number;
}
export interface Provenance {
  source:
    | "syntax"
    | "recognizer"
    | "scip"
    | "lsp"
    | "config"
    | "inference"
    | "runtime"
    | "ai";
  rule?: string;
  confidence: "high" | "medium" | "low";
  reason?: string;
}
export interface Schema {
  type?: string;
  const?: unknown;
  enum?: unknown[];
  oneOf?: Schema[];
  properties?: Record<string, Schema>;
  required?: string[];
  items?: Schema;
}
export interface SchemaRow {
  path: string;
  type: string;
  req: boolean;
  enumv?: unknown[] | null;
  diff?: Diff;
  was?: SchemaRow;
}
export interface Transition {
  id: string;
  from: string[];
  to: string[];
  initial: boolean;
  kind: "create" | "update" | "produce";
  fromSource: string;
  trigger: string;
  /** Graph id of the writing function (`fn:file:Type.name` for a method); absent in older exports. */
  function?: string;
  guards?: { text: string; aboutState: boolean; location: Location }[];
  excludesSelfLoop?: boolean;
  event?: string;
  write: Location;
  code: string;
  provenance: Provenance;
  side?: "base" | "head";
  diff?: Diff;
  was?: Transition;
  moved?: boolean;
  /** In compare mode: the same move, but the code that makes it was edited. */
  edited?: boolean;
}
export interface State {
  value: string;
  initial?: boolean;
  terminalCandidate?: boolean;
  neverWritten?: boolean;
  diff?: Diff;
  unreachable?: boolean;
}
export interface Machine {
  id: string;
  name: string;
  domain: string;
  holders: string[];
  kind: "explicit" | "inferred";
  lifecycle: boolean;
  states: State[];
  transitions: Transition[];
  shapes?: {
    owner: string;
    location: Location;
    schema: Schema;
    examples: Record<string, unknown>;
    optionalFields?: string[];
    alternatives?: {
      path: string;
      discriminator?: string;
      variants: { label: string; example: unknown }[];
    }[];
  }[];
  provenance: Provenance;
  app?: string;
  diff?: Diff;
  base?: Machine | null;
  head?: Machine | null;
  side?: "base" | "head";
  renamedFrom?: string;
  /** The engine's name when `name` was made unique by `normalize`. */
  origin?: string;
  /** The file that declares the machine (or first writes it), for telling same-named machines apart. */
  where?: string;
  shapeDiff?: (SchemaRow & { state: string })[];
}
export interface Graph {
  indexedAt?: number;
  schemaVersion: string;
  workspace: {
    root: string;
    files: number;
    recognizers: string[];
    name?: string;
  };
  nodes: {
    id: string;
    kind: string;
    name: string;
    locations: Location[];
    attrs?: Record<string, unknown>;
    provenance: Provenance;
  }[];
  edges: {
    id: string;
    kind: string;
    from: string;
    to: string;
    locations: Location[];
    attrs?: Record<string, unknown>;
    provenance: Provenance;
  }[];
  stateMachines: Machine[];
  sources?: Record<string, string>;
  compare?: Comparison;
}
export interface Comparison {
  base: Graph;
  head: Graph | "self";
  baseRef: GraphRef;
  headRef: GraphRef;
}
export interface GraphRef {
  commit?: string;
  id?: string;
  name: string;
  kind: string;
}
export interface Change {
  m: string;
  kind: Diff;
  text: string;
  target: { state?: string | null; t?: Transition; field?: string } | null;
  t?: Transition | null;
  file?: Location;
  schema?: boolean;
}
export interface Model {
  graph: Graph;
  machines: Machine[];
  changes: Change[];
}
