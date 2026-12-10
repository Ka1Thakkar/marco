import { Icon } from "./Icon";
import { useEffect, type CSSProperties } from "react";
import { useStore } from "./store";
import {
  applyAppearance,
  CORE,
  OPTIONAL,
  resolveTokens,
  themeProblems,
  THEMES,
  type Theme,
} from "./themes";
export function useAppearance() {
  const { s } = useStore();
  useEffect(() => {
    const q = matchMedia("(prefers-color-scheme: dark)");
    const apply = () => {
      const theme =
          [...THEMES, ...s.imported].find((t) => t.id === s.themeId) ??
          THEMES[0],
        mode =
          s.theme === "system"
            ? q.matches
              ? "dark"
              : "light"
            : s.theme === "dark"
              ? "dark"
              : "light",
        a = theme.accents?.find((a) => a[0] === s.accents[theme.id]);
      applyAppearance(
        theme,
        mode,
        a
          ? {
              pen: a[mode === "dark" ? 2 : 1],
              highlighter:
                a[mode === "dark" ? 4 : 3] ?? a[mode === "dark" ? 2 : 1],
            }
          : null,
      );
    };
    apply();
    q.addEventListener("change", apply);
    return () => q.removeEventListener("change", apply);
  }, [s.theme, s.themeId, s.accents, s.imported]);
}
export function AppearancePanel() {
  const { s, dispatch } = useStore(),
    patch = (value: Partial<typeof s>) => dispatch({ type: "patch", value }),
    themes = [...THEMES, ...s.imported],
    theme = themes.find((t) => t.id === s.themeId) ?? THEMES[0];
  async function importTheme(file: File) {
    try {
      const t = JSON.parse(await file.text()) as Theme;
      if (
        !t ||
        typeof t.id !== "string" ||
        !/^[a-z0-9][a-z0-9-]{0,63}$/.test(t.id) ||
        typeof t.name !== "string"
      )
        throw Error("A theme needs an id and name.");
      for (const mode of ["light", "dark"] as const)
        for (const k of Object.keys(t[mode] ?? {}))
          if (![...CORE, ...OPTIONAL].includes(k))
            throw Error("Unknown colour: " + k);
      const problems = themeProblems(t);
      if (problems.length) throw Error(problems.join("\n"));
      if (
        t.accents &&
        !t.accents.every(
          (a) =>
            (a.length === 3 || a.length === 5) &&
            a.slice(1).every((c) => /^#[0-9a-f]{6}$/i.test(c)),
        )
      )
        throw Error("Invalid accents");
      patch({
        imported: [...s.imported.filter((x) => x.id !== t.id), t],
        themeId: t.id,
        themeProblem: "Imported " + t.name,
      });
    } catch (e) {
      patch({ themeProblem: String(e) });
    }
  }
  function exportTheme() {
    const a = document.createElement("a");
    a.href = URL.createObjectURL(
      new Blob([JSON.stringify({ version: 1, ...theme }, null, 2)], {
        type: "application/json",
      }),
    );
    a.download = theme.id + ".json";
    a.click();
    URL.revokeObjectURL(a.href);
  }
  return (
    <div className="settings">
      <h5>Live updates</h5>
      <label className="check">
        <input
          type="checkbox"
          data-follow
          checked={s.follow}
          onChange={(e) => patch({ follow: e.target.checked })}
        />
        <span>
          Follow changes
          <small>When files change, show what changed in the state machines and go to it.</small>
        </span>
      </label>
      <h5>Mode</h5>
      <div className="modes">
        {["system", "light", "dark"].map((mode) => (
          <button
            key={mode}
            data-scheme={mode}
            className={s.theme === mode ? "on" : ""}
            onClick={() => patch({ theme: mode })}
          >
            <Icon name={mode === "system" ? "monitor" : mode === "light" ? "sun" : "moon"} />{mode}
          </button>
        ))}
      </div>
      <h5>Theme</h5>
      <div className="themes">
        {themes.map((t) => (
          <button
            key={t.id}
            data-themeid={t.id}
            className={s.themeId === t.id ? "on" : ""}
            aria-pressed={s.themeId === t.id}
            onClick={() => patch({ themeId: t.id })}
          >
            <Swatch theme={t} />
            <span>{t.name}</span>
            <small>{THEMES.includes(t) ? "" : "imported"}</small>
          </button>
        ))}
      </div>
      <h5>Accent</h5>
      <div className="accents">
        <button
          className="btn line"
          onClick={() => {
            const accents = { ...s.accents };
            delete accents[theme.id];
            patch({ accents });
          }}
        >
          Default
        </button>
        {theme.accents?.map((a) => (
          <button
            key={a[0]}
            className="adot"
            title={a[0]}
            data-accent={a[0]}
            style={{ "--c": a[1] } as CSSProperties}
            onClick={() =>
              patch({ accents: { ...s.accents, [theme.id]: a[0] } })
            }
          />
        ))}
      </div>
      <div className="acts">
        <label className="btn line">
          <Icon name="upload" />Import theme
          <input
            id="themefile"
            type="file"
            accept="application/json,.json"
            hidden
            onChange={(e) => {
              const f = e.target.files?.[0];
              if (f) void importTheme(f);
            }}
          />
        </label>
        <button className="btn line" data-themeexport onClick={exportTheme}>
          <Icon name="download" />Export {theme.name}
        </button>
      </div>
      {s.themeProblem && <div className="prob">{s.themeProblem}</div>}
    </div>
  );
}

/** A light and a dark preview: paper, ink, highlighter and four syntax colours. */
function Swatch({ theme }: { theme: Theme }) {
  return (
    <span className="sw">
      {(["light", "dark"] as const).map((mode) => {
        const t = resolveTokens(theme[mode]);
        return (
          <span key={mode} style={{ background: t.paper }}>
            <i style={{ background: t.ink, width: "70%" }} />
            <i style={{ background: t.highlighter, width: "40%" }} />
            <em>
              {["keyword", "string", "number", "type"].map((k) => (
                <b key={k} style={{ background: t[k] }} />
              ))}
            </em>
          </span>
        );
      })}
    </span>
  );
}
