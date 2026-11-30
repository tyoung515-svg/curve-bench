import { clockTime, dayTime, newestFirst } from "../lib/format";
import { setUi, useStore } from "../lib/store";
import type { CbEvent } from "../lib/types";
import { Lamp } from "./Ui";

export function eventFacts(e: CbEvent): string {
  const parts: string[] = [];
  if (e.core !== undefined) parts.push(`Core ${e.core}`);
  if (e.bank !== undefined) parts.push(`bank ${e.bank}${e.bank_name ? `, ${e.bank_name}` : ""}`);
  if (e.status) parts.push(`status ${e.status}`);
  return parts.join(" · ");
}

function EventCard({ e }: { e: CbEvent }) {
  const facts = eventFacts(e);
  return (
    <div className="ev">
      <Lamp level={e.level} />
      <strong style={{ fontWeight: 600 }}>{e.title}</strong>
      <span className="mono note">{clockTime(e.ts)}</span>
      <span className="note-3">{dayTime(e.ts)}</span>
      <span className="detail">
        {facts && <span className="mono">{facts}. </span>}
        {e.detail}
      </span>
      <span className="note-3">{e.profile ? `Profile ${e.profile} · ` : ""}already in the ledger</span>
    </div>
  );
}

export function EventsDrawer() {
  const open = useStore((s) => s.ui.drawer);
  const cur = useStore((s) => s.eventsCur);
  const prev = useStore((s) => s.eventsPrev);
  const error = useStore((s) => s.eventsError);
  if (!open) return null;
  return (
    <section className="panel panel-strong drawer" aria-label="Events">
      <div className="panel-h">
        <h2>Events this boot</h2>
        <span className="note-3">Decoded from WHEA / Kernel-Power. Every event is logged to the ledger with the profile it happened on.</span>
        <div className="spacer" />
        <button type="button" className="cb-btn cb-mini" onClick={() => setUi({ drawer: false })}>
          Close
        </button>
      </div>
      {error && (
        <p className="reason" role="status">
          Could not read events: {error}
        </p>
      )}
      {!error && cur.length === 0 && <p style={{ color: "var(--text-2)" }}>No events this boot. The light stays green.</p>}
      {newestFirst(cur).map((e) => (
        <EventCard key={e.id} e={e} />
      ))}
      {prev.length > 0 && (
        <details>
          <summary style={{ cursor: "pointer", color: "var(--text-2)" }}>Previous boot ({prev.length})</summary>
          <div style={{ display: "flex", flexDirection: "column", gap: 8, marginTop: 8 }}>
            {newestFirst(prev).map((e) => (
              <EventCard key={e.id} e={e} />
            ))}
          </div>
        </details>
      )}
    </section>
  );
}
