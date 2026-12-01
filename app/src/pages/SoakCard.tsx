import { useEffect, useId, useState } from "react";
import { dayTime, shortTime } from "../lib/format";
import {
  clockDuration,
  durationText,
  endText,
  formFields,
  formProblem,
  initialForm,
  limitsOf,
  liveOf,
  phaseName,
  soakEnd,
  soakParams,
  summaryLines,
  summaryOf,
  type SoakForm,
} from "../lib/soak";
import { stopRun } from "../lib/store";
import type { LedgerRow, Recipe, RunProgress, TestDef } from "../lib/types";
import "./soak.css";

/** Copy for the three soaks. The contract has no description field (see ui-contract-requests.md). */
const SOAK_INFO: Record<string, { desc: string; round: string }> = {
  soak_light: {
    desc: "Catch rounds on every core, then plain idle, again and again until the stop time. Built for freezes that come at idle or light load with no WHEA entry: the last line on disk names what was running.",
    round: "Catch rounds per cycle",
  },
  soak_idle: {
    desc: "Idle-transition rounds (short bursts, then idle, per core), then plain idle, again and again. Keeps every core crossing the low Curve Shaper bands all night.",
    round: "Idle-transition rounds per cycle",
  },
  soak_heavy: {
    desc: "Runs an approved external recipe (CoreCycler, y-cruncher) again and again until the stop time, with the same log and summary. For errors that only show after hours of all-core load.",
    round: "",
  },
};

const norm = (s: unknown): string => String(s ?? "").trim().toLowerCase();

/** The clock, refreshed twice a minute: the "ends at" line follows it. */
function useNow(ms = 30_000): Date {
  const [now, setNow] = useState(() => new Date());
  useEffect(() => {
    const t = setInterval(() => setNow(new Date()), ms);
    return () => clearInterval(t);
  }, [ms]);
  return now;
}

function lastRun(runs: LedgerRow[], def: TestDef): LedgerRow | undefined {
  const want = [def.name, def.id].map(norm);
  return runs.find((r) => want.includes(norm(r.data.bench)));
}

function resultTag(result: unknown): string {
  const r = norm(result);
  if (r === "pass" || r === "passed") return "tag tag-ok";
  if (r === "fail" || r === "failed") return "tag tag-fail";
  return "tag tag-warn";
}

function LastRun({ row }: { row: LedgerRow | undefined }) {
  if (!row) return <div className="soak-last note">No runs recorded.</div>;
  const s = summaryOf(row);
  const froze = row.data.interrupted === true;
  const res = row.data.result ? String(row.data.result) : "";
  return (
    <div className="soak-last" aria-label="Last run">
      <div className="soak-last-h">
        <span className="note">Last run</span>
        <span className="mono note">
          {row.profile ?? "?"} · {dayTime(row.ts)}
        </span>
        {res && <span className={resultTag(res)}>{res}</span>}
        {froze && <span className="tag tag-fail">froze</span>}
      </div>
      {s ? (
        <ul className="soak-lines">
          {summaryLines(s).map((l, i) => (
            <li key={i}>{l}</li>
          ))}
        </ul>
      ) : (
        <p className="note">{String(row.data.note ?? "")}</p>
      )}
      {froze && (
        <p className="soak-froze">
          {String(row.data.note ?? "").split(":")[0]}.
          {typeof row.data.last_crumb_at === "string" && <> Last line written at {shortTime(row.data.last_crumb_at)}.</>}
          {typeof row.data.unclean_shutdown_at === "string" && <> Unclean shutdown logged at {shortTime(row.data.unclean_shutdown_at)}.</>}
        </p>
      )}
    </div>
  );
}

