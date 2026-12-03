import { useState } from "react";
import { Loading, Tag, Unavailable } from "../components/Ui";
import { dayTime } from "../lib/format";
import { groupTests } from "../lib/soak";
import { activeRun, currentProfileId, startRun, stopRun, useStore } from "../lib/store";
import type { LedgerRow, Recipe, RunProgress, TestDef } from "../lib/types";
import { LlmBenchCard } from "./LlmBenchCard";
import { SoakCard } from "./SoakCard";

/** Copy for the built-in tests. The contract has no description field yet. */
const TEST_INFO: Record<string, { desc: string; scope: string }> = {
  catch: {
    desc: "Loads one core at a time (full, burst, light tick, rest) and writes a breadcrumb to disk every second. If the PC freezes without an error, the last line names the core.",
    scope: "All cores, one at a time",
  },
  screen: {
    desc: "A short heavy load per core with a result check. Finds a badly unstable core in minutes; a clean pass is not proof of stability.",
    scope: "All cores, short",
  },
  idle: {
    desc: "Short bursts then drops to idle, over and over, so cores keep crossing the low Curve Shaper bands, where a tune can freeze.",
    scope: "All cores, repeating",
  },
  probe: {
    desc: "Runs every core alone under the same load on both of its threads and records its clock, VID and power, so cores can be compared like for like. Feeds the Core headroom tile on Monitor, where you can also pick the load: spin (default), heavy, or low (the power plan's maximum processor state capped while it runs, then put back). Not destructive.",
    scope: "All cores, one at a time",
  },
  vmap: {
    desc: "Samples voltage, clock and temperature at idle, bursty, 1 to 4 thread and all-core load, to show which Shaper band each load lands in.",
    scope: "4 load levels",
  },
};

function scopeOf(def: TestDef): string {
  const parts: string[] = [];
  const p = def.params ?? {};
  if (p.cores) parts.push(p.cores.default === "all" || p.cores.default === undefined ? "All cores" : `Cores ${JSON.stringify(p.cores.default)}`);
  if (p.rounds?.default !== undefined) parts.push(`${p.rounds.default} rounds`);
  if (p.minutes?.default !== undefined) parts.push(`${p.minutes.default} min`);
  return parts.length ? parts.join(" · ") : (TEST_INFO[def.id]?.scope ?? "Default settings");
}

const norm = (s: unknown): string => String(s ?? "").trim().toLowerCase();

function lastRunFor(runs: LedgerRow[], names: string[]): LedgerRow | undefined {
  const want = names.map(norm);
  return runs.find((r) => want.includes(norm(r.data.bench)));
}

function resultTag(result: unknown): string {
  const r = norm(result);
  if (r === "pass" || r === "passed") return "tag tag-ok";
  if (r === "fail" || r === "failed") return "tag tag-fail";
  return "tag tag-warn";
}

function lastText(row: LedgerRow | undefined): string {
  if (!row) return "no runs recorded";
  const res = row.data.result ? String(row.data.result) : "";
  const note = row.data.note ? ` · ${String(row.data.note)}` : "";
  return `${row.profile ?? "?"} · ${dayTime(row.ts)}${res ? ` · ${res}` : ""}${note}`;
}

function BuiltinCard({
  def,
  runs,
  live,
  anyRunning,
  onRun,
}: {
  def: TestDef;
  runs: LedgerRow[];
  live: RunProgress | undefined;
  anyRunning: boolean;
  onRun: (id: string, name: string) => void;
}) {
  const info = TEST_INFO[def.id];
  const running = live?.state === "running";
  return (
    <article className="card">
      <div className="card-h">
        <h3>{def.name}</h3>
        <div className="spacer" style={{ flexBasis: 8 }} />
        <span className={running ? "tag tag-warn" : "tag"}>{running ? "running" : "ready"}</span>
      </div>
      <p>{info?.desc ?? "A built-in test."}</p>
      <div className="kv-line">
        <span>Scope</span>
        <span>{scopeOf(def)}</span>
      </div>
      <div className="kv-line">
        <span>Last run</span>
        <span>{lastText(lastRunFor(runs, [def.name, def.id]))}</span>
      </div>
      {running && live && (
        <>
          <div className="progress" role="progressbar" aria-label={`${def.name} progress`} aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(live.pct)}>
            <div style={{ width: `${live.pct}%` }} />
          </div>
          <div className="crumb">{live.crumb || `${Math.round(live.pct)} %`}</div>
        </>
      )}
      <div className="btn-row">
        <button
          type="button"
          className="cb-btn cb-primary"
          disabled={anyRunning}
          title={anyRunning && !running ? "Another test is running. Only one test runs at a time." : undefined}
          onClick={() => onRun(def.id, def.name)}
        >
          {running ? "Running…" : "Run"}
        </button>
        {running && live && (
          <button type="button" className="cb-btn" onClick={() => void stopRun(live.run_id)}>
            Stop
          </button>
        )}
      </div>
    </article>
  );
}

