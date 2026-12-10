import { useRef, type ReactNode } from "react";
import { useStore, type PaneName } from "./store";
export function Pane({
  name,
  children,
}: {
  name: PaneName;
  children: ReactNode;
}) {
  const { s } = useStore();
  return (
    <div className="pane" data-pane={name}>
      {s.panes[name] ? children : null}
    </div>
  );
}
export function Handle({ name }: { name: PaneName }) {
  const { s, dispatch } = useStore();
  const drag = useRef<{ x: number; y: number; size: number } | null>(null);
  return (
    <div
      className={"handle " + (name === "bottom" ? "h" : "v")}
      data-resize={name}
      role="separator"
      aria-label={"Resize " + name}
      aria-orientation={name === "bottom" ? "horizontal" : "vertical"}
      onPointerDown={(e) => {
        e.currentTarget.setPointerCapture(e.pointerId);
        drag.current = { x: e.clientX, y: e.clientY, size: s.sizes[name] };
        e.preventDefault();
      }}
      onPointerMove={(e) => {
        const d = drag.current;
        if (!d) return;
        const delta =
          name === "bottom"
            ? d.y - e.clientY
            : name === "left"
              ? e.clientX - d.x
              : d.x - e.clientX;
        dispatch({
          type: "patch",
          value: {
            sizes: {
              ...s.sizes,
              [name]: Math.min(
                name === "bottom" ? innerHeight - 200 : 640,
                Math.max(name === "bottom" ? 100 : 160, d.size + delta),
              ),
            },
          },
        });
      }}
      onPointerUp={() => {
        drag.current = null;
      }}
    />
  );
}
