// Core headroom tile: an estimate, per core, of how much VID room there is above the CCD's floor, so where a deeper CO is worth testing and
// where to leave things alone. The rules live in lib/score.ts (the margin), lib/compare.ts (this probe against the previous one) and
// lib/faultband.ts (where a fault happened on the Curve Shaper's axis); this file only shows them.

import { useMemo, useState, type CSSProperties } from "react";
import { compareProbes, NEAR_END_FRACTION, NEAR_END_MV_PER_STEP, previousProbes, profileCo, type CompareRow } from "../lib/compare";
import { BAND_NOTE, faultAdvice, faultBand } from "../lib/faultband";
import { dayTime, fx, signed } from "../lib/format";
import {
  ccdOf,
  collectErrors,
  LABEL_TEXT,
  LOAD_KINDS,
  LOAD_KIND_TEXT,
  loadKindOf,
  marginText,
  MAX_REASONS,
  pickProbe,
  scoreCores,
  suggestionText,
  VID_MISSING_TEXT,
  type CoreScore,
  type HeadroomLabel,
  type LoadKind,
  type ProbePick,
} from "../lib/score";
import { activeRun, currentProfileId, defaultParams, startRun, useStore } from "../lib/store";
import { idleOffsets } from "../lib/tune";
import type { ShaperGrid } from "../lib/types";

const TAG: Record<HeadroomLabel, string> = { candidate: "tag tag-ok", hold: "tag tag-warn", nodata: "tag tag-off" };

/** The tag on a core card: the steps it suggests, or hold / no data. */
const tagText = (c: CoreScore): string => (c.label === "candidate" ? `${c.steps} step${c.steps === 1 ? "" : "s"}` : LABEL_TEXT[c.label]);

function probeMinutes(secsPerCore: number, cores: number): number {
  // 4 s rest plus the load, per core (contract: Core probe)
  return Math.max(1, Math.round(((4 + secsPerCore) * cores) / 60));
}

const LOAD_HELP: Record<LoadKind, string> = {
  spin: "The pinned spin on both threads of the core: what every probe did so far.",
  heavy: "An AVX2/FMA loop that draws more power per core, so clock stretching can show.",
  low: "The spin with the power plan's maximum processor state capped, so the cores sit in a low frequency band. The cap is put back when the probe ends.",
};

function ProbeStart({ label, profile }: { label: string; profile: string | null }) {
  const mode = useStore((s) => s.prefs.mode);
  const tests = useStore((s) => s.tests);
  const running = useStore(activeRun);
  const [ask, setAsk] = useState(false);
  const [load, setLoad] = useState<LoadKind>("spin");
  const def = tests.data?.builtin.find((t) => t.id === "probe");
  const has = def !== undefined;
  // an older helper has no load options: the probe is then a plain spin and the choice is not offered
  const options = (def?.params?.load?.options ?? []).filter((o): o is LoadKind => (LOAD_KINDS as readonly string[]).includes(o));
  const busy = running !== null;
  const why = !tests.loaded ? "Waiting for the helper's test list." : !has ? "This helper does not offer the core probe (it needs a 0.2 helper)." : busy ? "Another test is running. Only one test runs at a time." : undefined;
  const params = () => ({ ...defaultParams(def), ...(options.length ? { load } : {}) });
  const kindName = options.length ? ` with the ${load} load` : "";
  const request = () => {
    if (mode === "approve") setAsk(true);
    else void startRun("probe", params());
  };
  return (
    <>
      <div className="btn-row" style={{ alignItems: "center" }}>
        <button type="button" className="cb-btn cb-primary" disabled={!has || busy} aria-disabled={!has || busy} title={why} onClick={request}>
          {label}
        </button>
        {options.length > 0 && (
          <label className="hr-pick note-3" title={LOAD_HELP[load]}>
            Load
            <select className="hr-in" value={load} disabled={busy} onChange={(e) => setLoad(e.target.value as LoadKind)} aria-label="Probe load">
              {options.map((o) => (
                <option key={o} value={o}>
                  {LOAD_KIND_TEXT[o]}
                </option>
              ))}
            </select>
          </label>
        )}
        {why && <span className="note-3">{why}</span>}
      </div>
      {options.length > 0 && <div className="k">{LOAD_HELP[load]} Probes are only compared with probes of the same load.</div>}
      {ask && (
        <section className="approval" aria-label="Approval" role="alertdialog" aria-labelledby="probe-ask">
          <strong id="probe-ask" style={{ fontWeight: 600 }}>
            Approve mode: start “Core probe”{kindName}
            {profile ? ` on ${profile}` : ""}?
          </strong>
          <span className="grow">
            The agent asks before every test in Approve mode. Auto and YOLO start it straight away.
            {load === "low" && " The low load changes the power plan's maximum processor state for the length of the run and puts it back."}
          </span>
          <button
            type="button"
            className="cb-btn cb-primary"
            onClick={() => {
              setAsk(false);
              void startRun("probe", params());
            }}
          >
            Start
          </button>
          <button type="button" className="cb-btn" onClick={() => setAsk(false)}>
            Not now
          </button>
        </section>
      )}
    </>
  );
}

