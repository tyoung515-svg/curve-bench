// Ledger tab (Preview, read-only): every row newest first with filters, the timeline of CPU profiles and memory boots, runs with their
// result and WHEA lines, events, retag corrections, a detail panel with the raw JSON, and export of the filtered rows.

import { useMemo, useState } from "react";
import { Tag, Unavailable } from "../components/Ui";
import { dayTime, shortTime } from "../lib/format";
import { cpuTimeline, inEffectAt, isRetag, memoryTimeline, retagsOf, type TimelineEntry } from "../lib/ledgerview";
import { exportJson, filterRows, NO_FILTER, profileNames, rowProfile, summarize, wheaFor, type LedgerFilter } from "../lib/ledgertab";
import { nowTs } from "../lib/memledger";
import { showNotice } from "../lib/store";
import type { LedgerRow } from "../lib/types";
import { useLedgerRows } from "./Memory";
import "./mem.css";

const PAGE = 200;

function Lane({ label, tl, now, mem, onPick }: { label: string; tl: TimelineEntry[]; now: TimelineEntry | null; mem?: boolean; onPick: (id: string) => void }) {
  return (
    <div className="tl-lane">
      <span className="k">{label}</span>
      <div className="tl-items">
        {tl.length === 0 && <span className="k">none</span>}
        {tl.map((e) => (
          <button
            key={e.row.id}
            type="button"
            className={`tl-item ${mem ? "mem" : ""} ${now?.row.id === e.row.id ? "now" : ""}`}
            onClick={() => onPick(e.row.id)}
            title={`${e.row.id}, in effect from ${dayTime(new Date(e.at).toISOString())}${now?.row.id === e.row.id ? " (now)" : ""}`}
          >
            <strong>{e.name}</strong> <span className="k">{dayTime(new Date(e.at).toISOString())}</span>
          </button>
        ))}
      </div>
    </div>
  );
}

const LEVEL_TAG: Record<string, string> = { ok: "tag-ok", warn: "tag-warn", fail: "tag-fail", dim: "tag-dim" };

function download(name: string, text: string): boolean {
  try {
    const url = URL.createObjectURL(new Blob([text], { type: "application/json" }));
    const a = document.createElement("a");
    a.href = url;
    a.download = name;
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 5000);
    return true;
  } catch {
    return false;
  }
}

function Detail({ row, events, retags }: { row: LedgerRow; events: LedgerRow[]; retags: ReturnType<typeof retagsOf> }) {
  const sm = summarize(row);
  const whea = wheaFor(row, events);
  const rt = retags.get(row.id);
  const co = row.data.co_check as { status?: string; profile_row?: string; diffs?: { core: number; profile: number; live: number }[]; reason?: string } | undefined;
  const [copied, setCopied] = useState(false);
  const json = JSON.stringify(row, null, 2);
  return (
    <section className="panel" aria-labelledby="led-detail-h">
      <div className="panel-h">
        <h2 id="led-detail-h">{sm.title}</h2>
        <span className="k mono">{row.id}</span>
      </div>
      <div className="kv-line">
        <span>When</span>
        <span>{dayTime(row.ts)}</span>
      </div>
      <div className="kv-line">
        <span>Kind</span>
        <span>{row.kind}</span>
      </div>
      <div className="kv-line">
        <span>Profile</span>
        <span>
          {rowProfile(row, retags) ?? "—"}
          {rt && ` (written as ${row.profile ?? "untagged"}, corrected ${dayTime(rt.row.ts)}${rt.reason ? `: ${rt.reason}` : ""})`}
        </span>
      </div>
      {co && (
        <div className="kv-line">
          <span>Curve Optimizer at the run</span>
          <span className={co.status === "differs" ? "mem-warn" : co.status === "match" ? "mem-ok" : "k"}>
            {co.status === "match"
              ? `matches ${co.profile_row ?? "the profile"}`
              : co.status === "differs"
                ? `differs from ${co.profile_row ?? "the profile"}: ${(co.diffs ?? []).map((x) => `core ${x.core} ${x.profile} → ${x.live}`).join(", ")}`
                : `not checked${co.reason ? `: ${co.reason}` : ""}`}
          </span>
        </div>
      )}
      {row.kind === "run" && (
        <div className="kv-line">
          <span>WHEA during the run</span>
          <span>{whea.length ? whea.map((e) => `${shortTime(String(e.data.ts ?? e.ts))} ${String(e.data.title ?? e.data.kind)}${e.data.core != null ? ` (core ${String(e.data.core)})` : ""}`).join("; ") : "none in the ledger"}</span>
        </div>
      )}
      {isRetag(row) && <p className="k">A correction row: the run it names keeps its original row; the Ledger and the history count it under the new profile.</p>}
      <div className="mem-actions">
        <button
          type="button"
          className="cb-btn cb-mini"
          onClick={() => {
            void navigator.clipboard?.writeText(json).then(
              () => setCopied(true),
              () => showNotice("Could not copy to the clipboard."),
            );
          }}
        >
          {copied ? "Copied" : "Copy JSON"}
        </button>
      </div>
      <pre className="led-json" aria-label="Raw row">
        {json}
      </pre>
    </section>
  );
}

