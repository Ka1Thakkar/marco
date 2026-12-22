// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, it } from "vitest";
import { App } from "./App";
import { StoreProvider } from "./store";
import type { Graph } from "./types";
afterEach(() => {
  cleanup();
  delete (window as { __TAURI__?: unknown }).__TAURI__;
});

const p = { source: "config" as const, confidence: "high" as const };
/** Two services, one calling the other, and no state machines. */
const graph: Graph = {
  schemaVersion: "0.2",
  workspace: { root: "/shop", files: 2, recognizers: [] },
  nodes: [
    { id: "service:orders", kind: "service", name: "orders", locations: [], attrs: { root: "orders", hosts: ["orders"] }, provenance: p },
    { id: "service:users", kind: "service", name: "users", locations: [], attrs: { root: "users", hosts: ["users"] }, provenance: p },
    { id: "fn:orders/a.ts:place", kind: "function", name: "place", locations: [{ file: "orders/a.ts", line: 2 }], provenance: p },
    { id: "endpoint:http:users:GET /users", kind: "endpoint", name: "GET /users", locations: [{ file: "users/b.ts", line: 1 }], provenance: p },
  ],
  edges: [
    { id: "c", kind: "contains", from: "service:users", to: "endpoint:http:users:GET /users", locations: [], provenance: p },
    { id: "r", kind: "requests", from: "fn:orders/a.ts:place", to: "endpoint:http:users:GET /users", locations: [{ file: "orders/a.ts", line: 3 }], provenance: p },
  ],
  stateMachines: [],
};

// jsdom has no media queries; the app asks for the colour scheme.
window.matchMedia ??= ((query: string) =>
  ({ matches: false, media: query, addEventListener() {}, removeEventListener() {}, addListener() {}, removeListener() {} }) as unknown as MediaQueryList);

function serve(g: Graph) {
  (window as { __TAURI__?: unknown }).__TAURI__ = {
    core: {
      invoke: async (command: string) => {
        if (command === "workspace") return structuredClone(g);
        if (command === "projects") return { current: "/shop", open: [], recent: [] };
        if (command === "shortcuts") return {};
        if (command === "refs") return { defaultBase: "main", branches: [], commits: [] };
        if (command === "restoration") return false;
        if (command === "watch") return { root: "/shop", state: "on" };
        throw Error(`Unexpected command: ${command}`);
      },
    },
  };
}

it("opens a folder with services but no state machines on its system map", async () => {
  serve(graph);
  const { container } = render(
    <StoreProvider>
      <App />
    </StoreProvider>,
  );
  await screen.findByText("No state machines were found in this folder.");
  expect(container.querySelector(".mapview")).not.toBeNull();
  expect(container.querySelectorAll(".mapview .mn")).toHaveLength(2);
  expect(container.querySelector('[data-link="service:orders->service:users"]')).not.toBeNull();
  expect((container.querySelector('.mapview [data-view="states"]') as HTMLButtonElement).disabled).toBe(true);
  expect(container.querySelector('.mapview [data-view="map"]')?.getAttribute("aria-pressed")).toBe("true");
  expect(screen.getByText("Pick a call on the map, and its code shows here.")).toBeTruthy();
});

it("still shows the start screen when there are neither machines nor services", async () => {
  serve({ ...graph, nodes: graph.nodes.filter((n) => n.kind !== "service"), edges: [] });
  render(
    <StoreProvider>
      <App />
    </StoreProvider>,
  );
  expect(await screen.findByText("No state machines or services found")).toBeTruthy();
});
