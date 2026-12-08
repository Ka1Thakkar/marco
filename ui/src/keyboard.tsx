import { useEffect } from "react";
import { SHORTCUTS, bindings, chordOf, chordValid } from "./shortcuts";
import { useStore } from "./store";
export function useKeyboard(
  run: (id: string) => void,
  save: (overrides: Record<string, string | null>) => Promise<void>,
) {
  const { s, dispatch } = useStore();
  useEffect(() => {
    function key(e: KeyboardEvent) {
      if (e.defaultPrevented || e.isComposing) return;
      const patch = (value: Partial<typeof s>) =>
        dispatch({ type: "patch", value });
      if (s.rec) {
        e.preventDefault();
        if (e.key === "Escape") {
          patch({ rec: null });
          return;
        }
        const c = chordOf(e);
        if (!c) return;
        if (!chordValid(c)) {
          patch({ kprob: "That shortcut is reserved or invalid.", rec: null });
          return;
        }
        const B = bindings(s.kover),
          other = SHORTCUTS.find((k) => k.id !== s.rec && B[k.id] === c);
        if (other)
          patch({ conflict: { id: s.rec, c, other: other.id }, rec: null });
        else void save({ ...s.kover, [s.rec]: c });
        return;
      }
      const target = e.target as HTMLElement,
        typing = target.matches(
          "input,textarea,select,[contenteditable],[role=textbox]",
        );
      if (e.key === "Escape") {
        if (s.conflict) patch({ conflict: null });
        else if (s.keys) patch({ keys: false, rec: null });
        else if (s.menu) patch({ menu: null });
        else {
          patch({
            query: "",
            walk: null,
            playing: false,
            state: null,
            edge: null,
            settings: false,
          });
          if (typing) target.blur();
        }
        return;
      }
      const c = chordOf(e),
        action = SHORTCUTS.find((k) => bindings(s.kover)[k.id] === c);
      if (
        !action ||
        (typing && !action.whileTyping) ||
        (s.keys && action.id !== "help.shortcuts")
      )
        return;
      e.preventDefault();
      run(action.id);
    }
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, [s, dispatch, run, save]);
}
export function ShortcutSheet({
  save,
}: {
  save: (o: Record<string, string | null>) => Promise<void>;
}) {
  const { s, dispatch } = useStore(),
    B = bindings(s.kover),
    patch = (value: Partial<typeof s>) => dispatch({ type: "patch", value });
  return (
    <div
      className="keys"
      role="dialog"
      aria-modal="true"
      aria-label="Keyboard shortcuts"
      onClick={() => patch({ keys: false, rec: null, conflict: null })}
    >
      <div className="ksheet" onClick={(e) => e.stopPropagation()}>
        <div className="khead">
          <h4>Keyboard shortcuts</h4>
          <span className="sp" />
          <button data-kresetall onClick={() => void save({})}>
            Reset all
          </button>
          <button
            data-kclose
            onClick={() => patch({ keys: false, rec: null, conflict: null })}
          >
            Close
          </button>
        </div>
        {s.kprob && <div className="prob">{s.kprob}</div>}
        <div className="kbody">
          {[...new Set(SHORTCUTS.map((k) => k.group))].map((group) => (
            <section key={group}>
              <h5>{group}</h5>
              {SHORTCUTS.filter((k) => k.group === group).map((k) => (
                <div key={k.id}>
                  <div className="krow">
                    <span className="kl">{k.label}</span>
                    <button
                      className="chord"
                      data-krec={k.id}
                      onClick={() =>
                        patch({
                          rec: s.rec === k.id ? null : k.id,
                          conflict: null,
                          kprob: null,
                        })
                      }
                    >
                      {s.rec === k.id ? "Press keys…" : (B[k.id] ?? "None")}
                    </button>
                    <span className="kacts">
                      {Object.hasOwn(s.kover, k.id) && (
                        <button
                          onClick={() => {
                            const o = { ...s.kover };
                            delete o[k.id];
                            void save(o);
                          }}
                        >
                          Reset
                        </button>
                      )}
                      {B[k.id] && (
                        <button
                          onClick={() =>
                            void save({ ...s.kover, [k.id]: null })
                          }
                        >
                          Remove
                        </button>
                      )}
                    </span>
                  </div>
                  {s.conflict?.id === k.id && (
                    <div className="kconf">
                      {s.conflict.c} is used by{" "}
                      {SHORTCUTS.find((k) => k.id === s.conflict?.other)?.label}
                      .
                      <span>
                        <button
                          data-kswap
                          onClick={() => {
                            const c = s.conflict!;
                            void save({
                              ...s.kover,
                              [c.id]: c.c,
                              [c.other]: B[c.id],
                            });
                          }}
                        >
                          Swap them
                        </button>
                        <button
                          onClick={() => {
                            const c = s.conflict!;
                            void save({
                              ...s.kover,
                              [c.id]: c.c,
                              [c.other]: null,
                            });
                          }}
                        >
                          Use it here instead
                        </button>
                        <button onClick={() => patch({ conflict: null })}>
                          Cancel
                        </button>
                      </span>
                    </div>
                  )}
                </div>
              ))}
            </section>
          ))}
        </div>
      </div>
    </div>
  );
}
