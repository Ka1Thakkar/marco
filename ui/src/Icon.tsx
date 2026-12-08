import type { PaneName } from "./store";
export function PaneIcon({ pane }: { pane: PaneName }) {
  return (
    <svg className="i" viewBox="0 0 16 16" aria-hidden="true">
      <rect x="1.5" y="2.5" width="13" height="11" rx="2" />
      {pane === "left" ? (
        <>
          <path d="M6 2.5v11" />
          <path d="M2.5 5h2M2.5 7h2" />
        </>
      ) : pane === "right" ? (
        <path d="M10 2.5v11" />
      ) : (
        <path d="M1.5 9.5h13" />
      )}
    </svg>
  );
}
export function PaletteIcon() {
  return (
    <svg className="i" viewBox="0 0 16 16" aria-hidden="true">
      <path d="M8 1.8a6.2 6.2 0 1 0 0 12.4c1 0 1.4-.6 1.4-1.3 0-.9-.8-1.2-.8-2.1 0-.8.6-1.3 1.4-1.3h1.6c1.6 0 2.6-1.2 2.6-2.8C14.2 4 11.6 1.8 8 1.8z" />
      <circle cx="5" cy="6.5" r=".8" />
      <circle cx="7.6" cy="4.6" r=".8" />
      <circle cx="10.6" cy="5.4" r=".8" />
    </svg>
  );
}
export function Mark() {
  return (
    <svg viewBox="0 0 32 32" aria-hidden="true">
      <rect width="32" height="32" fill="var(--ink)" />
      <rect
        x="4.5"
        y="11"
        width="8"
        height="10"
        rx="2.6"
        fill="none"
        stroke="var(--canvas)"
        strokeWidth="2.2"
      />
      <path d="M12.5 16h3.5" stroke="var(--canvas)" strokeWidth="2.2" />
      <rect x="16" y="6.5" width="12" height="19" rx="3.6" fill="var(--mark)" />
    </svg>
  );
}
