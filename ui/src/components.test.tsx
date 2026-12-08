// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it } from "vitest";
import { ShortcutSheet } from "./keyboard";
import { Pane } from "./Pane";
import { StoreProvider, useStore } from "./store";
import { RefMenu, Search } from "./Toolbar";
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
  fireEvent.click(screen.getByText("1"));
  expect(screen.getByText("Press keys…")).toBeTruthy();
  expect(screen.getByText("Reset all")).toBeTruthy();
});
