import { expect, it } from "vitest";
import { DEFAULT_OPTIONS, filterMap, layoutMap, lit, mapDiff, mapPath, shows, systemMap, toggled, MAP_NODE_H } from "./mapgraph";
import type { Graph } from "./types";

const high = { source: "config" as const, confidence: "high" as const };
type N = Graph["nodes"][number];
type E = Graph["edges"][number];
const service = (name: string, attrs: Record<string, unknown>): N => ({
  id: `service:${name}`,
  kind: "service",
  name,
  locations: [{ file: "docker-compose.yml", line: 1 }],
  attrs: { hosts: [name], ...attrs },
  provenance: high,
});
const node = (id: string, kind: string, file: string): N => ({
  id,
  kind,
  name: id.startsWith("endpoint:") ? id.replace(/^endpoint:\w+:(?:[\w-]+:)?/, "") : id.split(":").pop()!,
  locations: [{ file, line: 3 }],
  provenance: high,
});
const edge = (kind: string, from: string, to: string, confidence: "high" | "medium" | "low" = "high", attrs?: Record<string, unknown>, line = 7): E => ({
  id: `${kind}:${from}->${to}`,
  kind,
  from,
  to,
  locations: [{ file: "x", line }],
  attrs,
  provenance: { source: "recognizer", confidence },
});

/** orders calls users over HTTP and publishes OrderPlaced, which billing handles; web calls something unknown. */
function graph(extra: E[] = [], nodes: N[] = []): Graph {
  return {
    schemaVersion: "0.2",
    workspace: { root: ".", files: 1, recognizers: [] },
    nodes: [
      service("orders", { root: "orders", source: "compose", ports: [8080] }),
      service("users", { root: "users" }),
      service("billing", { root: "billing" }),
      service("web", { root: "" }),
      service("postgres", { image: "postgres" }),
      node("fn:orders/src/Orders.java:OrderService.place", "function", "orders/src/Orders.java"),
      node("endpoint:http:users:GET /users/:id", "endpoint", "users/src/Users.java"),
      node("fn:users/src/Users.java:UserController.get", "function", "users/src/Users.java"),
      node("endpoint:event:OrderPlaced", "endpoint", "billing/src/Billing.java"),
      node("fn:billing/src/Billing.java:Billing.on", "function", "billing/src/Billing.java"),
      node("endpoint:http:GET {?}/stats", "endpoint", "web/app.ts"),
      node("fn:web/app.ts:load", "function", "web/app.ts"),
      node("fn:users/src/Users.java:UserController.self", "function", "users/src/Users.java"),
      node("endpoint:schedule:nightly", "endpoint", "users/src/Users.java"),
      ...nodes,
    ],
    edges: [
      edge("contains", "service:users", "endpoint:http:users:GET /users/:id"),
      edge("serves", "endpoint:http:users:GET /users/:id", "fn:users/src/Users.java:UserController.get"),
      edge("requests", "fn:orders/src/Orders.java:OrderService.place", "endpoint:http:users:GET /users/:id", "high", {
        via: "feign",
        config: [{ variable: "USERS_URL", value: "http://users:8080", file: "docker-compose.yml", line: 9 }],
      }),
      edge("requests", "fn:orders/src/Orders.java:OrderService.place", "endpoint:event:OrderPlaced"),
      edge("serves", "endpoint:event:OrderPlaced", "fn:billing/src/Billing.java:Billing.on"),
      edge("requests", "fn:web/app.ts:load", "endpoint:http:GET {?}/stats", "low", { via: "fetch" }),
      // Within one service: not a link.
      edge("requests", "fn:users/src/Users.java:UserController.self", "endpoint:http:users:GET /users/:id"),
      edge("serves", "endpoint:schedule:nightly", "fn:users/src/Users.java:UserController.get"),
      ...extra,
    ],
    stateMachines: [],
  };
}

it("links services through the endpoints they serve, and events through their topic", () => {
  const map = systemMap(graph());
  expect(map.links.map((l) => [l.from, l.to, l.protocol, l.calls.length])).toEqual([
    ["service:orders", "service:users", "http", 1],
    ["service:orders", "topic:endpoint:event:OrderPlaced", "event", 1],
    ["topic:endpoint:event:OrderPlaced", "service:billing", "event", 1],
  ]);
  const call = map.links[0].calls[0];
  expect(call.client.name).toBe("OrderService.place");
  expect(call.handler).toEqual({ name: "UserController.get", location: { file: "users/src/Users.java", line: 3 } });
  expect(call.via).toBe("feign");
  expect(call.config?.[0].variable).toBe("USERS_URL");
  const users = map.nodes.find((n) => n.id === "service:users")!;
  expect(users.endpoints.map((e) => e.name)).toEqual(["GET /users/:id"]);
  expect(map.nodes.find((n) => n.id === "service:orders")!.ports).toEqual([8080]);
});

