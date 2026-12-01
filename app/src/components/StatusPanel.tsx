import { useEffect, useMemo, useState } from "react";
import { inTauri } from "../lib/rpc";
import { HWINFO_NOTE, HWINFO_STEPS, SHORT_NAME, helperComponent, lampLabel, lampState, mergeStatus, recheckMessage, showHwinfoFix, sinceText, stateWord, summarize } from "../lib/status";
import { refreshStatus, retryConnection, setUi, useStore } from "../lib/store";
import type { StatusComponent } from "../lib/types";

/** The seven connection lamps, helper first. Computed in the component from the store's fields (selectors must not build new objects). */
export function useStatusList(): StatusComponent[] {
  const backend = useStore((s) => s.backend);
  const benchd = useStore((s) => s.status);
  const since = useStore((s) => s.helperSince);
  return useMemo(() => mergeStatus(helperComponent(backend, since ?? undefined), benchd, backend.state === "connected"), [backend, benchd, since]);
}

/** A row of small lamps in the title bar, next to the error light. Any of them opens the status panel. */
export function StatusLamps() {
  const list = useStatusList();
  const open = useStore((s) => s.ui.status);
  return (
    <div className="slamps" role="group" aria-label="Connection status">
      {list.map((c) => (
        <button
          key={c.id}
          type="button"
          className="slamp"
          aria-label={lampLabel(c)}
          title={`${lampLabel(c)} Click for details.`}
          aria-expanded={open}
          aria-controls="status-panel"
          onClick={() => setUi({ status: !open })}
        >
          <span className={`lamp lamp-sm lamp-${lampState(c.state)}`} aria-hidden="true" />
          <span className="slamp-name" aria-hidden="true">
            {SHORT_NAME[c.id] ?? c.id}
          </span>
        </button>
      ))}
    </div>
  );
}

/**
 * The guided way to switch HWiNFO's shared memory back on. HWiNFO keeps the tick-box itself and the free version switches it off after 12 hours;
 * a restart does not bring it back (see docs/CONTRACTS.md, "HWiNFO sharing after 12 hours"), so Curve Bench does not restart, close or edit HWiNFO.
 * Nothing in here acts on anything: "Check again" only asks the helper to look.
 */
function HwinfoGuide({ onCheck, busy, message, onClose }: { onCheck: () => void; busy: boolean; message: string | null; onClose: () => void }) {
  return (
    <div className="guide" role="group" aria-label="Switch HWiNFO shared memory back on">
      <strong>Switch HWiNFO's shared memory back on</strong>
      <ol>
        {HWINFO_STEPS.map((s) => (
          <li key={s}>{s}</li>
        ))}
      </ol>
      <p className="note-3">{HWINFO_NOTE}</p>
      <div className="btn-row">
        <button type="button" className="cb-btn cb-mini cb-primary" onClick={onCheck} disabled={busy}>
          {busy ? "Checking…" : "Check again"}
        </button>
        <button type="button" className="cb-btn cb-mini" onClick={onClose}>
          Close
        </button>
      </div>
      {message && (
        <p className="note" role="status">
          {message}
        </p>
      )}
    </div>
  );
}

export function StatusPanel() {
  const open = useStore((s) => s.ui.status);
  const list = useStatusList();
  const error = useStore((s) => s.statusError);
  const connected = useStore((s) => s.backend.state === "connected");
  const [busy, setBusy] = useState(false);
  const [guide, setGuide] = useState(false);
  /** "Check again" was pressed in the guide: the HWiNFO row then says what the CURRENT state is (never a message from an earlier look). */
  const [checked, setChecked] = useState(false);
  useEffect(() => {
    if (!open) {
      setGuide(false);
      setChecked(false);
    }
  }, [open]);
  if (!open) return null;
  const summary = summarize(list);
  const now = Date.now();

  async function check(fromGuide: boolean): Promise<void> {
    setBusy(true);
    await refreshStatus(true);
    setBusy(false);
    if (fromGuide) setChecked(true);
  }

  return (
    <section id="status-panel" className="panel panel-strong drawer" aria-label="Connection status">
      <div className="panel-h">
        <h2>Connections</h2>
        <span className={`tag tag-${summary.worst}`} role="status">
          {summary.text}
        </span>
        <div className="spacer" />
        <button type="button" className="cb-btn cb-mini" onClick={() => void check(false)} disabled={busy || !connected}>
          {busy ? "Checking…" : "Check again"}
        </button>
        <button type="button" className="cb-btn cb-mini" onClick={() => setUi({ status: false })}>
          Close
        </button>
      </div>
      {error && connected && (
        <p className="reason" role="status">
          Could not read the helper's connection status: {error}
        </p>
      )}
      <ul className="slist" aria-label="Connections">
        {list.map((c) => {
          const st = lampState(c.state);
          const fix = showHwinfoFix(c);
          return (
            <li key={c.id} className="srow" data-id={c.id} data-state={st}>
              <span className={`lamp lamp-${st}`} aria-hidden="true" />
              <strong className="sname">{c.label}</strong>
              <span className={`tag tag-${st}`}>{stateWord({ state: st, optional: false })}</span>
              {c.optional && (
                <span className="tag" title="Curve Bench works without it. Off is not a fault.">
                  optional
                </span>
              )}
              <span className="note-3 since">{sinceText(c.since, now)}</span>
              <span className="detail">{c.detail}</span>
              {c.id === "helper" && st === "fail" && (
                <div className="btn-row">
                  <button type="button" className="cb-btn cb-mini" onClick={() => void retryConnection()} disabled={!inTauri()}>
                    Retry now
                  </button>
                </div>
              )}
              {fix && (
                <div className="btn-row">
                  <button type="button" className="cb-btn cb-mini" aria-expanded={guide} onClick={() => setGuide(!guide)}>
                    {guide ? "Hide the steps" : "Switch HWiNFO sharing back on…"}
                  </button>
                </div>
              )}
              {fix && guide && <HwinfoGuide onCheck={() => void check(true)} busy={busy} message={checked ? recheckMessage(c) : null} onClose={() => setGuide(false)} />}
              {c.id === "hwinfo" && !fix && checked && c.state === "ok" && (
                <p className="note" role="status">
                  {recheckMessage(c)}
                </p>
              )}
            </li>
          );
        })}
      </ul>
    </section>
  );
}