function ProbeProgress() {
  const p = useStore((s) => {
    for (const x of Object.values(s.progress)) if (x.test === "probe" && x.state === "running") return x;
    return null;
  });
  if (!p) return null;
  return (
    <div>
      <div className="progress" role="progressbar" aria-label="Core probe progress" aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(p.pct)}>
        <div style={{ width: `${p.pct}%` }} />
      </div>
      <div className="crumb">{p.crumb || `${Math.round(p.pct)} %`}</div>
    </div>
  );
}

function Num({ k, v }: { k: string; v: string | null }) {
  if (v === null) return null;
  return (
    <div>
      <div className="k">{k}</div>
      <div className="mono">{v}</div>
    </div>
  );
}

/** Idle offset (CO + Curve Shaper Min / Low) now and after the suggested step. Null when the Shaper cannot be read. */
function IdleOffsetLine({ c, shaper }: { c: CoreScore; shaper: ShaperGrid | null }) {
  const now = idleOffsets(c.co, shaper);
  if (!now.min && !now.low) return null;
  const after = c.suggestedCo !== null ? idleOffsets(c.suggestedCo, shaper) : null;
  const row = (name: string, o: typeof now.min) =>
    o && (
      <span key={name}>
        {name} {signed(c.co!)} {o.shaper >= 0 ? "+" : "−"} {Math.abs(o.shaper)} = <strong>{signed(o.total)}</strong>
      </span>
    );
  return (
    <div className="hr-idle">
      <div className="k">Idle offset (CO + Curve Shaper, low temperature)</div>
      <div className="mono">
        {row("Min", now.min)}
        {now.min && now.low ? "  ·  " : ""}
        {row("Low", now.low)}
      </div>
      {c.steps > 0 && after && (
        <div className="k">
          At the suggested CO {signed(c.suggestedCo!)} it would be {[after.min && `Min ${signed(after.min.total)}`, after.low && `Low ${signed(after.low.total)}`].filter(Boolean).join(" and ")}. Raising the Shaper&apos;s Min and Low rows by {c.steps} keeps it where it is, and costs almost
          nothing at light load.
        </div>
      )}
    </div>
  );
}

