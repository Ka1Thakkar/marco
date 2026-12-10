import { useEffect, useRef, type PointerEvent, type WheelEvent } from "react";

export interface Box {
  x: number;
  y: number;
  w: number;
  h: number;
}

/**
 * Pan and zoom for an SVG world: drag to pan, wheel to zoom about the pointer.
 * The transform is written straight to the world group on the next frame, so
 * panning never re-renders React. `skip` names elements whose pointer-down
 * should not start a drag (states, edges, nodes).
 */
export function useCamera(skip: string, start = { x: 30, y: 30, k: 0.65 }) {
  const svg = useRef<SVGSVGElement>(null),
    world = useRef<SVGGElement>(null),
    camera = useRef({ ...start }),
    frame = useRef(0),
    moved = useRef(false),
    drag = useRef<{ x: number; y: number; cx: number; cy: number } | null>(null);

  function apply() {
    const c = camera.current;
    world.current?.setAttribute("transform", `translate(${c.x},${c.y}) scale(${c.k})`);
  }
  function paint() {
    cancelAnimationFrame(frame.current);
    frame.current = requestAnimationFrame(apply);
  }
  function zoom(factor: number) {
    camera.current.k = Math.max(0.12, Math.min(3, camera.current.k * factor));
    paint();
  }
  /** Centre a box in the view, at most 1.3x; `top` leaves room for the crumbs. */
  function fitBox(b: Box, top = 20) {
    const r = svg.current?.getBoundingClientRect();
    if (!r || !b.w || !b.h) return;
    const k = Math.min(1.3, (r.width - 60) / b.w, (r.height - 100) / b.h);
    camera.current = { k, x: (r.width - b.w * k) / 2 - b.x * k, y: (r.height - b.h * k) / 2 - b.y * k - top };
    paint();
  }

  // Opening or resizing the left pane moves the view's left edge. Pan by the
  // same amount so the drawing stays put on screen, as it does for the right
  // and bottom panes, which only move edges the camera is not anchored to.
  useEffect(() => {
    const el = svg.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    let left = el.getBoundingClientRect().left;
    const observer = new ResizeObserver(() => {
      const now = el.getBoundingClientRect().left;
      if (now !== left) {
        camera.current.x -= now - left;
        left = now;
        // Now, not on the next frame: observers run after layout and before
        // paint, so the drawing never shows one frame out of place.
        cancelAnimationFrame(frame.current);
        apply();
      }
    });
    observer.observe(el);
    return () => {
      observer.disconnect();
      cancelAnimationFrame(frame.current);
    };
  }, []);

  const handlers = {
    onPointerDown(e: PointerEvent<SVGSVGElement>) {
      if ((e.target as Element).closest(skip)) return;
      moved.current = false;
      e.currentTarget.setPointerCapture(e.pointerId);
      drag.current = { x: e.clientX, y: e.clientY, cx: camera.current.x, cy: camera.current.y };
    },
    onPointerMove(e: PointerEvent<SVGSVGElement>) {
      const d = drag.current;
      if (!d) return;
      moved.current ||= Math.abs(e.clientX - d.x) + Math.abs(e.clientY - d.y) > 4;
      camera.current.x = d.cx + e.clientX - d.x;
      camera.current.y = d.cy + e.clientY - d.y;
      paint();
    },
    onPointerUp() {
      drag.current = null;
    },
    onWheel(e: WheelEvent<SVGSVGElement>) {
      const r = e.currentTarget.getBoundingClientRect(),
        c = camera.current,
        k = Math.min(3, Math.max(0.12, c.k * Math.exp(-e.deltaY * 0.0015))),
        q = k / c.k,
        px = e.clientX - r.left,
        py = e.clientY - r.top;
      camera.current = { x: px - (px - c.x) * q, y: py - (py - c.y) * q, k };
      paint();
    },
  };
  return { svg, world, moved, zoom, fitBox, handlers, start };
}