export function SoakCard({
  def,
  runs,
  recipes,
  live,
  anyRunning,
  onRun,
}: {
  def: TestDef;
  runs: LedgerRow[];
  recipes: Recipe[];
  live: RunProgress | undefined;
  anyRunning: boolean;
  onRun: (id: string, name: string, params: Record<string, unknown>, what: string) => void;
}) {
  const uid = useId();
  const info = SOAK_INFO[def.id];
  const fields = formFields(def);
  const now = useNow();
  const [form, setForm] = useState<SoakForm>(() => initialForm(def, new Date()));
  const set = (patch: Partial<SoakForm>) => setForm((f) => ({ ...f, ...patch }));
  const running = live?.state === "running";
  const approved = recipes.filter((r) => Boolean(r.approved_by));
  // the recipe picked, else the only approved one (nothing to choose between)
  const recipe = fields.recipe ? (approved.find((r) => r.id === form.recipe)?.id ?? (approved.length === 1 ? approved[0].id : "")) : "";
  const f: SoakForm = { ...form, recipe };
  const problem = formProblem(def, f, now);
  const when = soakEnd(now, f.mode === "until" ? f.until : null, f.hours);
  const progress = liveOf(live);
  const roundsLim = fields.rounds ? limitsOf(def, fields.rounds, { min: 1, max: 8 }) : null;
  const idleLim = limitsOf(def, "idle_min", { min: 5, max: 120 });
  const id = (k: string) => `${uid}-${k}`;
  const num = (v: string): number => (v.trim() === "" ? NaN : Number(v));

  return (
    <article className="card soak-card" aria-label={def.name}>
      <div className="card-h">
        <h3>{def.name}</h3>
        <div className="spacer" style={{ flexBasis: 8 }} />
        <span className={running ? "tag tag-warn" : "tag"}>{running ? "running" : "ready"}</span>
      </div>
      <p>{info?.desc ?? "An overnight soak."}</p>

      {!running && (
        <div className="soak-form" role="group" aria-label={`${def.name} settings`}>
          <div className="soak-row">
            <div className="seg" role="radiogroup" aria-label="How long it runs">
              <button type="button" role="radio" aria-checked={f.mode === "until"} className={f.mode === "until" ? "on" : ""} onClick={() => set({ mode: "until" })}>
                Stop at
              </button>
              <button type="button" role="radio" aria-checked={f.mode === "hours"} className={f.mode === "hours" ? "on" : ""} onClick={() => set({ mode: "hours" })}>
                Run for
              </button>
            </div>
            {f.mode === "until" ? (
              <>
                <label className="sr-only" htmlFor={id("until")}>
                  Stop time
                </label>
                <input
                  id={id("until")}
                  className="soak-in soak-time"
                  type="text"
                  inputMode="numeric"
                  autoComplete="off"
                  spellCheck={false}
                  maxLength={5}
                  placeholder="HH:MM"
                  aria-describedby={id("end")}
                  value={f.until}
                  onChange={(e) => set({ until: e.target.value })}
                />
                <span className="note">24-hour</span>
              </>
            ) : (
              <>
                <label className="sr-only" htmlFor={id("hours")}>
                  Hours
                </label>
                <input id={id("hours")} className="soak-in soak-num" type="number" min={1} max={16} step={1} value={Number.isNaN(f.hours) ? "" : f.hours} onChange={(e) => set({ hours: num(e.target.value) })} />
                <span className="note">hours</span>
              </>
            )}
          </div>
          <p id={id("end")} className={problem ? "soak-end soak-bad" : "soak-end"} role="status">
            {problem ?? (
              <>
                Ends at <strong>{endText(when.end, now)}</strong>, {durationText(when.seconds)} from now.
              </>
            )}
          </p>
          {roundsLim && (
            <div className="soak-row">
              <label className="soak-label" htmlFor={id("rounds")}>
                {info?.round ?? "Rounds per cycle"}
              </label>
              <input id={id("rounds")} className="soak-in soak-num" type="number" min={roundsLim.min} max={roundsLim.max} step={1} value={Number.isNaN(f.rounds) ? "" : f.rounds} onChange={(e) => set({ rounds: num(e.target.value) })} />
            </div>
          )}
          {fields.idle && (
            <div className="soak-row">
              <label className="soak-label" htmlFor={id("idle")}>
                Idle between cycles (min)
              </label>
              <input id={id("idle")} className="soak-in soak-num" type="number" min={idleLim.min} max={idleLim.max} step={1} value={Number.isNaN(f.idleMin) ? "" : f.idleMin} onChange={(e) => set({ idleMin: num(e.target.value) })} />
            </div>
          )}
          {fields.recipe && (
            <div className="soak-row">
              <label className="soak-label" htmlFor={id("recipe")}>
                Recipe
              </label>
              <select id={id("recipe")} className="soak-in" value={recipe} disabled={approved.length === 0} onChange={(e) => set({ recipe: e.target.value })}>
                <option value="">{approved.length === 0 ? "No approved recipe" : "Pick a recipe"}</option>
                {approved.map((r) => (
                  <option key={r.id} value={r.id}>
                    {r.tool}
                  </option>
                ))}
              </select>
            </div>
          )}
          {fields.recipe && approved.length === 0 && <p className="note">Approve a recipe under External tools first; the helper only repeats approved ones.</p>}
          <label className="soak-check">
            <input type="checkbox" checked={f.stopOnWhea} onChange={(e) => set({ stopOnWhea: e.target.checked })} />
            Stop at the first WHEA event
          </label>
        </div>
      )}

      {running && live && (
        <div className="soak-live">
          <div className="progress" role="progressbar" aria-label={`${def.name} progress`} aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(live.pct)}>
            <div style={{ width: `${live.pct}%` }} />
          </div>
          {progress ? (
            <>
              <dl className="soak-stats">
                <div>
                  <dt>Cycle</dt>
                  <dd>{progress.cycle}</dd>
                </div>
                <div>
                  <dt>Phase</dt>
                  <dd>{phaseName(progress.phase)}</dd>
                </div>
                <div>
                  <dt>Elapsed</dt>
                  <dd className="mono">{clockDuration(progress.elapsed_s)}</dd>
                </div>
                <div>
                  <dt>Remaining</dt>
                  <dd className="mono">{clockDuration(progress.remaining_s)}</dd>
                </div>
              </dl>
              <div className="crumb">
                {progress.detail}
                {progress.ends_at && <> · ends {endText(new Date(progress.ends_at), now)}</>}
                {progress.whea > 0 && <> · WHEA {progress.whea}</>}
              </div>
            </>
          ) : (
            <div className="crumb">{live.crumb || `${Math.round(live.pct)} %`}</div>
          )}
        </div>
      )}

      <div className="btn-row">
        <button
          type="button"
          className="cb-btn cb-primary"
          disabled={anyRunning || problem !== null}
          title={anyRunning && !running ? "Another test is running. Only one test runs at a time." : (problem ?? undefined)}
          onClick={() => onRun(def.id, def.name, soakParams(def, f), `until ${endText(when.end, now)}`)}
        >
          {running ? "Running…" : "Start soak"}
        </button>
        {running && live && (
          <button type="button" className="cb-btn" onClick={() => void stopRun(live.run_id)}>
            Stop
          </button>
        )}
      </div>

      {!running && <LastRun row={lastRun(runs, def)} />}
    </article>
  );
}