function CoreDetail({ c, coSource, shaper }: { c: CoreScore; coSource: string | null; shaper: ShaperGrid | null }) {
  const p = c.probe;
  const history = useStore((s) => s.history);
  const runs = useStore((s) => s.runs);
  const last = c.errors.last;
  const band = useMemo(() => (last && last.kind === "whea" ? faultBand(last.ts, history, runs, "whea_corrected") : null), [last, history, runs]);
  return (
    <div className="hr-detail" role="region" aria-label={`Core ${c.core} reasons`}>
      <div className="hr-detail-h">
        <strong>Core {c.core}</strong>
        <span className="note-3">CCD{c.ccd}</span>
        <span className={TAG[c.label]}>{tagText(c)}</span>
        <span className="mono">{marginText(c)}</span>
        <span className="mono note-3">{c.score === null ? "no score" : `score ${c.score} / 100`}</span>
      </div>
      <ul className="hr-reasons">
        {c.reasons.map((r, i) => (
          <li key={i} data-tone={r.tone}>
            <span className="hr-mark" aria-hidden="true">
              {r.tone === "good" ? "+" : r.tone === "bad" ? "−" : "·"}
            </span>
            <span>
              <span className="sr-only">{r.tone === "good" ? "In its favour: " : r.tone === "bad" ? "Against: " : "Note: "}</span>
              {r.text}
            </span>
          </li>
        ))}
      </ul>
      {c.notes.some((n) => !c.reasons.some((r) => r.text === n)) && (
        <ul className="hr-reasons" aria-label="Not judged">
          {c.notes
            .filter((n) => !c.reasons.some((r) => r.text === n))
            .map((n, i) => (
              <li key={i} data-tone="info">
                <span className="hr-mark" aria-hidden="true">
                  ·
                </span>
                <span>
                  <span className="sr-only">Note: </span>
                  {n}
                </span>
              </li>
            ))}
        </ul>
      )}
      {last && last.kind === "whea" && band && (
        <div className="hr-fault" role="note" aria-label={`Last fault of core ${c.core}`}>
          <div className="hr-fault-h">
            <span className="k">Last WHEA, {dayTime(last.ts)}</span>
            <span className={band.kind === "unknown" ? "tag tag-off" : band.kind === "high" ? "tag tag-fail" : "tag tag-warn"}>{band.label}</span>
          </div>
          <div>{faultAdvice(band, { core: c.core, co: c.co })}</div>
          <div className="k">
            {band.detail}. {BAND_NOTE}
          </div>
        </div>
      )}
      <IdleOffsetLine c={c} shaper={shaper} />
      <div className="hr-nums">
        <Num k="Margin over the floor" v={c.marginMv !== null ? `${c.marginMv > 0 ? "+" : ""}${c.marginMv} mV` : null} />
        <Num k={c.floor ? `CCD${c.ccd} floor (core ${c.floor.core}${c.floor.edge ? ", known edge" : ""})` : "CCD floor"} v={c.floor ? `${fx(c.floor.vid, 3)} V` : null} />
        <Num k="Suggestion" v={c.label === "candidate" ? suggestionText(c) : null} />
        {p && (
          <>
            <Num k="VID" v={p.vid_v !== undefined ? `${fx(p.vid_v, 3)} V` : null} />
            <Num k="Effective clock" v={p.eff_mhz !== undefined ? `${Math.round(p.eff_mhz)} MHz` : null} />
            <Num k="Reported clock" v={p.clock_mhz !== undefined ? `${Math.round(p.clock_mhz)} MHz` : null} />
            <Num k="Gap" v={c.gapPct !== null ? `${fx(c.gapPct, 1)} %` : null} />
            <Num k="Power" v={p.power_w !== undefined ? `${fx(p.power_w, 1)} W` : null} />
            <Num k="CCD temp (not scored)" v={p.ccd_temp_c !== undefined ? `${fx(p.ccd_temp_c, 1)} °C` : null} />
          </>
        )}
        <Num k={`CO${coSource ? ` (${coSource})` : ""}`} v={c.co !== null ? signed(c.co) : null} />
        <Num k="Errors" v={c.errors.count ? `${c.errors.whea ? `${c.errors.whea} WHEA` : ""}${c.errors.whea && c.errors.testFail ? ", " : ""}${c.errors.testFail ? `${c.errors.testFail} failed test` : ""}` : "none recorded"} />
      </div>
    </div>
  );
}

// ---------- probe compare ----------

const dMv = (n: number | null): string => (n === null ? "–" : n === 0 ? "0 mV" : `${n < 0 ? "−" : "+"}${Math.abs(n)} mV`);
const dW = (n: number | null): string => (n === null ? "–" : n === 0 ? "0.0 W" : `${n < 0 ? "−" : "+"}${Math.abs(n).toFixed(1)} W`);
const perStep = (n: number | null): string => (n === null ? "–" : `${n < 0 ? "−" : ""}${Math.abs(n).toFixed(1)}`);

