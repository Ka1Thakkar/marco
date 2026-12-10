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

const icons = {
  search: <><circle cx="7" cy="7" r="4.5"/><path d="M10.5 10.5 14 14"/></>,
  close: <><path d="M4 4l8 8M12 4l-8 8"/></>,
  plus: <><path d="M8 3v10M3 8h10"/></>,
  minus: <><path d="M3 8h10"/></>,
  fit: <><path d="M2.5 6V2.5H6M10 2.5h3.5V6M13.5 10v3.5H10M6 13.5H2.5V10"/></>,
  target: <><rect x="3.5" y="3.5" width="9" height="9" rx="1"/><path d="M8 1v2.5M8 12.5V15M1 8h2.5M12.5 8H15"/></>,
  back: <><path d="M10 3.5 5.5 8l4.5 4.5"/></>,
  next: <><path d="M6 3.5 10.5 8 6 12.5"/></>,
  play: <><path d="M5 3.5v9l7-4.5z"/></>,
  pause: <><path d="M5.5 3.5v9M10.5 3.5v9"/></>,
  refresh: <><path d="M13 8a5 5 0 1 1-1.5-3.5"/><path d="M13 2.5V5h-2.5"/></>,
  restart: <><path d="M3 8a5 5 0 1 0 1.5-3.5"/><path d="M3 2.5V5h2.5"/></>,
  sun: <><circle cx="8" cy="8" r="3"/><path d="M8 1.5v1.5M8 13v1.5M1.5 8H3M13 8h1.5M3.4 3.4l1 1M11.6 11.6l1 1M3.4 12.6l1-1M11.6 4.4l1-1"/></>,
  palette: <><path d="M8 1.8a6.2 6.2 0 1 0 0 12.4c1 0 1.4-.6 1.4-1.3 0-.9-.8-1.2-.8-2.1 0-.8.6-1.3 1.4-1.3h1.6c1.6 0 2.6-1.2 2.6-2.8C14.2 4 11.6 1.8 8 1.8z"/><circle cx="5" cy="6.5" r=".8"/><circle cx="7.6" cy="4.6" r=".8"/><circle cx="10.6" cy="5.4" r=".8"/></>,
  upload: <><path d="M8 10.5V2.5M5 5.5l3-3 3 3M2.5 10.5v3h11v-3"/></>,
  download: <><path d="M8 2.5v8M5 7.5l3 3 3-3M2.5 10.5v3h11v-3"/></>,
  monitor: <><rect x="1.5" y="2.5" width="13" height="9" rx="1"/><path d="M5.5 14h5M8 11.5V14"/></>,
  moon: <><path d="M13 9.5A5.5 5.5 0 0 1 6.5 3a5.5 5.5 0 1 0 6.5 6.5z"/></>,
  gear: <><path d="m6 2 .5-1h3L10 2l2 .8 1.2.2 1.5 2.6-.7 1 .2 2.4.5 1-1.5 2.6-1.2-.1-2 1.1-.5 1h-3l-.5-1-2-1.1-1.2.1L1.3 10l.5-1L2 6.6l-.7-1L2.8 3l1.2-.2z"/><circle cx="8" cy="8" r="2.5"/></>,
};
export function Icon({ name }: { name: keyof typeof icons }) { return <svg className="i" viewBox="0 0 16 16" aria-hidden="true">{icons[name]}</svg>; }
