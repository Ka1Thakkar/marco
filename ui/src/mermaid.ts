import type { Comparison, Machine } from "./types";
/** Markdown portable to issues, with a source reference for each transition. */
export function machineMarkdown(machine: Machine, root: string, repository?: string, headCommit?: string, baseCommit?: string): string {
  const escape = (s: string) => s.replace(/[\r\n]/g, " ").replace(/"/g, "&quot;").replace(/`/g, "&#96;");
  const values = [...new Set([...machine.states.map(s => s.value), ...machine.transitions.flatMap(t => [...t.from, ...t.to])])];
  const id = (v: string) => `s${values.indexOf(v)}`;
  const lines = ["```mermaid", "stateDiagram-v2", ...values.map(v => `  state "${escape(v)}" as ${id(v)}`)];
  for (const [i, t] of machine.transitions.entries()) {
    for (const from of t.initial ? ["[*]"] : t.from.map(id)) for (const to of t.to) lines.push(`  ${from} --> ${id(to)}: ${escape(t.event ?? t.trigger)} [${i + 1}]`);
  }
  lines.push("```", "", "Sources:");
  machine.transitions.forEach((t, i) => {
    const file = t.write.file.split("/").map(encodeURIComponent).join("/");
    const commit = t.side === "base" ? baseCommit : headCommit;
    const url = repository && commit ? `${repository}/blob/${encodeURIComponent(commit)}/${file}#L${t.write.line}` : `vscode://file/${root.split("/").map(encodeURIComponent).join("/")}/${file}:${t.write.line}`;
    lines.push(`${i + 1}. [${escape(t.write.file)}:${t.write.line}](<${url}>)`);
  });
  if (!repository || !headCommit) lines.push("", "Source links open the local checkout in VS Code.");
  return lines.join("\n");
}

export function exportRefs(mode: "explore" | "compare", comparison?: Comparison) {
  return {base: mode === "compare" ? comparison?.baseRef.commit ?? "WORKTREE" : "WORKTREE", head: mode === "compare" ? comparison?.headRef.commit ?? "WORKTREE" : "WORKTREE"};
}