/** Tools people commonly want wired. They show as "not wired" until a recipe for them exists. */
const SUGGESTED = [
  { name: "Cinebench R23", match: "cinebench r23", hint: "multi-core, 3 runs" },
  { name: "Cinebench 2026", match: "cinebench 2026", hint: "multi-core, 3 runs" },
  { name: "TestMem5", match: "testmem5", hint: "for the Memory tab" },
];

export function Bench() {
  const tests = useStore((s) => s.tests);
  const allRuns = useStore((s) => s.runs);
  const runs = allRuns.slice(0, 30);
  const ledgerError = useStore((s) => s.ledgerError);
  const progress = useStore((s) => s.progress);
  const mode = useStore((s) => s.prefs.mode);
  const profile = useStore(currentProfileId);
  const running = useStore(activeRun);
  const [ask, setAsk] = useState<{ id: string; name: string; params?: Record<string, unknown>; what?: string } | null>(null);
  const [wire, setWire] = useState<string | null>(null);

  const request = (id: string, name: string, params?: Record<string, unknown>, what?: string) => {
    if (mode === "approve") setAsk({ id, name, params, what });
    else void startRun(id, params);
  };
  const liveFor = (testId: string): RunProgress | undefined => {
    let best: RunProgress | undefined;
    for (const p of Object.values(progress)) if (p.test === testId && p.state === "running") best = p;
    return best;
  };
  const modeName = mode === "yolo" ? "YOLO" : mode === "auto" ? "Auto" : "Approve";

  const builtin = tests.data?.builtin ?? [];
  const groups = groupTests(builtin);
  const recipes: Recipe[] = tests.data?.recipes ?? [];
  const suggestions = SUGGESTED.filter((s) => !recipes.some((r) => norm(r.tool).includes(s.match) || norm(r.id).includes(s.match.replace(/\s+/g, "-"))));

  return (
    <div className="page" style={{ gap: 18 }}>
      <div className="page-h">
        <h1>Bench</h1>
        <span className="note" style={{ fontSize: 13 }}>
          Every run is logged to the ledger against the profile it ran on. Starting a test follows the agent mode ({modeName}).
        </span>
      </div>

      {ask && (
        <section className="approval" aria-label="Approval" role="alertdialog" aria-labelledby="ask-title">
          <strong id="ask-title" style={{ fontWeight: 600 }}>
            Approve mode: start “{ask.name}”{profile ? ` on ${profile}` : ""}{ask.what ? `, ${ask.what}` : ""}?
          </strong>
          <span className="grow">The agent asks before every test in Approve mode. Auto and YOLO start it straight away.</span>
          <button
            type="button"
            className="cb-btn cb-primary"
            onClick={() => {
              const { id, params } = ask;
              setAsk(null);
              void startRun(id, params);
            }}
          >
            Start
          </button>
          <button type="button" className="cb-btn" onClick={() => setAsk(null)}>
            Not now
          </button>
        </section>
      )}

      <section aria-label="LLM bench" style={{ display: "flex", flexDirection: "column", gap: 10 }}>
        <div className="panel-h" style={{ alignItems: "baseline" }}>
          <h2>AI workload</h2>
          <span className="note">How fast this PC runs a language model: the score for AI tuning. See docs/LLM-BENCH.md to link your own models.</span>
        </div>
        <LlmBenchCard />
      </section>

      <section aria-label="Built-in tests" style={{ display: "flex", flexDirection: "column", gap: 10 }}>
        <div className="panel-h" style={{ alignItems: "baseline" }}>
          <h2>Built-in tests</h2>
          <span className="note">These catch faults and name cores. Real stress validation stays with the external tools below.</span>
        </div>
        {!tests.loaded && <Loading what="tests" />}
        {tests.error && <Unavailable what="Test list" reason={tests.error} />}
        <div className="cards">
          {groups.quick.map((d) => (
            <BuiltinCard key={d.id} def={d} runs={allRuns} live={liveFor(d.id)} anyRunning={running !== null} onRun={(id, name) => request(id, name)} />
          ))}
        </div>
      </section>

      {groups.soak.length > 0 && (
        <section aria-label="Overnight soaks" style={{ display: "flex", flexDirection: "column", gap: 10 }}>
          <div className="panel-h" style={{ alignItems: "baseline" }}>
            <h2>Overnight soaks</h2>
            <span className="note">Long runs for faults that show up at idle and light load. The PC is kept awake while one runs (the screen may turn off). Each cycle is logged to disk, so after a freeze the last line says what was running.</span>
          </div>
          <div className="cards soak-cards">
            {groups.soak.map((d) => (
              <SoakCard key={d.id} def={d} runs={allRuns} recipes={recipes} live={liveFor(d.id)} anyRunning={running !== null} onRun={request} />
            ))}
          </div>
        </section>
      )}

      <section aria-label="Memory" style={{ display: "flex", flexDirection: "column", gap: 10 }}>
        <div className="panel-h" style={{ alignItems: "baseline" }}>
          <h2>Memory</h2>
        </div>
        {groups.memory.length > 0 ? (
          <div className="cards">
            {groups.memory.map((d) => (
              <BuiltinCard key={d.id} def={d} runs={allRuns} live={liveFor(d.id)} anyRunning={running !== null} onRun={(id, name) => request(id, name)} />
            ))}
          </div>
        ) : (
          <div className="panel soak-memory">
            <p>Memory tests come with the RAM work (TestMem5-style recipes, DIMM-temperature-guarded soaks).</p>
          </div>
        )}
      </section>

      <section className="panel" aria-label="External tools">
        <div className="panel-h" style={{ alignItems: "baseline" }}>
          <h2>External tools</h2>
          <span className="note">The agent wires each tool with a recipe: how to launch it, where its log is, what pass and fail look like.</span>
        </div>
        <div className="scroll-x">
          <table>
            <thead>
              <tr>
                <th scope="col">Tool</th>
                <th scope="col">Status</th>
                <th scope="col">Recipe</th>
                <th scope="col">Last result</th>
                <th scope="col">
                  <span className="sr-only">Action</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {recipes.map((r) => {
                const approved = Boolean(r.approved_by);
                return (
                  <tr key={r.id}>
                    <td style={{ fontWeight: 500 }}>{r.tool}</td>
                    <td>
                      <span className={approved ? "tag tag-ok" : "tag tag-warn"} title={approved ? `Approved by ${r.approved_by}` : "The helper only runs approved recipes"}>
                        {approved ? "wired" : "needs approval"}
                      </span>
                    </td>
                    <td className="mono note">{r.id}</td>
                    <td className="note" style={{ fontSize: 13 }}>
                      {lastText(lastRunFor(allRuns, [r.tool, r.id]))}
                    </td>
                    <td style={{ textAlign: "right" }} className="nowrap">
                      <button
                        type="button"
                        className="cb-btn"
                        disabled={!approved || running !== null}
                        title={!approved ? "This recipe is not approved yet." : running ? "Another test is running." : undefined}
                        onClick={() => request(r.id, r.tool)}
                      >
                        Run
                      </button>
                    </td>
                  </tr>
                );
              })}
              {suggestions.map((s) => (
                <tr key={s.name}>
                  <td style={{ fontWeight: 500 }}>{s.name}</td>
                  <td>
                    <span className="tag tag-off">not wired</span>
                  </td>
                  <td className="mono note">–</td>
                  <td className="note" style={{ fontSize: 13 }}>
                    {s.hint}
                  </td>
                  <td style={{ textAlign: "right" }} className="nowrap">
                    <button type="button" className="cb-btn" aria-expanded={wire === s.name} onClick={() => setWire(wire === s.name ? null : s.name)}>
                      Ask agent to wire
                    </button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
        {wire && (
          <div className="wire-box" role="note">
            <div className="panel-h">
              <strong style={{ fontWeight: 600 }}>{wire}: coming with the agent</strong>
              <Tag kind="tag-warn">not in v1</Tag>
            </div>
            <p style={{ color: "var(--text-2)", fontSize: 13 }}>
              Wiring a new tool (finding it on this PC, writing its recipe and saving it) is the agent's job, and the agent arrives in a later version. Until then, recipes are JSON files
              the helper reads from <span className="mono">%ProgramData%\CurveBench\recipes\</span>, and the helper only runs a recipe once it is approved.
            </p>
            <div className="btn-row">
              <button type="button" className="cb-btn" onClick={() => setWire(null)}>
                Close
              </button>
            </div>
          </div>
        )}
      </section>

      <section className="panel" aria-label="Recent runs">
        <h2 style={{ fontSize: 15, fontWeight: 600 }}>Recent runs</h2>
        {ledgerError && <Unavailable what="Run history" reason={ledgerError} />}
        {!ledgerError && runs.length === 0 && <p className="empty">No runs in the ledger yet.</p>}
        {runs.length > 0 && (
          <div className="scroll-x">
            <table>
              <thead>
                <tr>
                  <th scope="col">When</th>
                  <th scope="col">Profile</th>
                  <th scope="col">Test</th>
                  <th scope="col">Result</th>
                  <th scope="col">Notes</th>
                </tr>
              </thead>
              <tbody>
                {runs.map((r) => (
                  <tr key={r.id}>
                    <td className="mono nowrap" style={{ fontSize: 12 }}>
                      {dayTime(r.ts)}
                    </td>
                    <td className="mono">{r.profile ?? "–"}</td>
                    <td>{String(r.data.bench ?? "–")}</td>
                    <td>{r.data.result ? <span className={resultTag(r.data.result)}>{String(r.data.result)}</span> : "–"}</td>
                    <td className="note" style={{ fontSize: 13 }}>
                      {String(r.data.note ?? "")}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </section>
    </div>
  );
}
