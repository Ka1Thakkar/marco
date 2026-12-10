// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it } from "vitest";
import { FlowKey } from "./FlowView";
import type { Flow } from "./flowgraph";
import { ShortcutSheet, useKeyboard } from "./keyboard";
import { Pane } from "./Pane";
import { StoreProvider, useStore } from "./store";
import { bindings, IS_MAC } from "./shortcuts";
import { ProjectMenu, RefMenu, Search } from "./Toolbar";
afterEach(cleanup);
function Harness() {
  const { s, dispatch } = useStore();
  return (
    <>
      <button
        onClick={() =>
          dispatch({
            type: "patch",
            value: {
              refs: {
                defaultBase: "main",
                branches: [{ id: "main", name: "main", detail: "local" }],
                remotes: [
                  { id: "origin/main", name: "origin/main", detail: "remote" },
                ],
                commits: [],
              },
            },
          })
        }
      >
        Load refs
      </button>
      <RefMenu
        side="base"
        pick={(id) => dispatch({ type: "patch", value: { query: id } })}
      />
      <output>{s.query}</output>
      <button onClick={() => dispatch({ type: "pane", pane: "left" })}>
        Toggle
      </button>
      <Pane name="left">
        <span>Explorer contents</span>
      </Pane>
    </>
  );
}
it("filters refs and Enter chooses the first match", () => {
  render(
    <StoreProvider>
      <Harness />
    </StoreProvider>,
  );
  fireEvent.click(screen.getByText("Load refs"));
  const input = screen.getByPlaceholderText("Filter branches and commits");
  fireEvent.change(input, { target: { value: "REMOTE" } });
  expect(screen.queryByText("Branches")).toBeNull();
  fireEvent.keyDown(input, { key: "Enter" });
  expect(screen.getByRole("status").textContent).toBe("origin/main");
});
it("collapses pane contents without removing the grid cell", () => {
  const { container } = render(
    <StoreProvider>
      <Harness />
    </StoreProvider>,
  );
  fireEvent.click(screen.getByText("Toggle"));
  expect(screen.queryByText("Explorer contents")).toBeNull();
  expect(container.querySelector('[data-pane="left"]')).toBeTruthy();
});
it("clears search after selecting a result", () => {
  render(
    <StoreProvider>
      <Search machines={[]} pick={() => {}} />
    </StoreProvider>,
  );
  fireEvent.change(screen.getByPlaceholderText("Go to machine or state"), {
    target: { value: "missing" },
  });
  expect(document.querySelector(".results")?.children.length).toBe(0);
});
it("shortcut sheet exposes recording and reset controls", () => {
  render(
    <StoreProvider>
      <ShortcutSheet save={async () => {}} />
    </StoreProvider>,
  );
  fireEvent.click(screen.getByText("Keyboard shortcuts"));
  fireEvent.click(screen.getByText("Mod+B"));
  expect(screen.getByText("Press keys…")).toBeTruthy();
  expect(screen.getByText("Reset all")).toBeTruthy();
});

