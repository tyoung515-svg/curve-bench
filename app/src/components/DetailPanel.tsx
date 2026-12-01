// The modal shell for the Monitor detail views: Esc and the close button close it, focus goes into
// it on open and back to what had it before on close, Tab stays inside, the page behind does not scroll.

import { useEffect, useId, useRef, type ReactNode } from "react";

export const RANGES: { id: string; label: string; ms: number | null }[] = [
  { id: "1", label: "1 min", ms: 60_000 },
  { id: "5", label: "5 min", ms: 300_000 },
  { id: "all", label: "10 min", ms: null },
];

const FOCUSABLE = 'button:not([disabled]), [href], input:not([disabled]), select:not([disabled]), [tabindex]:not([tabindex="-1"])';

export function DetailPanel({
  title,
  subtitle,
  range,
  onRange,
  extra,
  onClose,
  children,
}: {
  title: string;
  subtitle?: string;
  range: string;
  onRange: (id: string) => void;
  /** Extra controls in the header (a toggle). */
  extra?: ReactNode;
  onClose: () => void;
  children: ReactNode;
}) {
  const titleId = useId();
  const box = useRef<HTMLDivElement>(null);
  const closeBtn = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    const before = document.activeElement as HTMLElement | null;
    const overflow = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    closeBtn.current?.focus();
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        onClose();
      } else if (e.key === "Tab" && box.current) {
        const items = [...box.current.querySelectorAll<HTMLElement>(FOCUSABLE)];
        if (!items.length) return;
        const first = items[0];
        const last = items[items.length - 1];
        const active = document.activeElement;
        if (!box.current.contains(active)) {
          e.preventDefault();
          first.focus();
        } else if (e.shiftKey && active === first) {
          e.preventDefault();
          last.focus();
        } else if (!e.shiftKey && active === last) {
          e.preventDefault();
          first.focus();
        }
      }
    };
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("keydown", onKey);
      document.body.style.overflow = overflow;
      if (before && document.contains(before)) before.focus();
    };
    // onClose is a stable store call; the effect is about mount and unmount
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  return (
    <div className="modal-back" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div className="modal" role="dialog" aria-modal="true" aria-labelledby={titleId} ref={box}>
        <header className="modal-h">
          <h2 id={titleId}>{title}</h2>
          {subtitle && <span className="modal-sub">{subtitle}</span>}
          <div className="spacer" />
          {extra}
          <div role="group" aria-label="Time range" className="range">
            {RANGES.map((r) => (
              <button key={r.id} type="button" className="cb-btn cb-seg cb-mini" aria-pressed={range === r.id} onClick={() => onRange(r.id)}>
                {r.label}
              </button>
            ))}
          </div>
          <button type="button" className="cb-btn" ref={closeBtn} onClick={onClose}>
            Close
          </button>
        </header>
        <div className="modal-body">{children}</div>
      </div>
    </div>
  );
}
