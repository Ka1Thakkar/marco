import {it, expect} from "vitest";
import {machineMarkdown, exportRefs} from "./mermaid";
import type {Machine, Comparison} from "./types";
const machine = {name:"job",states:[{value:'new"\njob'},{value:"done"}],transitions:[{from:['new"\njob'],to:["done"],initial:false,trigger:"finish",write:{file:"src/my job.ts",line:12},side:"base"}]} as Machine;
it("exports a fenced diagram and revision-specific source references", () => {
  const text=machineMarkdown(machine,"/project","https://github.com/a/b","headsha","basesha");
  expect(text).toContain('state "new&quot; job" as s0');
  expect(text).toContain("s0 --> s1: finish [1]");
  expect(text).toContain("/blob/basesha/src/my%20job.ts#L12");
  expect(text).not.toContain("/blob/headsha/");
});
it("uses encoded local checkout links for uncommitted sources", () => {
  const text=machineMarkdown({...machine,transitions:machine.transitions.map(t=>({...t,side:undefined}))},"/my project");
  expect(text).toContain("vscode://file//my%20project/src/my%20job.ts:12");
  expect(text).toContain("local checkout");
});

it("Explore ignores comparison commits retained from an earlier Compare view",()=>{
 const comparison={baseRef:{commit:"base"},headRef:{commit:"head"}} as Comparison;
 expect(exportRefs("explore",comparison)).toEqual({base:"WORKTREE",head:"WORKTREE"});
 expect(exportRefs("compare",comparison)).toEqual({base:"base",head:"head"});
});