function CompareTable({ rows, title }: { rows: CompareRow[]; title: string | null }) {
  return (
    <table className="hr-cmp">
      <thead>
        <tr>
          <th scope="col">{title ?? "Core"}</th>
          <th scope="col">CO</th>
          <th scope="col" title="VID now minus VID then, at the same load and clock">
            ΔVID
          </th>
          <th scope="col" title="mV of VID dropped per CO step deeper. A core that drops barely anything is near the end of its CO.">
            mV / step
          </th>
          <th scope="col">ΔPower</th>
          <th scope="col" className="hr-cmp-flag">
            Flag
          </th>
        </tr>
      </thead>
      <tbody>
        {rows.map((r) => (
          <tr key={r.core} data-flag={r.nearEnd || r.stretch === "appeared" ? "bad" : undefined}>
            <th scope="row" className="mono">
              C{r.core}
            </th>
            <td className="mono">{r.coPrev !== null && r.coCur !== null ? (r.dCo === 0 ? signed(r.coCur) : `${signed(r.coPrev)} → ${signed(r.coCur)}`) : "–"}</td>
            <td className="mono">{dMv(r.dVidMv)}</td>
            <td className="mono">{perStep(r.mvPerStep)}</td>
            <td className="mono">{dW(r.dPowerW)}</td>
            <td className="hr-cmp-flag">
              {r.nearEnd && <span className="tag tag-warn">near the end of CO</span>}
              {r.stretch === "appeared" && <span className="tag tag-fail">stretching appeared</span>}
              {r.stretch === "both" && <span className="tag tag-warn">stretching, as before</span>}
              {r.stretch === "cleared" && <span className="tag tag-ok">stretching gone</span>}
            </td>
          </tr>
        ))}
      </tbody>
    </table>
  );
}

function CompareSection({ pick, coreCount, ccdCount }: { pick: ProbePick; coreCount: number; ccdCount: number }) {
  const runs = useStore((s) => s.runs);
  const profiles = useStore((s) => s.profiles);
  const profile = useStore(currentProfileId);
  const liveCo = useStore((s) => s.live.data?.co ?? s.bios.data?.co ?? null);
  const [prevId, setPrevId] = useState<string | null>(null);
  const candidates = useMemo(() => previousProbes(runs, pick), [runs, pick]);
  const prev = candidates.find((c) => c.row.id === prevId) ?? candidates[0] ?? null;
  const curName = pick.row.profile ?? pick.probe.profile ?? null;
  const prevName = prev ? (prev.row.profile ?? prev.probe.profile ?? null) : null;
  // the CO of each probe's profile from the ledger's profile rows; the probe on the profile in force falls back to the CO read from the CPU
  const curCo = profileCo(profiles, curName) ?? (curName !== null && curName === profile ? liveCo : null);
  const prevCo = profileCo(profiles, prevName);
  const cmp = useMemo(() => (prev ? compareProbes(pick, prev, curCo, prevCo) : null), [pick, prev, curCo, prevCo]);
  const kind = loadKindOf(pick.probe);

  if (!prev || !cmp) {
    return (
      <p className="k" style={{ lineHeight: 1.5 }}>
        No earlier {LOAD_KIND_TEXT[kind].toLowerCase()} probe to compare with. Run one on the next CO profile and the cores will be compared here: the VID each one dropped per CO step, the power, and whether stretching appeared.
      </p>
    );
  }
  const groups: CompareRow[][] = [];
  for (const r of cmp.rows) (groups[ccdOf(r.core, coreCount, ccdCount)] ??= []).push(r);
  const named = (n: string | null) => n ?? "an unnamed profile";
  const headline = [
    cmp.medianMvPerStep !== null ? `median ${perStep(cmp.medianMvPerStep)} mV per CO step` : null,
    cmp.nearEnd.length ? `${cmp.nearEnd.length} near the end of CO (${cmp.nearEnd.map((c) => `C${c}`).join(", ")})` : null,
    cmp.stretchAppeared.length ? `stretching appeared on ${cmp.stretchAppeared.map((c) => `C${c}`).join(", ")}` : null,
  ].filter(Boolean);
  return (
    <details className="hr-compare" open>
      <summary>
        Compare with the previous probe: {named(cmp.prev.profile)} → {named(cmp.cur.profile)}
        {headline.length ? ` · ${headline.join(" · ")}` : ""}
      </summary>
      <div className="hr-cmp-bar">
        <label className="note-3 hr-pick">
          Previous probe
          <select className="hr-in" value={prev.row.id} onChange={(e) => setPrevId(e.target.value)} aria-label="Previous probe to compare with">
            {candidates.map((c) => (
              <option key={c.row.id} value={c.row.id}>
                {c.row.profile ?? c.probe.profile ?? "?"} · {dayTime(c.row.ts)}
              </option>
            ))}
          </select>
        </label>
        <span className="note-3">
          {LOAD_KIND_TEXT[cmp.kind]} load on both: probes are only compared like with like. VID is read at the same load and clock; ΔCO is the change between the two profiles.
        </span>
      </div>
      {cmp.notes.map((n, i) => (
        <div key={i} className="k" style={{ color: "var(--amber-text)" }}>
          {n}
        </div>
      ))}
      <div className="hr-cmp-grid">
        {groups.map((rows, k) => (rows ? <CompareTable key={k} rows={rows} title={groups.length > 1 ? `CCD${k}` : null} /> : null))}
      </div>
      <div className="k">
        mV / step is the VID the core dropped per CO step. A core near the end of its CO drops under {NEAR_END_MV_PER_STEP} mV per step or under {Math.round(NEAR_END_FRACTION * 100)} % of what the median core drops: more negative counts no longer lower the voltage it asks for.
      </div>
    </details>
  );
}