function KeyboardHarness() {
  const { s, dispatch } = useStore();
  useKeyboard((id) => {
    if (id === "settings.toggle") dispatch({ type: "patch", value: { settings: !s.settings } });
    if (id.startsWith("panes.")) dispatch({ type: "pane", pane: id.slice(6) as "left" | "bottom" | "right" });
  }, async () => {});
  return <>{s.settings && <ShortcutSheet save={async () => {}} />}<output>{JSON.stringify(s.panes)}</output></>;
}
it("opens Settings with Mod+, and closes it with Escape or the binding", () => {
  render(<StoreProvider><KeyboardHarness /></StoreProvider>);
  const toggle = () => fireEvent.keyDown(document.body, { key: ",", code: "Comma", metaKey: IS_MAC, ctrlKey: !IS_MAC });
  toggle();
  expect(screen.getByRole("dialog", { name: "Settings" })).toBeTruthy();
  expect(screen.getByText("Mode")).toBeTruthy();
  fireEvent.click(screen.getByText("Keyboard shortcuts"));
  expect(screen.getByText("Mod+Alt+B")).toBeTruthy();
  fireEvent.keyDown(document.body, { key: "Escape", code: "Escape" });
  expect(screen.queryByRole("dialog")).toBeNull();
  toggle(); toggle();
  expect(screen.queryByRole("dialog")).toBeNull();
});
it("uses distinct rebindable panel defaults and toggles every panel", () => {
  expect(bindings()["panes.left"]).toBe("Mod+B");
  expect(bindings()["panes.bottom"]).toBe("Mod+J");
  expect(bindings()["panes.right"]).toBe("Mod+Alt+B");
  expect(bindings()["settings.toggle"]).toBe("Mod+,");
  render(<StoreProvider><KeyboardHarness /></StoreProvider>);
  for (const [key, code, altKey, pane] of [["b", "KeyB", false, "left"], ["j", "KeyJ", false, "bottom"], ["b", "KeyB", true, "right"]] as const) {
    fireEvent.keyDown(document.body, { key, code, altKey, metaKey: IS_MAC, ctrlKey: !IS_MAC });
    expect(JSON.parse(screen.getByRole("status").textContent!)[pane]).toBe(false);
    fireEvent.keyDown(document.body, { key, code, altKey, metaKey: IS_MAC, ctrlKey: !IS_MAC });
    expect(JSON.parse(screen.getByRole("status").textContent!)[pane]).toBe(true);
  }
});
it("the flow key explains the arrows the flow uses", () => {
  const flow = {
    nodes: [],
    edges: [
      { kind: "requests", confidence: "high" },
      { kind: "writes", confidence: "low" },
    ],
  } as unknown as Flow;
  render(<FlowKey flow={flow} />);
  fireEvent.click(screen.getByRole("button", { name: "Key" }));
  const key = screen.getByRole("region", { name: "Arrow key" });
  expect(key.textContent).toContain("Requests");
  expect(key.textContent).toContain("Writes");
  expect(key.textContent).toContain("Faint");
  expect(key.textContent).not.toContain("Mirrors");
  fireEvent.click(screen.getByRole("button", { name: "Key" }));
  expect(screen.queryByRole("region", { name: "Arrow key" })).toBeNull();
});
it("switches projects from the list, by search and arrow keys", () => {
  const picked: string[] = [],
    forgot: string[] = [];
  render(
    <StoreProvider>
      <ProjectMenu
        list={{
          current: "/code/app",
          open: [
            { name: "app", path: "/code/app" },
            { name: "lib", path: "/code/lib" },
          ],
          recent: [
            { name: "gone", path: "/old/gone", exists: false },
            { name: "site", path: "/code/site", exists: true },
          ],
        }}
        pick={(p) => picked.push(p)}
        forget={(p) => forgot.push(p)}
        browse={() => picked.push("browse")}
      />
    </StoreProvider>,
  );
  expect(screen.getByText("Open")).toBeTruthy();
  expect(screen.getByText("Folder not found")).toBeTruthy();
  expect(screen.queryByLabelText("Remove app")).toBeNull();
  const input = screen.getByPlaceholderText("Search projects");
  fireEvent.keyDown(input, { key: "ArrowDown" });
  fireEvent.keyDown(input, { key: "ArrowDown" });
  fireEvent.keyDown(input, { key: "Enter" });
  expect(picked).toEqual(["/code/site"]);
  fireEvent.change(input, { target: { value: "LIB" } });
  expect(screen.queryByText("Recent")).toBeNull();
  fireEvent.keyDown(input, { key: "Enter" });
  expect(picked).toEqual(["/code/site", "/code/lib"]);
  fireEvent.click(screen.getByLabelText("Remove lib"));
  expect(forgot).toEqual(["/code/lib"]);
  fireEvent.click(screen.getByText("Open folder…"));
  expect(picked.at(-1)).toBe("browse");
});
it("lists projects on the start screen without a second open button", () => {
  render(
    <StoreProvider>
      <ProjectMenu
        inline
        list={{ current: null, open: [], recent: [{ name: "site", path: "/code/site", exists: true }] }}
        pick={() => {}}
        forget={() => {}}
        browse={() => {}}
      />
    </StoreProvider>,
  );
  expect(screen.getByText("site")).toBeTruthy();
  expect(screen.queryByText("Open folder…")).toBeNull();
});
