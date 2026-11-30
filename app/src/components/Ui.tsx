import type { ReactNode } from "react";

export const V1_WRITE_TIP = "Live writes arrive in the next version";

/** A button that is visibly disabled but still focusable, so its tooltip and reason can be reached. */
export function DisabledButton({ children, title, className = "cb-btn", label }: { children: ReactNode; title: string; className?: string; label?: string }) {
  return (
    <button type="button" className={className} aria-disabled="true" title={title} aria-label={label} onClick={(e) => e.preventDefault()}>
      {children}
    </button>
  );
}

export function Lamp({ level }: { level: "ok" | "warn" | "fail" }) {
  return <span className={`lamp lamp-${level}`} aria-hidden="true" />;
}

export function Tag({ children, kind = "", title }: { children: ReactNode; kind?: string; title?: string }) {
  return (
    <span className={`tag ${kind}`.trim()} title={title}>
      {children}
    </span>
  );
}

export function Loading({ what }: { what: string }) {
  return (
    <p className="empty" role="status">
      Loading {what}…
    </p>
  );
}

/** A section's data is missing: say why instead of showing zeros or nothing. */
export function Unavailable({ what, reason }: { what: string; reason: string }) {
  return (
    <div className="reason" role="status">
      <strong>{what}: not available.</strong> {reason}
    </div>
  );
}