export function Ledger() {
  const { rows, error, reload } = useLedgerRows();
  const [f, setF] = useState<LedgerFilter>(NO_FILTER);
  const [sel, setSel] = useState<string | null>(null);
  const [shown, setShown] = useState(PAGE);
  const all = rows ?? [];
  const retags = useMemo(() => retagsOf(all), [all]);
  const events = useMemo(() => all.filter((r) => r.kind === "event"), [all]);
  const list = useMemo(() => filterRows(all, f, retags), [all, f, retags]);
  const names = useMemo(() => profileNames(all, retags), [all, retags]);
  const cpu = useMemo(() => cpuTimeline(all), [all]);
  const mem = useMemo(() => memoryTimeline(all), [all]);
  const now = Date.now();
  const selRow = all.find((r) => r.id === sel) ?? null;
  const set = (patch: Partial<LedgerFilter>) => {
    setF({ ...f, ...patch });
    setShown(PAGE);
  };

  return (
    <div className="page" style={{ gap: 18 }}>
      <div className="page-h">
        <h1>Ledger</h1>
        <span className="preview-badge">Preview</span>
        <span className="k">Read-only. Every run, event and profile benchd has written, newest first. Rows are never changed: a correction is a new row.</span>
      </div>
      {error && <Unavailable what="The ledger" reason={error} />}
      {!rows && !error && <p className="empty">Loading the ledger…</p>}
      {rows && (
        <>
          <section className="panel" aria-labelledby="led-tl-h">
            <div className="panel-h">
              <h2 id="led-tl-h">Timeline</h2>
              <span className="k">Profiles in effect, oldest first. Planned and draft rows are not on it; memory boots have their own lane.</span>
            </div>
            <div className="tl">
              <Lane label="CPU" tl={cpu} now={inEffectAt(cpu, now)} onPick={setSel} />
              <Lane label="Memory" tl={mem} now={inEffectAt(mem, now)} mem onPick={setSel} />
            </div>
          </section>
          <div className="cols">
            <div className="col-main" style={{ display: "flex", flexDirection: "column", gap: 16 }}>
              <section className="panel" aria-labelledby="led-rows-h">
                <div className="panel-h">
                  <h2 id="led-rows-h">Rows</h2>
                  <span className="k">
                    {list.length} of {all.length}
                  </span>
                </div>
                <div className="led-filters">
                  <label>
                    Kind
                    <select className="hr-in" value={f.kind} onChange={(e) => set({ kind: e.target.value as LedgerFilter["kind"] })}>
                      <option value="">all</option>
                      <option value="run">runs</option>
                      <option value="event">events</option>
                      <option value="profile">profiles</option>
                    </select>
                  </label>
                  <label>
                    Profile
                    <select className="hr-in" value={f.profile} onChange={(e) => set({ profile: e.target.value })}>
                      <option value="">all</option>
                      {names.map((n) => (
                        <option key={n} value={n}>
                          {n}
                        </option>
                      ))}
                    </select>
                  </label>
                  <label>
                    Domain
                    <select className="hr-in" value={f.domain} onChange={(e) => set({ domain: e.target.value as LedgerFilter["domain"] })}>
                      <option value="">all</option>
                      <option value="cpu">CPU</option>
                      <option value="memory">memory</option>
                    </select>
                  </label>
                  <label>
                    From
                    <input className="hr-in" type="date" value={f.from} onChange={(e) => set({ from: e.target.value })} />
                  </label>
                  <label>
                    To
                    <input className="hr-in" type="date" value={f.to} onChange={(e) => set({ to: e.target.value })} />
                  </label>
                  <button type="button" className="cb-btn cb-mini" onClick={() => set(NO_FILTER)} disabled={JSON.stringify(f) === JSON.stringify(NO_FILTER)}>
                    Clear
                  </button>
                  <span style={{ flex: 1 }} />
                  <button
                    type="button"
                    className="cb-btn cb-mini"
                    onClick={() => {
                      const ok = download(`curve-bench-ledger-${nowTs().slice(0, 10)}.json`, exportJson(list, f, nowTs()));
                      if (!ok) showNotice("The download did not start. Use Copy JSON instead.");
                    }}
                  >
                    Export {list.length} as JSON
                  </button>
                  <button
                    type="button"
                    className="cb-btn cb-mini"
                    onClick={() =>
                      void navigator.clipboard?.writeText(exportJson(list, f, nowTs())).then(
                        () => showNotice(`${list.length} rows copied as JSON.`),
                        () => showNotice("Could not copy to the clipboard."),
                      )
                    }
                  >
                    Copy JSON
                  </button>
                  <button type="button" className="cb-btn cb-mini" onClick={() => void reload()}>
                    Reload
                  </button>
                </div>
                <div className="sheet-wrap">
                  <table className="led-rows">
                    <thead>
                      <tr>
                        <th>When</th>
                        <th className="hide-narrow">Kind</th>
                        <th>Profile</th>
                        <th>What</th>
                      </tr>
                    </thead>
                    <tbody>
                      {list.slice(0, shown).map((r) => {
                        const sm = summarize(r);
                        const rt = retags.get(r.id);
                        const whea = r.kind === "run" ? wheaFor(r, events) : [];
                        return (
                          <tr
                            key={r.id}
                            className={sel === r.id ? "sel" : ""}
                            onClick={() => setSel(r.id)}
                            tabIndex={0}
                            onKeyDown={(e) => {
                              if (e.key === "Enter" || e.key === " ") {
                                e.preventDefault();
                                setSel(r.id);
                              }
                            }}
                            aria-selected={sel === r.id}
                          >
                            <td className="when">{dayTime(r.ts)}</td>
                            <td className="hide-narrow">{r.kind}</td>
                            <td>
                              {rowProfile(r, retags) ?? "—"}
                              {rt && (
                                <div className="led-sub nw" title={rt.reason}>
                                  was {r.profile ?? "untagged"}
                                </div>
                              )}
                            </td>
                            <td className="led-sum">
                              <span>{sm.title}</span> {sm.level && LEVEL_TAG[sm.level] ? <Tag kind={LEVEL_TAG[sm.level]}>{sm.level === "dim" ? "not in effect" : sm.level}</Tag> : null}
                              {sm.sub && <div className="led-sub">{sm.sub}</div>}
                              {whea.map((e) => (
                                <div key={e.id} className="led-sub mem-bad">
                                  {shortTime(String(e.data.ts ?? e.ts))} {String(e.data.title ?? e.data.kind)}
                                </div>
                              ))}
                            </td>
                          </tr>
                        );
                      })}
                    </tbody>
                  </table>
                </div>
                {list.length > shown && (
                  <button type="button" className="cb-btn" onClick={() => setShown(shown + PAGE)}>
                    Show {Math.min(PAGE, list.length - shown)} more
                  </button>
                )}
              </section>
            </div>
            <div className="col-side">
              {selRow ? (
                <Detail row={selRow} events={events} retags={retags} />
              ) : (
                <section className="panel">
                  <p className="k">Pick a row or a timeline entry to see it in full.</p>
                </section>
              )}
            </div>
          </div>
        </>
      )}
    </div>
  );
}