// ---------- the tile ----------

export function HeadroomTile() {
  const runs = useStore((s) => s.runs);
  const profile = useStore(currentProfileId);
  const sys = useStore((s) => s.sysinfo.data);
  const live = useStore((s) => s.live.data);
  const bios = useStore((s) => s.bios.data);
  const cur = useStore((s) => s.eventsCur);
  const prev = useStore((s) => s.eventsPrev);
  const ledgerEvents = useStore((s) => s.ledgerEvents);
  const tests = useStore((s) => s.tests.data);
  const [sel, setSel] = useState<number | null>(null);
  const [kindSel, setKindSel] = useState<LoadKind | null>(null);

  const { pick, others, kinds } = useMemo(() => pickProbe(runs, profile, kindSel), [runs, profile, kindSel]);
  const errors = useMemo(() => collectErrors(cur, prev, ledgerEvents), [cur, prev, ledgerEvents]);
  const liveCo = live?.co ?? null;
  const co = liveCo ?? bios?.co ?? null;
  const coSource = liveCo ? "live" : bios?.co ? "BIOS" : null;
  const shaper = live?.shaper ?? bios?.shaper ?? null;
  const coreCount = sys?.cpu.cores ?? pick?.probe.cores.length ?? co?.length ?? 0;
  const ccdCount = sys?.cpu.ccds ?? 1;
  const scores = useMemo(() => scoreCores({ probe: pick?.probe ?? null, coreCount, ccdCount, co, errors, profile }), [pick, coreCount, ccdCount, co, errors, profile]);

  if (!pick) {
    const def = tests?.builtin.find((t) => t.id === "probe");
    const secs = typeof def?.params?.seconds_per_core?.default === "number" ? (def.params.seconds_per_core.default as number) : 15;
    const mins = coreCount ? probeMinutes(secs, coreCount) : null;
    const bad = scores.filter((s) => s.errors.count > 0);
    return (
      <>
        <p className="empty" style={{ fontSize: 14, color: "var(--text-2)" }}>
          {kinds.length > 0 && kindSel !== null
            ? `No ${LOAD_KIND_TEXT[kindSel].toLowerCase()} probe for profile ${profile ?? "(none yet)"} yet. There are probes with another load (${kinds.map((k) => LOAD_KIND_TEXT[k].toLowerCase()).join(", ")}); probes are only compared like with like.`
            : `No core probe for profile ${profile ?? "(none yet)"} yet, so there is nothing to compare the cores with.`}
          {kinds.length === 0 && others.length > 0 && ` There are probes for ${others.join(", ")}, but those were taken on other settings.`}
        </p>
        {kinds.length > 0 && kindSel !== null && (
          <div className="btn-row">
            <button type="button" className="cb-btn cb-mini" onClick={() => setKindSel(null)}>
              Show the newest probe
            </button>
          </div>
        )}
        <p className="k" style={{ lineHeight: 1.5 }}>
          The probe runs every core alone under the same load on both of its threads{mins ? ` (about ${mins} min)` : ""} and records its clock, voltage request and power. This tile then takes the lowest VID of each CCD as its floor (the core with a WHEA as the
          known edge, when there is one), says how many mV above it every core asks for, and suggests a CO step where there is room. It is an estimate, not proof of stability.
        </p>
        <ProbeProgress />
        <ProbeStart label="Run the core probe" profile={profile} />
        {bad.length > 0 && (
          <p className="k" style={{ color: "var(--amber-text)" }}>
            Error history already on record: {bad.map((s) => `core ${s.core} (${s.errors.count} error${s.errors.count > 1 ? "s" : ""}, last ${dayTime(s.errors.last!.ts)})`).join(" · ")}. Those cores are on hold whatever a probe says.
          </p>
        )}
      </>
    );
  }

  const counts = { two: 0, one: 0, hold: 0, nodata: 0 };
  for (const s of scores) {
    if (s.label === "candidate") counts[s.steps === 2 ? "two" : "one"]++;
    else counts[s.label]++;
  }
  const byCcd: CoreScore[][] = [];
  for (const s of scores) (byCcd[s.ccd] ??= []).push(s);
  const chosen = sel !== null ? scores.find((s) => s.core === sel) : undefined;
  const vidMissing = pick.probe.cores.length > 0 && pick.probe.cores.every((c) => c.vid_v === undefined);
  const gapUnjudged = pick.probe.cores.length > 0 && pick.probe.cores.every((c) => c.usage_min_pct === undefined);
  const kind = loadKindOf(pick.probe);
  const kindsInOrder = LOAD_KINDS.filter((k) => kinds.includes(k));
  const anySteps = scores.some((s) => s.steps > 0);

  return (
    <>
      <div className="hr-head">
        <span className="note-3">
          VID margin above each CCD&apos;s floor, from the core probe of {dayTime(pick.row.ts)} on {pick.row.profile ?? "an unnamed profile"} ({pick.probe.secs_per_core} s per core, {pick.probe.load || "single thread"}), the CO{" "}
          {coSource ? `read ${coSource === "live" ? "live" : "from the BIOS"}` : "(not readable)"} and the recorded errors. Near the floor = hold; a large margin = room for a more negative CO; a WHEA always holds. It points at where to test next. It is not proof of
          stability.
        </span>
        <div className="hr-counts" aria-label="Summary">
          <span className="tag tag-ok">{counts.two} × 2 steps</span>
          <span className="tag tag-ok">{counts.one} × 1 step</span>
          <span className="tag tag-warn">{counts.hold} hold</span>
          <span className="tag tag-off">{counts.nodata} no data</span>
        </div>
      </div>
      {kindsInOrder.length > 1 && (
        <div className="hr-kinds" role="group" aria-label="Probe load">
          <span className="note-3">Probe load</span>
          {kindsInOrder.map((k) => (
            <button key={k} type="button" className="cb-btn cb-seg cb-mini" aria-pressed={kind === k} onClick={() => setKindSel(k)}>
              {LOAD_KIND_TEXT[k]}
            </button>
          ))}
          <span className="note-3">Probes of different loads are never mixed.</span>
        </div>
      )}
      <ProbeProgress />
      {(vidMissing || gapUnjudged) && (
        <div className="k" style={{ lineHeight: 1.5 }}>
          {vidMissing && <div>{VID_MISSING_TEXT}: without a VID nothing ranks the cores.</div>}
          {gapUnjudged && <div>Clock stretching is not judged: this probe has no usage for the less busy thread (can&apos;t judge with one thread idle). Run the probe again.</div>}
        </div>
      )}
      {byCcd.map((cores, k) => (
        <div key={k} className="hr-ccd">
          {byCcd.length > 1 && (
            <div className="k">
              CCD{k}
              {cores[0].floor ? ` · floor ${fx(cores[0].floor.vid, 3)} V (core ${cores[0].floor.core}${cores[0].floor.edge ? ", known edge" : ", lowest VID"})` : ""}
            </div>
          )}
          <div className="hr-grid" style={{ "--n": cores.length } as CSSProperties}>
            {cores.map((c) => (
              <button
                key={c.core}
                type="button"
                className="hr-core"
                data-label={c.label}
                aria-pressed={sel === c.core}
                aria-label={`Core ${c.core}: ${marginText(c)}, ${tagText(c)}${c.score !== null ? `, score ${c.score}` : ""}`}
                title={c.reasons.map((r) => r.text).join("\n")}
                onClick={() => setSel(sel === c.core ? null : c.core)}
              >
                <span className="hr-top">
                  <span className="mono hr-name">C{c.core}</span>
                  <span className="mono hr-score" title="Score 0 to 100: the margin, nudged by the clock and the power">
                    {c.score ?? "–"}
                  </span>
                </span>
                <span className="hr-margin">
                  <span className="mono hr-mv">{c.marginMv === null ? (c.vidMissing ? "no VID" : "–") : c.floor && c.floor.core === c.core ? "floor" : `${c.marginMv > 0 ? "+" : c.marginMv < 0 ? "−" : ""}${Math.abs(c.marginMv)} mV`}</span>
                  <span className="note-3">{c.marginMv === null ? (c.vidMissing ? "" : "not compared") : c.floor && c.floor.core === c.core ? (c.floor.edge ? "known edge" : "lowest VID") : c.marginMv < 0 ? "under the edge" : "over floor"}</span>
                </span>
                <span className="mono hr-num">
                  {c.probe?.eff_mhz !== undefined ? `${Math.round(c.probe.eff_mhz)} MHz` : ""}
                  {c.probe?.vid_v !== undefined ? ` · ${fx(c.probe.vid_v, 3)} V` : ""}
                </span>
                <span className="hr-bar" aria-hidden="true">
                  <i style={{ width: `${c.score ?? 0}%` }} />
                </span>
                <span className="hr-bot">
                  <span className={TAG[c.label]}>{tagText(c)}</span>
                  <span className="mono hr-co">{c.co !== null ? (c.suggestedCo !== null ? `CO ${signed(c.co)} → ${signed(c.suggestedCo)}` : `CO ${signed(c.co)}`) : ""}</span>
                </span>
                {c.errors.count > 0 && <span className="hr-err hr-err-red">{c.errors.whea ? "WHEA" : "failed"} ×{c.errors.count}</span>}
                {c.stretching && c.errors.count === 0 && <span className="hr-err">stretching</span>}
                {c.paced && c.errors.count === 0 && <span className="hr-err" title="The CO is already the deepest in its CCD: one step at a time">paced</span>}
              </button>
            ))}
          </div>
        </div>
      ))}
      {anySteps && (
        <div className="k" style={{ lineHeight: 1.5 }}>
          If you take these steps, raise the Curve Shaper&apos;s Min and Low rows by the same amount: a core&apos;s idle offset is its CO plus the Shaper there, so it stays where it is, and the low bands cost almost nothing.
        </div>
      )}
      {chosen ? <CoreDetail c={chosen} coSource={coSource} shaper={shaper} /> : <div className="k">Click a core to see the {MAX_REASONS} things that drove its score. Hover shows them too.</div>}
      <CompareSection pick={pick} coreCount={coreCount} ccdCount={ccdCount} />
      <ProbeStart label="Run the probe again" profile={profile} />
    </>
  );
}