it("keeps calls it could not match on the calling service, owned by the deepest folder", () => {
  const map = systemMap(graph());
  // web's root is the whole repository, but orders' own folder is deeper.
  expect(map.nodes.find((n) => n.id === "service:web")!.unlinked.map((c) => c.endpoint.name)).toEqual(["GET {?}/stats"]);
  expect(map.nodes.find((n) => n.id === "service:orders")!.unlinked).toEqual([]);
});

it("counts one call once, and a link is as sure as its surest call", () => {
  const map = systemMap(
    graph([
      edge("requests", "fn:orders/src/Orders.java:OrderService.place", "endpoint:http:users:GET /users/:id", "low"),
      edge("requests", "fn:orders/src/Orders.java:OrderService.place", "endpoint:http:users:GET /users/:id", "low", undefined, 12),
    ]),
  );
  const link = map.links.find((l) => l.to === "service:users")!;
  expect(link.calls.map((c) => [c.client.location?.line, c.confidence])).toEqual([
    [7, "high"],
    [12, "low"],
  ]);
  expect(link.confidence).toBe("high");
});

it("filters by protocol and confidence, and hides services with no links unless asked", () => {
  const map = systemMap(graph([edge("requests", "fn:web/app.ts:load", "endpoint:http:users:GET /users/:id", "low")]));
  const all = filterMap(map, DEFAULT_OPTIONS);
  expect(all.nodes.map((n) => n.name).sort()).toEqual(["OrderPlaced", "billing", "orders", "users", "web"]);
  expect(all.hidden).toBe(1);
  const http = filterMap(map, { ...DEFAULT_OPTIONS, hidden: ["event", "data", "other"] });
  expect(http.nodes.map((n) => n.name).sort()).toEqual(["orders", "users", "web"]);
  const sure = filterMap(map, { ...DEFAULT_OPTIONS, sureOnly: true });
  expect(sure.links.some((l) => l.from === "service:web")).toBe(false);
  const everything = filterMap(map, { ...DEFAULT_OPTIONS, isolated: true });
  expect(everything.nodes.some((n) => n.name === "postgres")).toBe(true);
  expect(everything.hidden).toBe(0);
});

it("lays callers left of what they call, and unlinked services below", () => {
  const map = filterMap(systemMap(graph()), { ...DEFAULT_OPTIONS, isolated: true });
  const L = layoutMap(map);
  const x = (id: string) => L.placed.get(id)!.x;
  expect(x("service:orders")).toBeLessThan(x("service:users"));
  expect(x("topic:endpoint:event:OrderPlaced")).toBeLessThan(x("service:billing"));
  expect(L.rank.get("service:billing")).toBe(2);
  expect(L.placed.get("service:postgres")!.y).toBeGreaterThan(L.placed.get("service:billing")!.y);
  expect(L.rest).not.toBeNull();
  // No two boxes overlap.
  const boxes = [...L.placed.values()];
  for (const a of boxes)
    for (const b of boxes)
      if (a !== b) expect(a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + MAP_NODE_H <= b.y || b.y + MAP_NODE_H <= a.y).toBe(true);
});

it("survives cycles, and draws a link that goes back as a loop underneath", () => {
  const map = systemMap(
    graph(
      [
        edge("contains", "service:orders", "endpoint:http:orders:POST /orders"),
        edge("requests", "fn:users/src/Users.java:UserController.order", "endpoint:http:orders:POST /orders"),
      ],
      [
        node("endpoint:http:orders:POST /orders", "endpoint", "orders/src/Orders.java"),
        node("fn:users/src/Users.java:UserController.order", "function", "users/src/Users.java"),
      ],
    ),
  );
  const L = layoutMap(map);
  const back = map.links.find((l) => l.from === "service:users" && l.to === "service:orders")!;
  const a = L.placed.get(back.from)!,
    b = L.placed.get(back.to)!;
  expect(a.x).toBeGreaterThan(b.x);
  expect(mapPath(a, b).y).toBeGreaterThan(Math.max(a.y, b.y) + MAP_NODE_H);
});

