// Build first. Generate the graph with the CLI, then pass its path as argument 1.
// Assets are fulfilled in-process so the test needs no HTTP server.
import { chromium } from "@playwright/test";
import { readFile, mkdir } from "node:fs/promises";
import { resolve, extname, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import assert from "node:assert/strict";
const ui = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const fixture = resolve(
  ui,
  "../crates/marco-engine/tests/fixtures/convex-books",
);
const graph = JSON.parse(
  await readFile(process.argv[2] ?? "/tmp/marco-fixture.json", "utf8"),
);
graph.workspace.name = "convex-books";
graph.sources = {};
const files = new Set();
function collect(value) {
  if (!value || typeof value !== "object") return;
  if (typeof value.file === "string" && typeof value.line === "number")
    files.add(value.file);
  for (const v of Object.values(value)) collect(v);
}
collect(graph);
for (const file of files)
  graph.sources[file] = await readFile(resolve(fixture, file), "utf8");
for (const machine of graph.stateMachines) machine.app = "convex-books";
const base = structuredClone(graph);
base.stateMachines[0].states.push({ value: "old-state" });
for (const file of Object.keys(base.sources))
  base.sources[file] = "// base revision\n" + base.sources[file];
const browser = await chromium.launch({ headless: true });
const page = await browser.newPage({ viewport: { width: 1280, height: 820 } });
const errors = [];
page.on("pageerror", (error) => {
  errors.push(error.message);
  console.error(error.message);
});
page.on("console", (msg) => {
  if (msg.type() === "error") errors.push(msg.text());
});
await page.route("http://marco.test/**", async (route) => {
  const path = new URL(route.request().url()).pathname;
  const file = resolve(ui, "dist", path === "/" ? "index.html" : path.slice(1));
  const mime = {
    ".html": "text/html",
    ".js": "application/javascript",
    ".css": "text/css",
    ".woff2": "font/woff2",
    ".svg": "image/svg+xml",
  }[extname(file)];
  const headers = {
    "Content-Security-Policy":
      "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src ipc: http://ipc.localhost",
  };
  await route.fulfill({
    body: await readFile(file),
    contentType: mime,
    headers,
  });
});
await page.addInitScript(
  ({ graph, base }) => {
    window.__TAURI__ = {
      dialog: { open: async () => "/fixture" },
      core: {
        invoke: async (command, args) => {
          if (command === "workspace" || command === "open_workspace")
            return structuredClone(graph);
          if (command === "projects")
            return {
              current: "/fixture",
              open: [{ name: "convex-books", path: "/fixture" }],
              recent: [{ name: "other", path: "/code/other", exists: true }],
            };
          if (command === "shortcuts")
            return JSON.parse(localStorage.getItem("test-shortcuts") || "{}");
          if (command === "save_shortcuts") {
            localStorage.setItem(
              "test-shortcuts",
              JSON.stringify(args.overrides),
            );
            return;
          }
          if (command === "refs")
            return {
              defaultBase: "main",
              branches: [
                { id: "main", name: "main", detail: "current branch" },
              ],
              remotes: [
                { id: "origin/main", name: "origin/main", detail: "remote" },
              ],
              commits: [
                { id: "1234567", name: "1234567", detail: "fixture commit" },
              ],
            };
          if (command === "compare")
            return {
              base: structuredClone(base),
              head: "self",
              baseRef: { kind: "branch", name: args.base },
              headRef: { kind: "worktree", name: args.head },
            };
          throw Error(`Unexpected command: ${command}`);
        },
      },
    };
  },
  { graph, base },
);
try {
  await page.goto("http://marco.test");
  console.log("Loaded built page");
  await page.locator(".cl").first().waitFor();
  assert.equal(await page.locator(".cl").count(), graph.stateMachines.length);
  console.log("Starting walk");
  await page.locator('[data-walk="start"]').click();
  await page.locator(".cm-editor").waitFor();
  await page.locator('[data-step="1"]').click();
  await page.keyboard.press("Escape");
  await page.locator('[data-flow="scenarios"]').click();
  await page.locator('[data-walk="start"]').click();
  await page.locator("[data-scenario]").first().click();
  await page.locator(".scrub input").waitFor();
  await page.keyboard.press("Escape");
  const initialWidth = await page
    .locator(".canvas")
    .evaluate((el) => el.getBoundingClientRect().width);
  await page.locator('.toggles [data-toggle="left"]').click();
  assert.ok(
    (await page
      .locator(".canvas")
      .evaluate((el) => el.getBoundingClientRect().width)) >
      initialWidth + 200,
  );
  await page.locator('.toggles [data-toggle="left"]').click();
  await page.locator('[data-ltab="machines"]').click();
  // Constrain the actual scroll pane to exercise retention even with small fixtures.
  await page.locator('[data-pane="left"] .pbody').evaluate((el) => {
    el.style.flex = "none";
    el.style.height = "30px";
    el.scrollTop = 10;
  });
  const scrollBefore = await page
    .locator('[data-pane="left"] .pbody')
    .evaluate((el) => el.scrollTop);
  assert.ok(scrollBefore > 0);
  await page.locator("[data-pick]").first().dispatchEvent("click");
  assert.equal(
    await page
      .locator('[data-pane="left"] .pbody')
      .evaluate((el) => el.scrollTop),
    scrollBefore,
  );
  await page.locator('[data-pane="left"] .pbody').evaluate((el) => {
    el.style.flex = "";
    el.style.height = "";
  });
  const modifier = await page.evaluate(() => /Mac|iPhone|iPad/.test(navigator.platform || navigator.userAgent) ? "Meta" : "Control");
  const panelKeys = { left: "b", bottom: "j", right: "Alt+b" };
  for (const pane of ["left", "bottom", "right"]) {
    await page.keyboard.press(`${modifier}+${panelKeys[pane]}`);
    assert.equal(await page.locator(`[data-pane="${pane}"] > *`).count(), 0);
    await page.keyboard.press(`${modifier}+${panelKeys[pane]}`);
  }
  const screenshots = resolve(ui, "smoke-screenshots");
  await mkdir(screenshots, { recursive: true });
  assert.equal(await page.locator(".zoom button svg").count(), 4);
  await page.locator(".canvas").screenshot({ path: resolve(screenshots, "canvas-controls.png") });
  console.log("Opening the flow view");
  await page.locator('[data-view="flow"]').first().click();
  await page.locator(".flowview .fn").first().waitFor();
  assert.ok((await page.locator(".flowview .fn.state").count()) >= 1, "the machine's state is in its flow");
  assert.ok((await page.locator(".flowview .fe").count()) >= 1, "something writes the state");
  await page.locator(".flowview .fn:not(.state)").first().click();
  assert.equal(await page.locator(".flowview .fn.sel").count(), 1);
  await page.locator(".flowview").screenshot({ path: resolve(screenshots, "flow.png") });
  console.log("Walking a flow route");
  await page.locator('.flowview [data-walk="start"]').click();
  assert.equal(await page.locator(".flowview .fn.sel").count(), 1, "the walk starts on one node");
  const first = await page.locator(".flowwalk .what").textContent();
  await page.locator('.flowview [data-step="1"]').click();
  assert.notEqual(await page.locator(".flowwalk .what").textContent(), first, "a step says what happens next");
  assert.ok((await page.locator(".flowview .fe.on").count()) >= 1, "the walked call is lit");
  const at = await page.locator(".flowwalk .count").textContent();
  await page.keyboard.press("]");
  assert.notEqual(await page.locator(".flowwalk .count").textContent(), at, "] steps the flow walk");
  // Play, then scrub: dragging pauses and lands on the chosen step.
  await page.locator('.flowview [data-walk="play"]').click();
  assert.equal(await page.locator('.flowview [data-walk="play"]').getAttribute("aria-label"), "Pause");
  await page.locator(".flowwalk .scrub input").fill("0");
  assert.equal(await page.locator('.flowview [data-walk="play"]').getAttribute("aria-label"), "Play", "scrubbing pauses");
  assert.match(await page.locator(".flowwalk .count").textContent(), /^1\//);
  await page.locator(".flowwalk .stop").last().click();
  assert.equal(await page.locator(".flowwalk .stop.cur").count(), 1);
  await page.locator('.flowview [data-walk="speed"]').click();
  assert.equal(await page.locator('.flowview [data-walk="speed"]').textContent(), "2×");
  await page.locator('.flowview [data-walk="end"]').click();
  assert.equal(await page.locator(".flowwalk .scrub").count(), 0);
  await page.locator('.flowview [data-view="states"]').click();
  await page.locator(".cl").first().waitFor();
  await page.locator(".flowlink").first().click();
  await page.locator(".flowview .fn.sel").waitFor();
  await page.locator('.flowview [data-view="states"]').click();
  await page.locator(".cl").first().waitFor();
  console.log("Opening the system map");
  await page.locator('[data-view="map"]').first().click();
  await page.locator(".mapview").waitFor();
  assert.ok((await page.locator(".mapview .mn").count()) + (await page.locator(".mapview .empty").count()) >= 1, "the map draws services or says why it is empty");
  await page.locator(".mapins").waitFor();
  await page.locator(".mapview").screenshot({ path: resolve(screenshots, "map.png") });
  await page.locator('.mapview [data-view="states"]').click();
  await page.locator(".cl").first().waitFor();
  await page.locator('[data-pane="left"]').screenshot({ path: resolve(screenshots, "explorer.png") });
  await page.locator('[data-pane="right"]').screenshot({ path: resolve(screenshots, "inspector.png") });
  await page.locator(".ins .schema").first().screenshot({ path: resolve(screenshots, "inspector-shape.png") });
  assert.ok(await page.locator(".ins").evaluate((e) => e.scrollWidth <= e.clientWidth), "the inspector never scrolls sideways");
  await page.locator("#q").fill("BOOK");
  await page.locator(".results button").first().click();
  assert.equal(await page.locator("#q").inputValue(), "");
  await page.waitForFunction(() => {
    const frame = document.querySelector(".cl.on .frame")?.getBoundingClientRect();
    const canvas = document.querySelector(".canvas")?.getBoundingClientRect();
    return frame && canvas && frame.left >= canvas.left && frame.right <= canvas.right && frame.top >= canvas.top && frame.bottom <= canvas.bottom;
  });
  await page.locator("[data-reindex]").click();
  await page.locator(".cl").first().waitFor();
  await page.locator("[data-projects]").click();
  await page.locator(".projmenu").waitFor();
  assert.equal(await page.locator(".projmenu .prow").count(), 2, "open and recent projects");
  await page.screenshot({ path: resolve(screenshots, "projects.png"), clip: { x: 0, y: 0, width: 640, height: 300 } });
  await page.locator(".projmenu input").press("ArrowDown");
  await page.locator(".projmenu input").press("Enter");
  await page.locator(".projmenu").waitFor({ state: "detached" });
  await page.locator(".cl").first().waitFor();
  await page.locator("[data-projects]").click();
  await page.locator(".projmenu").waitFor();
  await page.locator(".logo").click();
  await page.locator(".projmenu").waitFor({ state: "detached" });
  await page.locator('[data-mode="compare"]').click();
  await page.locator('[data-menu="base"]').waitFor();
  await page.locator('[data-menu="base"]').click();
  await page.locator("#refq").fill("origin");
  assert.equal(await page.locator(".refmenu button:visible").count(), 1);
  await page.locator("#refq").press("Enter");
  await page.locator(".refmenu").waitFor({ state: "detached" });
  assert.equal(await page.locator(".diffkey span").count(), 3, "compare explains its colours");
  await page.locator('[data-fade="same"]').click();
  assert.equal(await page.locator('[data-fade="same"]').getAttribute("aria-pressed"), "true");
  await page.locator('[data-fade="same"]').click();
  await page.locator('[data-cw="1"]').first().click();
  await page.locator('[data-ltab="files"]').click();
  await page.locator("[data-file]").first().click();
  await page.locator(".diff-numbers").waitFor();
  await page.locator('[data-srcview="file"]').click();
  assert.equal(await page.locator(".diff-numbers").count(), 0);
  const handle = await page.locator('[data-resize="left"]').boundingBox();
  await page.mouse.move(handle.x + 2, handle.y + 80);
  await page.mouse.down();
  await page.mouse.move(handle.x + 42, handle.y + 80);
  await page.mouse.up();
  assert.equal(
    await page.evaluate(
      () => JSON.parse(localStorage.getItem("marco-sizes")).left,
    ),
    290,
  );
  await page.keyboard.press(`${modifier}+,`);
  await page.getByRole("dialog", { name: "Settings" }).waitFor();
  await page.locator(".ksheet").screenshot({ path: resolve(screenshots, "settings.png") });
  await page.locator('[data-scheme="dark"]').click();
  assert.equal(await page.locator("html").getAttribute("data-theme"), "dark");
  await page.locator('[data-themeid="marco"]').click();
  await page.locator('[data-accent="Green"]').click();
  const downloadPromise = page.waitForEvent("download");
  await page.locator("[data-themeexport]").click();
  const exported = JSON.parse(
    await readFile(await (await downloadPromise).path(), "utf8"),
  );
  assert.equal(exported.id, "marco");
  exported.id = "smoke-theme";
  exported.name = "Smoke theme";
  await page
    .locator("#themefile")
    .setInputFiles({
      name: "smoke.json",
      mimeType: "application/json",
      buffer: Buffer.from(JSON.stringify(exported)),
    });
  await page.waitForFunction(
    () => document.documentElement.dataset.themeId === "smoke-theme",
  );
  await page.locator('[data-scheme="light"]').click();
  await page.locator("[data-keys]").click();
  await page.locator(".ksheet").waitFor();
  await page.locator('[data-krec="panes.left"]').click();
  await page.keyboard.press(`${modifier}+j`);
  await page.locator("[data-kswap]").click();
  await page.waitForFunction(
    () =>
      JSON.parse(localStorage.getItem("test-shortcuts") || "{}")[
        "panes.left"
      ] === "Mod+J",
  );
  await page.locator("[data-kresetall]").click();
  await page.waitForFunction(
    () => localStorage.getItem("test-shortcuts") === "{}",
  );
  await page.keyboard.press("Escape");
  await page.locator(".ksheet").waitFor({ state: "detached" });
  await page.keyboard.press(`${modifier}+,`);
  await page.setViewportSize({ width: 320, height: 360 });
  await page.locator("[data-appearance]").click();
  assert.ok(await page.locator("[data-follow]").isChecked(), "following changes is on by default");
  for (const tab of ["[data-appearance]", "[data-keys]"]) {
    await page.locator(tab).click();
    assert.ok(await page.locator(".ksheet").evaluate(el => { const r = el.getBoundingClientRect(); return r.x >= 0 && r.y >= 0 && r.right <= innerWidth && r.bottom <= innerHeight && el.scrollWidth <= el.clientWidth; }));
  }
  await page.keyboard.press("Escape");
  await page.setViewportSize({ width: 1280, height: 820 });
  await page.reload();
  await page.locator(".cl").first().waitFor();
  assert.equal(
    await page
      .locator('[data-pane="left"]')
      .evaluate((el) => el.getBoundingClientRect().width),
    290,
  );
  assert.equal(
    await page.locator("html").getAttribute("data-theme-id"),
    "smoke-theme",
  );
  assert.deepEqual(errors, []);
  console.log(
    "Built-page smoke passed: explore, walkthrough, scenarios, source, pane toggles, search, project switcher, reindex, compare, ref filtering, shortcut conflict/reset, theme import/export and appearance persistence; zero console errors.",
  );
} catch (error) {
  console.error(await page.locator("body").innerText());
  console.error(errors);
  throw error;
} finally {
  await browser.close();
}
