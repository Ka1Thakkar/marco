import { createMachine } from "xstate";

export const door = createMachine({
  id: "door",
  initial: "closed",
  states: {
    closed: { on: { OPEN: "opened", LOCK: "locked" } },
    opened: { on: { CLOSE: "closed" }, after: { 30000: "closed" } },
    locked: { on: { UNLOCK: { target: "closed" } } },
    broken: { type: "final" },
  },
});