it("links a service to the database its settings name, one call per setting", () => {
  const g = graph(
    [
      edge("persistsTo", "service:orders", "service:postgres", "high", {
        config: [
          { variable: "DATABASE_URL", value: "postgres://app:***@postgres/orders", file: "docker-compose.yml", line: 12 },
          { variable: "spring.datasource.url", value: "jdbc:postgresql://postgres/orders", file: "orders/application.yml", line: 3 },
        ],
      }),
    ],
  );
  g.nodes = g.nodes.map((n) => (n.id === "service:postgres" ? { ...n, attrs: { ...n.attrs, datastore: "postgres" } } : n));
  const map = systemMap(g);
  const db = map.nodes.find((n) => n.id === "service:postgres")!;
  expect([db.kind, db.engine]).toEqual(["datastore", "postgres"]);
  const link = map.links.find((l) => l.to === "service:postgres")!;
  expect([link.protocol, link.confidence]).toEqual(["data", "high"]);
  expect(link.calls.map((c) => [c.setting, c.endpoint.name, c.client.location?.line])).toEqual([
    [true, "DATABASE_URL", 12],
    [true, "spring.datasource.url", 3],
  ]);
  // Databases sit right of the services that use them, and switch off with their protocol.
  const L = layoutMap(filterMap(map, DEFAULT_OPTIONS));
  expect(L.placed.get("service:postgres")!.x).toBeGreaterThan(L.placed.get("service:orders")!.x);
  expect(filterMap(map, { ...DEFAULT_OPTIONS, hidden: ["data"] }).nodes.some((n) => n.id === "service:postgres")).toBe(false);
});

it("draws what a reverse proxy forwards as calls, one per rule", () => {
  const rule = (variable: string, line: number) => ({ variable, value: "http://billing:8080", file: "web/nginx.conf", line });
  const map = systemMap(graph([edge("requests", "service:web", "service:billing", "high", { via: "proxy", config: [rule("/pay", 4), rule("/bills", 8)] })]));
  const link = map.links.find((l) => l.from === "service:web" && l.to === "service:billing")!;
  expect([link.protocol, link.confidence]).toEqual(["http", "high"]);
  expect(link.calls.map((c) => [c.endpoint.name, c.client.name, c.client.location?.line])).toEqual([
    ["/pay", "http://billing:8080", 4],
    ["/bills", "http://billing:8080", 8],
  ]);
});

it("draws a compose links entry between two services as a setting", () => {
  const entry = { variable: "links", value: "billing", file: "docker-compose.yml", line: 9 };
  const map = systemMap(graph([edge("requests", "service:web", "service:billing", "medium", { via: "compose", config: [entry] })]));
  const link = map.links.find((l) => l.from === "service:web" && l.to === "service:billing")!;
  expect([link.protocol, link.confidence]).toEqual(["http", "medium"]);
  expect(link.calls.map((c) => [c.via, c.setting, c.endpoint.name, c.client.name, c.client.location?.line])).toEqual([["compose", true, "links", "billing", 9]]);
});

it("draws infrastructure only when asked, apart from the calls between the same services", () => {
  const setting = (variable: string) => ({ config: [{ variable, value: "http://users:9411", file: "docker-compose.yml", line: 12 }] });
  const g = graph([
    edge("uses", "service:orders", "service:users", "high", setting("ZIPKIN_URL")),
    edge("uses", "service:billing", "service:users", "high", setting("ZIPKIN_URL")),
  ]);
  g.nodes = g.nodes.map((n) => (n.id === "service:users" ? { ...n, attrs: { ...n.attrs, infrastructure: "monitoring", product: "zipkin" } } : n));
  const map = systemMap(g);
  const users = map.nodes.find((n) => n.id === "service:users")!;
  expect([users.kind, users.role, users.product]).toEqual(["service", "monitoring", "zipkin"]);
  // Off by default, also for options saved before the layer existed; the HTTP call stays.
  const drawn = (o: typeof DEFAULT_OPTIONS) => filterMap(map, o).links.filter((l) => l.to === "service:users").map((l) => [l.from, l.protocol]);
  expect(drawn(DEFAULT_OPTIONS)).toEqual([["service:orders", "http"]]);
  expect(drawn({ hidden: [], sureOnly: false, isolated: false })).toEqual([["service:orders", "http"]]);
  // Infrastructure in use is not among the services without links.
  const only = { ...map, links: map.links.filter((l) => l.protocol === "infra") };
  const off = filterMap(only, { ...DEFAULT_OPTIONS, isolated: true });
  expect(off.nodes.map((n) => n.name)).toEqual(["billing", "orders", "postgres", "web"]);
  expect(filterMap(only, DEFAULT_OPTIONS).hidden).toBe(4);
  const on = toggled(DEFAULT_OPTIONS, "infra");
  expect(shows(on, "infra")).toBe(true);
  expect(drawn(on)).toEqual([
    ["service:billing", "infra"],
    ["service:orders", "http"],
    ["service:orders", "infra"],
  ]);
  expect(toggled(on, "infra")).toEqual(DEFAULT_OPTIONS);
  expect(toggled(DEFAULT_OPTIONS, "http").hidden).toEqual(["http"]);
  // Each of the two links between one pair can be picked, and is drawn apart.
  expect([...lit(map, "service:orders=>service:users")!.nodes]).toEqual(["service:orders", "service:users"]);
  const L = layoutMap(filterMap(map, on));
  const [a, b] = [L.placed.get("service:orders")!, L.placed.get("service:users")!];
  expect(mapPath(a, b, 10).d).not.toBe(mapPath(a, b).d);
});

