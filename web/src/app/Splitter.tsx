import { useEffect, useRef, useState } from "react";
import type { RefObject } from "react";
import { clampSplit, INITIAL_SPLIT, splitBounds } from "./split";

/** The range announced before the panes are first measured. */
const UNMEASURED = { minimum: 24, maximum: 76 };

export function Splitter({
  host,
  value,
  onChange,
}: {
  readonly host: RefObject<HTMLDivElement | null>;
  readonly value: number;
  readonly onChange: (value: number) => void;
}) {
  const drag = useRef<{ x: number; value: number } | null>(null);
  const [bounds, setBounds] = useState(UNMEASURED);
  useEffect(() => {
    const panel = host.current;
    if (!panel) return;
    const observer = new ResizeObserver(() => {
      const width = paneWidth(panel);
      if (width > 0) setBounds(splitBounds(width));
    });
    observer.observe(panel);
    return () => observer.disconnect();
  }, [host]);

  function adjust(start: number, delta: number) {
    const width = paneWidth(host.current);
    if (width > 0) onChange(clampSplit(start + (delta * 100) / width, width));
  }
  return (
    <div
      className="splitter"
      role="separator"
      tabIndex={0}
      aria-label="Resize review pane"
      aria-orientation="vertical"
      aria-valuemin={Math.round(bounds.minimum)}
      aria-valuemax={Math.round(bounds.maximum)}
      aria-valuenow={Math.round(value)}
      title="Drag to resize · Arrow keys adjust · Double-click restores 50/50"
      onDoubleClick={() => onChange(INITIAL_SPLIT)}
      onPointerDown={(event) => {
        if (event.button !== 0 || !event.isPrimary) return;
        event.preventDefault();
        drag.current = { x: event.clientX, value };
        event.currentTarget.setPointerCapture(event.pointerId);
      }}
      onPointerMove={(event) => {
        if (drag.current && event.currentTarget.hasPointerCapture(event.pointerId)) {
          adjust(drag.current.value, event.clientX - drag.current.x);
        }
      }}
      onLostPointerCapture={() => {
        drag.current = null;
      }}
      onKeyDown={(event) => {
        const step = event.shiftKey ? 50 : 20;
        if (event.key === "ArrowLeft") adjust(value, -step);
        else if (event.key === "ArrowRight") adjust(value, step);
        else if (event.key === "Home") adjust(value, -10_000);
        else if (event.key === "End") adjust(value, 10_000);
        else return;
        event.preventDefault();
      }}
    />
  );
}

/** The panes' width the split is a share of: without the padding at their end. */
function paneWidth(panel: HTMLDivElement | null) {
  if (!panel) return 0;
  return panel.clientWidth - Number.parseFloat(getComputedStyle(panel).paddingInlineEnd);
}