it("lights a picked service with its links and neighbours, or a picked link with its ends", () => {
  const map = systemMap(graph());
  expect([...lit(map, "service:orders")!.nodes].sort()).toEqual(["service:orders", "service:users", "topic:endpoint:event:OrderPlaced"]);
  const key = "service:orders->service:users";
  expect(lit(map, key)).toEqual({ nodes: new Set(["service:orders", "service:users"]), links: new Set([key]) });
  expect(lit(map, "nothing")).toBeNull();
});

it("marks links added, removed and changed between refs", () => {
  const base = systemMap(graph());
  const head = systemMap(
    graph([edge("requests", "fn:orders/src/Orders.java:OrderService.place", "endpoint:http:users:GET /users/:id", "high", undefined, 20)]).edges
      .filter((e) => e.to !== "endpoint:event:OrderPlaced")
      .reduce((g, e) => ({ ...g, edges: [...g.edges, e] }), { ...graph(), edges: [] as E[] }),
  );
  const diff = mapDiff(base, head);
  const of = (key: string) => diff.links.find((l) => l.key === key)?.diff;
  expect(of("service:orders->service:users")).toBe("chg");
  expect(of("service:orders->topic:endpoint:event:OrderPlaced")).toBe("rem");
  expect(diff.nodes.find((n) => n.id === "topic:endpoint:event:OrderPlaced")?.diff).toBe("rem");
});

it("links a call whose URL names a service, though no endpoint fits", () => {
  const to = (name: string, endpoint: string, confidence: "high" | "low" = "high") => ({
    n: node(`endpoint:http:${endpoint}`, "endpoint", "web/app.ts"),
    e: edge("requests", "fn:web/app.ts:load", `endpoint:http:${endpoint}`, confidence, { via: "fetch", service: `service:${name}` }),
  });
  const calls = [to("billing", "GET /none"), to("users", "GET /low", "low"), to("web", "GET /own"), to("gone", "GET /gone"), to("postgres", "GET /db")];
  const map = systemMap(graph(calls.map((c) => c.e), calls.map((c) => c.n)));
  const from = map.links.filter((l) => l.from === "service:web");
  expect(from.map((l) => [l.to, l.protocol, l.confidence, l.calls.map((c) => [c.endpoint.name, c.unmatched])])).toEqual([
    ["service:billing", "http", "medium", [["GET /none", true]]],
    ["service:postgres", "http", "medium", [["GET /db", true]]],
    ["service:users", "http", "low", [["GET /low", true]]],
  ]);
  // A call to itself or to a service that is not there stays with the caller.
  expect(map.nodes.find((n) => n.id === "service:web")!.unlinked.map((c) => c.endpoint.name)).toEqual(["GET {?}/stats", "GET /gone", "GET /own"]);
  // A matched call beside it makes the link sure.
  const both = [...calls, { n: null, e: edge("requests", "fn:web/app.ts:load", "endpoint:http:users:GET /users/:id", "high", undefined, 9) }];
  const sure = systemMap(graph(both.map((c) => c.e), calls.map((c) => c.n))).links.find((l) => l.from === "service:web" && l.to === "service:users")!;
  expect([sure.confidence, sure.calls.length]).toEqual(["high", 2]);
});
