// Memory tab (Preview): step M1 and onward of memory tuning, with the web tool's method (lib/memrules.ts).
// See the plan, enter it in BIOS (the Next boot sheet), record the boot and check it against the plan, run the memory test, record the
// result with the DIMM temperature peak, get the next step. Everything is written to the ledger with `ledger.append` (CONTRACTS.md
// "Memory boots"); nothing is changed on the PC.

import { useCallback, useEffect, useMemo, useState } from "react";
import { Tag, Unavailable } from "../components/Ui";
import { dayTime, fx } from "../lib/format";
import { cpuTimeline, inEffectAt, profileName } from "../lib/ledgerview";
import {
  bootRow,
  bootToRecord,
  dimmPeaks,
  fieldLabel,
  kitRowOf,
  liveBoot,
  memEventRow,
  memFromRows,
  mismatches,
  nextBootId,
  nowTs,
  peakOf,
  plannedBoot,
  resultRows,
  testMem5Recipe,
  verdictOf,
  type LiveRead,
  type MemLedger,
  type Mismatch,
} from "../lib/memledger";
import {
  MEM_EV,
  MEM_KIND,
  MEM_PLAN,
  MEM_PLAN_OUT,
  MEM_SRC,
  MEM_TEMP,
  MEM_TEXT,
  MemRules,
  MT,
  memLine,
  planCfg,
  planName,
  planOf,
  planSay,
  PLAN_ST,
  railStates,
  stepLines,
  volt,
  type Boot,
  type Kit,
  type PlanResult,
} from "../lib/memrules";
import { rpc } from "../lib/rpc";
import { activeRun, refreshStats, resetStats, showNotice, startRun, useStore } from "../lib/store";
import type { LedgerRow } from "../lib/types";
import "./mem.css";

// ---------- loading the ledger ----------

const ALL_ROWS = 5000;

export function useLedgerRows(): { rows: LedgerRow[] | null; error: string | null; reload: () => Promise<void> } {
  const [rows, setRows] = useState<LedgerRow[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const gen = useStore((s) => s.backend.generation);
  const reload = useCallback(async () => {
    try {
      const r = await rpc<{ rows: LedgerRow[] }>("ledger.query", { limit: ALL_ROWS });
      setRows(r.rows);
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, []);
  useEffect(() => {
    void reload();
  }, [reload, gen]);
  return { rows, error, reload };
}

async function append(row: LedgerRow): Promise<boolean> {
  try {
    await rpc<{ id: string }>("ledger.append", { row });
    return true;
  } catch (e) {
    showNotice(`Could not write to the ledger: ${e instanceof Error ? e.message : String(e)}`);
    return false;
  }
}

function Cites({ ids }: { ids: string[] | undefined }) {
  const list = (ids ?? []).filter((id) => MEM_SRC[id]);
  if (!list.length) return <span className="k">No source: this is the method's own choice.</span>;
  return (
    <div className="mem-src">
      {list.map((id) => (
        <span key={id}>
          <a href={MEM_SRC[id].url} target="_blank" rel="noopener noreferrer">
            {MEM_SRC[id].title}
          </a>
          {MEM_SRC[id].date ? ` (${MEM_SRC[id].date})` : ""} · {MEM_SRC[id].kind}
        </span>
      ))}
    </div>
  );
}

const RAIL_TAG: Record<string, [string, string]> = {
  ok: ["ok", "tag-ok"], caution: ["above advised", "tag-warn"], blocked: ["above ceiling", "tag-fail"], accepted: ["risk accepted", "tag-warn"], unknown: ["no limit known", ""], none: ["", ""],
};

// ---------- live panel ----------

function LiveRow({ label, value, hand, title }: { label: string; value: string | null; hand?: string; title?: string }) {
  return (
    <div className="row" title={title}>
      <span>{label}</span>
      {value !== null ? <span className="mono">{value}</span> : <span className="mem-hand">{hand ?? "from BIOS / enter by hand"}</span>}
    </div>
  );
}

function LivePanel({ live, last, m }: { live: LiveRead; last: Boot | undefined; m: MemLedger["state"] }) {
  const ix = useStore((s) => s.ix);
  const g = (id: string) => (ix[id] && Number.isFinite(ix[id].value) ? ix[id].value : null);
  const slots = Object.keys(ix)
    .map((id) => /^mem\.dimm\.([A-Z]\d+)\./.exec(id)?.[1])
    .filter((x): x is string => !!x)
    .filter((x, i, a) => a.indexOf(x) === i)
    .sort();
  const any = live.read.length > 0;
  const rs = railStates(m, live.boot.v ?? {});
  const railTag = (k: string) => {
    const x = rs.find((r) => r.r.k === k);
    const [txt, cls] = RAIL_TAG[x?.st ?? "none"];
    return txt ? (
      <Tag kind={cls} title={x?.lim.why}>
        {txt}
      </Tag>
    ) : null;
  };
  const bw = [g("mem.bw.read"), g("mem.bw.write")];
  const lastT = (k: string) => (last?.t?.[k] != null ? `${last.t[k]} in ${last.id}` : undefined);
  return (
    <section className="panel" aria-labelledby="mem-live-h">
      <div className="panel-h">
        <h2 id="mem-live-h">Live</h2>
        <span className="k">From HWiNFO through the helper. tREFI and the subtimings are not in HWiNFO: they come from the BIOS or ZenTimings.</span>
      </div>
      {!any && (
        <Unavailable
          what="Memory readings"
          reason="No memory clock, timings or DIMM rails. They come only from HWiNFO's shared memory (Settings > Shared Memory Support): start HWiNFO, or turn sharing back on (the free version stops after 12 hours)."
        />
      )}
      <div className="mem-grid">
        <div className="mem-group">
          <h3>Clocks</h3>
          <LiveRow label="Data rate" value={live.boot.rate != null ? `${live.boot.rate} MT/s` : null} hand="not read" title="2 x the memory clock HWiNFO shows" />
          <LiveRow label="Memory clock" value={live.mclk !== null ? `${fx(live.mclk, 0)} MHz` : null} hand="not read" />
          <LiveRow label="UCLK" value={live.uclk !== null ? `${fx(live.uclk, 0)} MHz${live.boot.div ? (live.boot.div === 1 ? " (1:1)" : " (1:2)") : ""}` : null} hand="not read" />
          <LiveRow label="FCLK" value={live.boot.fclk != null ? `${live.boot.fclk} MHz` : null} hand="not read" />
        </div>
        <div className="mem-group">
          <h3>Timings</h3>
          {(["cl", "trcd", "trp", "tras", "trc", "trfc"] as const).map((k) => (
            <LiveRow key={k} label={fieldLabel(`t.${k}`)} value={live.boot.t?.[k] != null ? String(live.boot.t[k]) : null} hand="not read" />
          ))}
          <LiveRow label="Command rate" value={live.cr !== null ? `${live.cr}T` : null} hand="not read" />
          <LiveRow label="tREFI" value={null} hand={`from BIOS / enter by hand${lastT("trefi") ? ` (${lastT("trefi")})` : ""}`} />
          <LiveRow label="Subtimings" value={null} hand="from BIOS / enter by hand" title="tCWL, tRRD, tFAW, tWR, tWTR, tRTP, turnarounds: HWiNFO does not show them" />
        </div>
        <div className="mem-group">
          <h3>Voltages</h3>
          {slots.map((s) => (
            <div key={s} className="row">
              <span title="This stick's PMIC rails">{s} VDD / VDDQ / VPP</span>
              <span className="mono">
                {[g(`mem.dimm.${s}.vdd`), g(`mem.dimm.${s}.vddq`), g(`mem.dimm.${s}.vpp`)].map((x) => (x === null ? "—" : fx(x, 3))).join(" / ")}
              </span>
            </div>
          ))}
          {(
            [
              ["vdd", "DRAM VDD (max)"],
              ["vddq", "DRAM VDDQ (max)"],
              ["vsoc", "VSOC"],
              ["vddio", "CPU VDDIO"],
              ["misc", "VDD_MISC"],
            ] as const
          ).map(([k, lab]) => (
            <div key={k} className="row">
              <span>{lab}</span>
              <span>
                {live.boot.v?.[k] != null ? <span className="mono">{volt(live.boot.v[k])}</span> : <span className="mem-hand">not read</span>} {railTag(k)}
              </span>
            </div>
          ))}
        </div>
        <div className="mem-group">
          <h3>DIMMs</h3>
          {slots
            .filter((s) => g(`mem.dimm.${s}.temp`) !== null)
            .map((s) => {
              const t = g(`mem.dimm.${s}.temp`)!;
              const h = MemRules.heat(t, MEM_TEMP);
              return (
                <div key={s} className="row">
                  <span>DIMM {s}</span>
                  <span className={`mono ${h === "hot" ? "mem-bad" : h === "warm" ? "mem-warn" : ""}`}>{fx(t, 1)} °C</span>
                </div>
              );
            })}
          {slots.map((s) => (g(`mem.dimm.${s}.power`) !== null ? <LiveRow key={s} label={`DIMM ${s} power`} value={`${fx(g(`mem.dimm.${s}.power`)!, 2)} W`} /> : null))}
          <div className="row">
            <span>PMIC flags</span>
            {live.pmic.length ? (
              <span className="mem-bad">{live.pmic.map((p) => `${p.slot} ${p.flag === "pmic_hot" ? "high temperature" : p.flag === "pmic_ov" ? "over-voltage" : "under-voltage"}`).join(", ")}</span>
            ) : slots.some((s) => g(`mem.dimm.${s}.pmic_hot`) !== null) ? (
              <span className="mem-ok">none set</span>
            ) : (
              <span className="mem-hand">not read</span>
            )}
          </div>
          <div className="k" style={{ color: "var(--amber-text)" }}>
            Warn {MEM_TEMP.warn} · stop {MEM_TEMP.stop} °C (SPD hub sensor)
          </div>
        </div>
        <div className="mem-group">
          <h3>Bandwidth</h3>
          <LiveRow label="DRAM read" value={bw[0] !== null ? `${fx(bw[0], 2)} GB/s` : null} hand="not read" title="HWiNFO's DRAM Read Bandwidth (CPU sensor)" />
          <LiveRow label="DRAM write" value={bw[1] !== null ? `${fx(bw[1], 2)} GB/s` : null} hand="not read" title="HWiNFO's DRAM Write Bandwidth (CPU sensor)" />
          <span className="k">What the memory moves right now, as HWiNFO reports it; not a benchmark.</span>
        </div>
      </div>
    </section>
  );
}

// ---------- kit ----------

function KitCard({ L, reload }: { L: MemLedger; reload: () => Promise<void> }) {
  const k = L.state.kit;
  const [edit, setEdit] = useState(false);
  const [draft, setDraft] = useState<Kit>(k);
  useEffect(() => setDraft(k), [L.kitRow?.id]); // eslint-disable-line react-hooks/exhaustive-deps
  const n = (x: string) => (x.trim() === "" ? null : Number(x));
  const save = async () => {
    if (await append(kitRowOf(draft, L.kitRow))) {
      setEdit(false);
      await reload();
    }
  };
  const pt = k.pt ?? {};
  return (
    <section className="card" aria-labelledby="mem-kit-h">
      <div className="card-h">
        <h3 id="mem-kit-h">Kit</h3>
        {L.kitRow ? <span className="k">from the ledger, {dayTime(L.kitRow.ts)}</span> : <Tag kind="tag-warn">not in the ledger</Tag>}
        <span style={{ flex: 1 }} />
        <button type="button" className="cb-btn cb-mini" onClick={() => setEdit(!edit)} aria-expanded={edit}>
          {edit ? "Cancel" : "Edit"}
        </button>
      </div>
      {!L.kitRow && <p>No kit in the ledger. Import the web tool's export (benchd import-ledger) or enter the kit here.</p>}
      <div className="kv-line">
        <span>Part</span>
        <span className="mono">{k.part || "—"}</span>
      </div>
      <div className="kv-line">
        <span>Sticks</span>
        <span>
          {k.sticks ?? "?"} × {k.gb ?? "?"} GB{k.rank ? `, ${k.rank}-rank` : ""}
        </span>
      </div>
      <div className="kv-line">
        <span>Die</span>
        <span>{k.die ? `${k.die}${k.dieTag === "guessed" ? " (guessed)" : ""}` : "not identified"}</span>
      </div>
      <div className="kv-line">
        <span>Rated profile</span>
        <span>
          {k.prate ?? "?"} MT/s at {volt(k.pvolt)}
          {pt.cl != null ? `, ${[pt.cl, pt.trcd, pt.trp, pt.tras].map((x) => x ?? "?").join("-")}` : ""}
        </span>
      </div>
      <div className="kv-line">
        <span>Kit max</span>
        <span>{k.pmax != null ? `${volt(k.pmax)} (the DRAM VDD/VDDQ ceiling)` : "not entered: the ceiling is the rated voltage"}</span>
      </div>
      {edit && (
        <div className="mem-form">
          {(
            [
              ["part", "Part", "text"],
              ["sticks", "Sticks", "n"],
              ["gb", "GB per stick", "n"],
              ["rank", "Rank (single / dual)", "text"],
              ["prate", "Rated MT/s", "n"],
              ["pvolt", "Rated voltage (V)", "n"],
              ["pmax", "Kit max (V)", "n"],
            ] as const
          ).map(([key, lab, ty]) => (
            <label key={key} className="mem-field">
              <span>{lab}</span>
              <input
                className={`hr-in ${ty === "n" ? "mem-num" : ""}`}
                type={ty === "n" ? "number" : "text"}
                step={key === "pvolt" || key === "pmax" ? "0.005" : undefined}
                value={(draft[key] as string | number | null | undefined) ?? ""}
                onChange={(e) => setDraft({ ...draft, [key]: ty === "n" ? n(e.target.value) : e.target.value })}
              />
            </label>
          ))}
          <p className="k">Saved as a new kit row; the old one stays in the ledger. A higher kit max raises the DRAM ceiling: enter only what the sticks' own profiles or the maker's datasheet say.</p>
          <div className="mem-actions">
            <button type="button" className="cb-btn" onClick={() => void save()}>
              Save kit
            </button>
          </div>
        </div>
      )}
    </section>
  );
}

// ---------- next boot (BIOS sheet) ----------

interface SheetRow {
  key: string;
  label: string;
  plan: string;
  was: string;
  changed: boolean;
}

function sheetRows(plan: Boot, last: Boot): SheetRow[] {
  const out: SheetRow[] = [];
  const add = (key: string, label: string, a: number | null | undefined, b: number | null | undefined, f: (x: number) => string) => {
    if (a == null && b == null) return;
    const changed = key.startsWith("v.") ? a != null && b != null && Math.abs(a - b) >= 0.0151 : a !== b;
    out.push({ key, label, plan: a == null ? "—" : f(a), was: b == null ? "—" : f(b), changed });
  };
  add("rate", "DRAM frequency", plan.rate, last.rate, (x) => `DDR5-${x}`);
  add("div", "UCLK mode", plan.div ?? 1, last.div ?? 1, (x) => (x === 1 ? "UCLK = MEMCLK (1:1)" : "UCLK = MEMCLK / 2"));
  add("fclk", "Infinity Fabric (FCLK)", plan.fclk, last.fclk, (x) => `${x} MHz`);
  add("v.vdd", "DRAM VDD", plan.v?.vdd, last.v?.vdd, (x) => volt(x));
  add("v.vddq", "DRAM VDDQ", plan.v?.vddq, last.v?.vddq, (x) => volt(x));
  add("v.vpp", "DRAM VPP", plan.v?.vpp, last.v?.vpp, (x) => volt(x));
  add("v.vsoc", "VDDCR SOC", plan.v?.vsoc, last.v?.vsoc, (x) => volt(x));
  add("v.vddio", "CPU VDDIO / MC", plan.v?.vddio, last.v?.vddio, (x) => volt(x));
  add("v.misc", "VDD MISC", plan.v?.misc, last.v?.misc, (x) => volt(x));
  for (const [k, lab] of MT) add(`t.${k}`, lab, plan.t?.[k], last.t?.[k], (x) => String(x));
  return out;
}

function NextBoot({ L, P, reload }: { L: MemLedger; P: PlanResult; reload: () => Promise<void> }) {
  const m = L.state;
  const last = m.boots[m.boots.length - 1];
  const next = nextBootId(m.boots);
  const pb = plannedBoot(m, P);
  const row = P.rows.find((r) => r.id === P.next);
  const lev = row?.lever;
  const v = verdictOf(last);
  const untested = !!last && m.boots.length > 1 && v === "testing" && !P.revert;
  const rails = pb ? railStates(m, pb.boot.v ?? {}) : [];
  const blocked = rails.filter((x) => x.st === "blocked");
  const caution = rails.filter((x) => x.st === "caution" || x.st === "accepted");
  const [risk, setRisk] = useState<Record<string, boolean>>({});

  const accept = async (k: string, val: number) => {
    if (await append(memEventRow(next, "ack", `${k} at ${volt(val)} accepted above its ceiling; risk of damage accepted up to ${volt(val)}.`, { rail: k, v: val }))) await reload();
  };

  if (!last) return <Unavailable what="Next boot" reason="No memory boot in the ledger yet. M0 (the baseline) comes from the web tool's export; import it with benchd import-ledger." />;
  return (
    <section className="panel panel-strong" aria-labelledby="mem-next-h">
      <div className="panel-h">
        <h2 id="mem-next-h">
          Next boot: {next}
          {P.revert ? ` — revert to ${P.revert.to ?? "the kit's profile"}` : lev ? ` — ${planName(lev)}` : ""}
        </h2>
        {P.revert ? <Tag kind="tag-fail">{P.revert.failed} failed</Tag> : row ? <Tag kind={row.state === "need" ? "tag-warn" : ""}>{MEM_KIND[row.kind ?? ""] ?? "Final step"}</Tag> : null}
      </div>
      {untested && (
        <div className="reason">
          <strong>Test {last.id} first.</strong> One lever per boot: run the memory test on {last.id} and record its result below before entering the next step. The sheet below is what comes after a pass.
        </div>
      )}
      {P.revert && (
        <p className="mem-note">
          {P.revert.to
            ? `Put the values of ${P.revert.to} back in BIOS, boot, and record that boot. The lever that moved in ${P.revert.failed} is then frozen at its last good value.`
            : "Go back to the kit's own profile before anything else."}
        </p>
      )}
      {!pb && !P.revert && (
        <p className="mem-note">
          {row ? planSay(row, row.lever, m) : P.next === null ? "Every step of the test set is closed. Promote the boot you keep." : "Nothing to enter yet."}
        </p>
      )}
      {pb && (
        <>
          <div className="sheet-wrap">
            <table className="sheet" aria-label={`BIOS values for ${next}`}>
              <thead>
                <tr>
                  <th>BIOS setting</th>
                  <th>Set to</th>
                  <th>{last.id} (now)</th>
                </tr>
              </thead>
              <tbody>
                {sheetRows(pb.boot, last).map((r) => (
                  <tr key={r.key} className={r.changed ? "chg" : ""}>
                    <td>{r.label}</td>
                    <td className="v">{r.changed ? r.plan : <span className="keep">leave as is</span>}</td>
                    <td className="v">{r.was}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
          <p className="k">
            Highlighted rows change; leave every other setting as it is in {last.id}. Voltages in the {last.id} column are sensor readings: a rail set to 1.25 V reads about 1.26 V. Values HWiNFO cannot show (tREFI, subtimings) are from the ledger.
          </p>
          {pb.step !== "revert" && <div className="mem-note">{stepLines(pb.set, m.cur).join(" · ")}</div>}
        </>
      )}
      {lev && !P.revert && (
        <>
          <div className="mem-note">
            <strong>Why: </strong>
            {lev.what}
          </div>
          {row && <div className="k">{planSay(row, lev, m)}</div>}
          <Cites ids={lev.src} />
        </>
      )}
      {caution.map((x) => (
        <div key={x.r.k} className="k" style={{ color: "var(--amber-text)" }}>
          {x.r.name} {volt(x.v)}: {x.st === "accepted" ? `above the ${volt(x.lim.ceiling)} ceiling, risk accepted up to ${volt(x.acked)}.` : `above the advised ${volt(x.lim.advised)}, within the ${volt(x.lim.ceiling)} ceiling.`} {x.lim.why}
        </div>
      ))}
      {blocked.map((x) => (
        <div key={x.r.k} className="mem-risk" role="alert">
          <strong>
            {x.r.name} {volt(x.v)} is above its {volt(x.lim.ceiling)} ceiling.
          </strong>
          <span>{x.lim.why}</span>
          <Cites ids={x.lim.src} />
          <label className="mem-field">
            <input type="checkbox" checked={!!risk[x.r.k]} onChange={(e) => setRisk({ ...risk, [x.r.k]: e.target.checked })} />
            <span>I have read this and accept the risk of damage up to {volt(x.v)}.</span>
          </label>
          <div className="mem-actions">
            <button type="button" className="cb-btn" disabled={!risk[x.r.k]} onClick={() => void accept(x.r.k, x.v!)}>
              Accept the risk for {x.r.short}
            </button>
          </div>
        </div>
      ))}
    </section>
  );
}

// ---------- record this boot ----------

function RecordBoot({ L, P, live, reload }: { L: MemLedger; P: PlanResult; live: LiveRead; reload: () => Promise<void> }) {
  const m = L.state;
  const last = m.boots[m.boots.length - 1];
  const id = nextBootId(m.boots);
  const pb = plannedBoot(m, P);
  const hand = pb?.boot ?? m.cur;
  const rec = bootToRecord(live, hand);
  const [trefi, setTrefi] = useState<string>(hand.t?.trefi != null ? String(hand.t.trefi) : "");
  useEffect(() => setTrefi(hand.t?.trefi != null ? String(hand.t.trefi) : ""), [hand.t?.trefi]);
  const boot: Boot = { ...rec.boot, t: { ...rec.boot.t, ...(trefi.trim() ? { trefi: Number(trefi) } : {}) } };
  const mm: Mismatch[] = pb ? mismatches(pb.boot, live.boot) : [];
  const blocked = railStates(m, boot.v ?? {}).filter((x) => x.st === "blocked");
  const [done, setDone] = useState<{ id: string; mm: Mismatch[] } | null>(null);
  const canRead = live.read.includes("rate");

  const record = async () => {
    const row = bootRow(id, boot, { last, plan: pb ? { step: pb.step, set: pb.set } : null, mismatch: mm, source: "hwinfo", hand: [...rec.handFields.filter((f) => f !== "t.trefi"), ...(trefi.trim() ? ["t.trefi"] : [])] });
    if (await append(row)) {
      setDone({ id, mm });
      await reload();
    }
  };
  const recordFailed = async () => {
    if (!pb) return;
    const row = bootRow(id, pb.boot, { last, plan: { step: pb.step, set: pb.set }, mismatch: [], source: "plan", hand: [] });
    if (await append(row)) {
      await append(memEventRow(id, "post", "Did not boot with these values (failed POST or memory training); recorded from the plan."));
      setDone({ id, mm: [] });
      await reload();
    }
  };

  return (
    <section className="panel" aria-labelledby="mem-rec-h">
      <div className="panel-h">
        <h2 id="mem-rec-h">Record this boot as {id}</h2>
        {mm.length > 0 ? <Tag kind="tag-mism">{mm.length} differ from the plan</Tag> : pb && canRead ? <Tag kind="tag-ok">matches the plan</Tag> : null}
      </div>
      {done && (
        <div className={done.mm.length ? "reason" : "k"} role="status">
          {done.id} recorded{done.mm.length ? ` with ${done.mm.length} value(s) that differ from the plan: ${done.mm.map((x) => x.label).join(", ")}.` : "."}
        </div>
      )}
      {!canRead && <p className="mem-note">The helper has no memory clock from HWiNFO, so this boot cannot be read back. Start HWiNFO with shared memory on, then record.</p>}
      {pb && canRead && (
        <div className="sheet-wrap">
          <table className="sheet" aria-label="Plan against what the PC runs">
            <thead>
              <tr>
                <th>Setting</th>
                <th>Plan</th>
                <th>Live</th>
                <th />
              </tr>
            </thead>
            <tbody>
              {sheetRows(pb.boot, { ...boot, div: live.boot.div ?? boot.div })
                .filter((r) => r.key !== "t.trefi")
                .map((r) => {
                  const bad = mm.find((x) => x.field === r.key);
                  const unread = !rec.handFields.includes(r.key) ? null : "not read";
                  return (
                    <tr key={r.key} className={bad ? "chg" : ""}>
                      <td>{r.label}</td>
                      <td className="v">{r.plan}</td>
                      <td className="v">{unread ? <span className="keep">{unread}</span> : r.was}</td>
                      <td>{bad ? <Tag kind="tag-mism">differs</Tag> : unread ? null : <span className="mem-ok">✓</span>}</td>
                    </tr>
                  );
                })}
            </tbody>
          </table>
        </div>
      )}
      {mm.length > 0 && (
        <div className="reason" role="alert">
          <strong>The PC is not running the plan.</strong> {mm.map((x) => `${x.label}: plan ${x.field.startsWith("v.") ? volt(x.plan) : x.plan}, live ${x.field.startsWith("v.") ? volt(x.live) : x.live}`).join("; ")}. Fix it in BIOS and reboot, or record it as it is: the boot is then saved with the difference flagged, and the next step is planned from what really ran.
        </div>
      )}
      <label className="mem-field">
        <span>tREFI (from BIOS / enter by hand)</span>
        <input className="hr-in mem-num" type="number" value={trefi} onChange={(e) => setTrefi(e.target.value)} aria-label="tREFI" />
      </label>
      {rec.handFields.filter((f) => f !== "t.trefi").length > 0 && (
        <p className="k">Taken from the plan because HWiNFO does not show them: {rec.handFields.filter((f) => f !== "t.trefi").map(fieldLabel).join(", ")}.</p>
      )}
      {blocked.length > 0 && <p className="mem-bad">Can't record: {blocked.map((x) => x.r.name).join(" and ")} above the ceiling without the risk accepted.</p>}
      <div className="mem-actions">
        <button type="button" className="cb-btn" disabled={!canRead || blocked.length > 0} onClick={() => void record()}>
          Record this boot as {id}
        </button>
        {pb && (
          <button type="button" className="cb-btn" onClick={() => void recordFailed()} title="The PC did not POST or train with the planned values: record them as a failed boot">
            It didn't boot: record {id} as failed
          </button>
        )}
      </div>
    </section>
  );
}

// ---------- memory test ----------

const WINDOW_KEY = "cb.memtest.window";
interface TestWindow {
  boot: string;
  started: string;
  ended?: string;
  recipe?: string;
  runId?: string;
}
const loadWindow = (): TestWindow | null => {
  try {
    const x = localStorage.getItem(WINDOW_KEY);
    return x ? (JSON.parse(x) as TestWindow) : null;
  } catch {
    return null;
  }
};
const saveWindow = (w: TestWindow | null) => {
  try {
    if (w) localStorage.setItem(WINDOW_KEY, JSON.stringify(w));
    else localStorage.removeItem(WINDOW_KEY);
  } catch {
    /* per-viewer convenience only */
  }
};

function MemoryTest({ L, reload }: { L: MemLedger; reload: () => Promise<void> }) {
  const m = L.state;
  const last = m.boots[m.boots.length - 1];
  const stats = useStore((s) => s.stats);
  const recipes = useStore((s) => s.tests.data?.recipes ?? []);
  const run = useStore(activeRun);
  const profiles = useStore((s) => s.profiles);
  const recipe = testMem5Recipe(recipes);
  const [win, setWin] = useState<TestWindow | null>(() => loadWindow());
  const [form, setForm] = useState({ result: "pass" as "pass" | "fail", errors: "0", testNo: "", minutes: "", cycles: "3", tool: "TestMem5 anta777 Extreme" });
  const [saved, setSaved] = useState<string | null>(null);
  const open = win && win.boot === last?.id && !win.ended;

  useEffect(() => {
    if (!open) return;
    const t = setInterval(() => void refreshStats(), 5000);
    return () => clearInterval(t);
  }, [open]);

  const peaks = win ? dimmPeaks(stats) : {};
  const peak = peakOf(peaks);
  const heat = MemRules.heat(peak, MEM_TEMP);
  if (!last) return null;
  const v = verdictOf(last);

  const start = async (useRecipe: boolean) => {
    await resetStats();
    const w: TestWindow = { boot: last.id!, started: nowTs(), ...(useRecipe && recipe ? { recipe: recipe.id } : {}) };
    saveWindow(w);
    setWin(w);
    setSaved(null);
    if (useRecipe && recipe) await startRun(recipe.id);
  };
  const end = async () => {
    await refreshStats();
    if (!win) return;
    const ended = nowTs();
    const mins = Math.max(1, Math.round((new Date(ended).getTime() - new Date(win.started).getTime()) / 60000));
    const w = { ...win, ended };
    saveWindow(w);
    setWin(w);
    setForm((f) => ({ ...f, minutes: String(mins) }));
  };
  const save = async () => {
    if (!win?.ended) return;
    const cpu = inEffectAt(cpuTimeline(profiles), Date.now());
    const num = (x: string) => (x.trim() === "" ? null : Number(x));
    const rows = resultRows(
      last.id!,
      {
        result: form.result,
        errors: form.result === "pass" ? 0 : num(form.errors),
        testNo: form.result === "pass" ? null : num(form.testNo),
        minutes: num(form.minutes),
        cycles: num(form.cycles),
        tool: form.tool.trim() || "TestMem5",
        test: win.recipe ?? "memtest_manual",
        peak: peaks,
        started: win.started,
        ended: win.ended,
        cpuProfile: cpu ? profileName(cpu.row) : null,
        sourceRun: win.runId ?? null,
      },
      MEM_PLAN.warn,
    );
    for (const r of rows) if (!(await append(r))) return;
    saveWindow(null);
    setWin(null);
    setSaved(`${last.id}: ${form.result === "pass" ? "passed" : "failed"}, saved.`);
    await reload();
  };

  return (
    <section className="panel" aria-labelledby="mem-test-h">
      <div className="panel-h">
        <h2 id="mem-test-h">Memory test on {last.id}</h2>
        <Tag kind={v === "clean" ? "tag-ok" : v === "failed" ? "tag-fail" : "tag-warn"}>{v === "clean" ? "passed" : v === "failed" ? "failed" : "not tested yet"}</Tag>
      </div>
      {saved && (
        <div className="k" role="status">
          {saved}
        </div>
      )}
      {!open && !win?.ended && (
        <>
          <p className="mem-note">{MEM_TEXT.testStep}</p>
          <ol className="mem-steps">
            <li>Close everything else. Let the PC sit for a minute.</li>
            <li>Start the test window here: it resets the helper's min / avg / max (the Monitor numbers too) so the DIMM peak covers the test only.</li>
            <li>
              {recipe ? (
                <>Run TestMem5 with the approved recipe ({recipe.id}).</>
              ) : (
                <>Run TestMem5 (CoolCmd's build) with the Extreme @ anta777 config, 3 cycles. No TestMem5 recipe is approved, so start it by hand.</>
              )}
            </li>
            <li>Watch the DIMM temperature: warn at {MEM_TEMP.warn} °C, stop at {MEM_TEMP.stop} °C.</li>
            <li>When it ends, check the events (WHEA) and end the test window here, then enter the result.</li>
          </ol>
          <Cites ids={["tm5", "tm5dev"]} />
          <div className="mem-actions">
            <button type="button" className="cb-btn" onClick={() => void start(false)}>
              Start test window (manual)
            </button>
            {recipe && (
              <button type="button" className="cb-btn" disabled={!!run} onClick={() => void start(true)} title={run ? "A test is already running" : undefined}>
                Run TestMem5 ({recipe.id})
              </button>
            )}
          </div>
        </>
      )}
      {open && (
        <>
          <div className="row">
            <span>Window open since</span>
            <span className="mono">{dayTime(win!.started)}</span>
          </div>
          <div className="row">
            <span>DIMM peak so far</span>
            <span className={`mono ${heat === "hot" ? "mem-bad" : heat === "warm" ? "mem-warn" : ""}`}>
              {peak !== null ? `${fx(peak, 1)} °C` : "no DIMM sensor"} {Object.entries(peaks).map(([s, t]) => `${s} ${t}`).join(" · ")}
            </span>
          </div>
          {heat === "warm" && <div className="reason">The sticks reached {MEM_TEMP.warn} °C. {MEM_TEXT.temp}</div>}
          {heat === "hot" && (
            <div className="alert" role="alert">
              {MEM_TEMP.stop} °C reached: stop the test. A result at this temperature does not count.
            </div>
          )}
          <div className="mem-actions">
            <button type="button" className="cb-btn" onClick={() => void end()}>
              End test window
            </button>
          </div>
        </>
      )}
      {win?.ended && win.boot === last.id && (
        <div className="mem-form">
          <div className="row">
            <span>DIMM peak over the test</span>
            <span className={`mono ${heat === "hot" ? "mem-bad" : heat === "warm" ? "mem-warn" : ""}`}>{peak !== null ? `${fx(peak, 1)} °C (${Object.entries(peaks).map(([s, t]) => `${s} ${t}`).join(", ")})` : "no DIMM sensor"}</span>
          </div>
          {heat === "warm" && <div className="k mem-warn">At or above the {MEM_TEMP.warn} °C warning line: the result is saved with dimm_warn, and tREFI will not be offered until the sticks run cooler.</div>}
          <div className="mem-field" role="radiogroup" aria-label="Result">
            <span>Result</span>
            <div className="seg">
              {(["pass", "fail"] as const).map((r) => (
                <button key={r} type="button" className={form.result === r ? "on" : ""} aria-pressed={form.result === r} onClick={() => setForm({ ...form, result: r })}>
                  {r === "pass" ? "Pass" : "Fail"}
                </button>
              ))}
            </div>
          </div>
          {form.result === "fail" && (
            <>
              <label className="mem-field">
                <span>Errors</span>
                <input className="hr-in mem-num" type="number" min={0} value={form.errors} onChange={(e) => setForm({ ...form, errors: e.target.value })} />
              </label>
              <label className="mem-field">
                <span>Test number (TestMem5)</span>
                <input className="hr-in mem-num" type="number" min={0} value={form.testNo} onChange={(e) => setForm({ ...form, testNo: e.target.value })} />
              </label>
              <p className="k">The tool's developer says the test number alone means nothing; it is kept for the record, not to pick the fix.</p>
            </>
          )}
          <label className="mem-field">
            <span>Minutes</span>
            <input className="hr-in mem-num" type="number" min={0} value={form.minutes} onChange={(e) => setForm({ ...form, minutes: e.target.value })} />
          </label>
          <label className="mem-field">
            <span>Cycles</span>
            <input className="hr-in mem-num" type="number" min={0} value={form.cycles} onChange={(e) => setForm({ ...form, cycles: e.target.value })} />
          </label>
          <label className="mem-field">
            <span>Tool and config</span>
            <input className="hr-in" type="text" value={form.tool} onChange={(e) => setForm({ ...form, tool: e.target.value })} />
          </label>
          <div className="mem-actions">
            <button type="button" className="cb-btn" onClick={() => void save()}>
              Save result for {last.id}
            </button>
            <button
              type="button"
              className="cb-btn"
              onClick={() => {
                saveWindow(null);
                setWin(null);
              }}
            >
              Discard
            </button>
          </div>
        </div>
      )}
    </section>
  );
}

// ---------- verdict, ledger, test set ----------

function Verdict({ L, P }: { L: MemLedger; P: PlanResult }) {
  const m = L.state;
  const last = m.boots[m.boots.length - 1];
  if (!last) return null;
  const v = verdictOf(last);
  const res = L.results.filter((r) => r.profile === last.id);
  const nextRow = P.rows.find((r) => r.id === P.next);
  return (
    <section className="card" aria-labelledby="mem-verdict-h">
      <div className="card-h">
        <h3 id="mem-verdict-h">Verdict on {last.id}</h3>
        <Tag kind={v === "clean" ? "tag-ok" : v === "failed" ? "tag-fail" : "tag-warn"}>{v === "clean" ? "Clean so far" : v === "failed" ? "Failed" : "Testing"}</Tag>
      </div>
      {res.slice(0, 3).map((r) => (
        <div key={r.id} className="kv-line">
          <span>{dayTime(r.ts)}</span>
          <span>
            {String(r.data.tool ?? r.data.test)}: {String(r.data.result)}
            {typeof r.data.minutes === "number" ? `, ${r.data.minutes} min` : ""}
            {peakOf((r.data.dimm_peak_c as Record<string, number>) ?? {}) !== null ? `, DIMM peak ${peakOf(r.data.dimm_peak_c as Record<string, number>)} °C` : ""}
          </span>
        </div>
      ))}
      <p>
        {v === "failed"
          ? P.revert
            ? `Fail: revert to ${P.revert.to ?? "the kit's profile"} and record that boot; the lever that moved is then frozen.`
            : "Fail: the lever that moved is frozen at its last good value."
          : v === "clean"
            ? nextRow
              ? `Pass: next lever is ${planName(nextRow.lever)}.`
              : "Pass: every step is closed."
            : m.boots.length === 1
              ? `${last.id} is the baseline. The next boot is the first step of the test set.`
              : `Run the memory test on ${last.id} to get a verdict.`}
      </p>
    </section>
  );
}

function BootEventForm({ L, reload }: { L: MemLedger; reload: () => Promise<void> }) {
  const last = L.state.boots[L.state.boots.length - 1];
  const [t, setT] = useState("whea");
  const [text, setText] = useState("");
  if (!last) return null;
  return (
    <div className="mem-form">
      <div className="mem-field">
        <span>Add to {last.id}</span>
        <select className="hr-in" value={t} onChange={(e) => setT(e.target.value)} aria-label="Event type">
          {Object.entries(MEM_EV)
            .filter(([k]) => k !== "score" && k !== "soak")
            .map(([k, [lab]]) => (
              <option key={k} value={k}>
                {lab}
              </option>
            ))}
        </select>
      </div>
      <input className="hr-in" type="text" maxLength={300} placeholder="What happened" value={text} onChange={(e) => setText(e.target.value)} aria-label="Event text" />
      <div className="mem-actions">
        <button
          type="button"
          className="cb-btn"
          onClick={async () => {
            if (await append(memEventRow(last.id!, t, text.trim()))) {
              setText("");
              await reload();
            }
          }}
        >
          Add event
        </button>
        <span className="k">A WHEA, a crash or a failed POST fails the boot, whatever the test said.</span>
      </div>
    </div>
  );
}

function MemLedgerTable({ L, reload }: { L: MemLedger; reload: () => Promise<void> }) {
  const boots = [...L.state.boots].reverse();
  return (
    <section className="panel" aria-labelledby="mem-boots-h">
      <div className="panel-h">
        <h2 id="mem-boots-h">Memory ledger</h2>
        <span className="k">{L.state.boots.length} boot(s), newest first</span>
      </div>
      <div className="sheet-wrap">
        <table className="sheet">
          <thead>
            <tr>
              <th>Boot</th>
              <th>When</th>
              <th>Settings</th>
              <th>Changed</th>
              <th>Verdict</th>
            </tr>
          </thead>
          <tbody>
            {boots.map((b) => {
              const v = verdictOf(b);
              return (
                <tr key={b.id}>
                  <td className="v">{b.id}</td>
                  <td className="v">{dayTime(b.when)}</td>
                  <td>
                    <div className="mono" style={{ fontSize: 12 }}>
                      {memLine(b)}
                    </div>
                    {(b.ev ?? []).map((e, i) => (
                      <div key={i} className={MEM_EV[e.t]?.[1] === "bad" ? "mem-bad" : MEM_EV[e.t]?.[1] === "ok" ? "mem-ok" : "k"} style={{ fontSize: 12 }}>
                        {MEM_EV[e.t]?.[0] ?? e.t}
                        {e.text ? `: ${e.text}` : ""}
                      </div>
                    ))}
                  </td>
                  <td>{(b.kinds ?? []).map((k) => MEM_KIND[k] ?? k).join(", ") || "—"}</td>
                  <td>
                    <Tag kind={v === "clean" ? "tag-ok" : v === "failed" ? "tag-fail" : ""}>{v === "clean" ? "clean" : v === "failed" ? "failed" : "testing"}</Tag>
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
      <BootEventForm L={L} reload={reload} />
    </section>
  );
}

function TestSet({ L, P }: { L: MemLedger; P: PlanResult }) {
  const closed = P.rows.filter((r) => ["done", "frozen", "skipped"].includes(r.state)).length;
  return (
    <details className="panel">
      <summary>
        <strong>Test set</strong> <span className="k">{P.revert ? `revert to ${P.revert.to ?? "the kit's profile"} first: until then every step that keeps ${P.revert.failed}'s change shows as frozen` : `${closed} of ${P.rows.length} closed`} · the web tool's method, one lever per boot</span>
      </summary>
      <div className="sheet-wrap">
        <table className="sheet">
          <tbody>
            {P.rows.map((r) => (
              <tr key={r.id} className={r.id === P.next ? "chg" : ""}>
                <td>{planName(r.lever)}</td>
                <td>
                  <Tag kind={`tag-${PLAN_ST[r.state][1]}`}>{PLAN_ST[r.state][0]}</Tag>
                </td>
                <td className="k">{planSay(r, r.lever, L.state)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <p className="k">
        {MEM_PLAN_OUT.map((x) => x[0]).join("")} The steps and their order are the web tool's own method; each step lists its sources. Sibling kits:{" "}
        {planCfg(L.state).levers.some((l) => l.id === "sib") ? "this kit's 6000 sibling profile is in the set." : "none for this kit."}
      </p>
    </details>
  );
}

// ---------- page ----------

export function Memory() {
  const { rows, error, reload } = useLedgerRows();
  const ix = useStore((s) => s.ix);
  const live = useMemo(() => liveBoot(ix), [ix]);
  const L = useMemo(() => (rows ? memFromRows(rows) : null), [rows]);
  const P = useMemo(() => (L ? planOf(L.state) : null), [L]);
  const last = L?.state.boots[L.state.boots.length - 1];

  return (
    <div className="page" style={{ gap: 18 }}>
      <div className="page-h">
        <h1>Memory</h1>
        <span className="preview-badge">Preview</span>
        <span className="k">Plan, enter in BIOS, record the boot, test, record the result, next step. Curve Bench only reads the PC and writes the ledger.</span>
      </div>
      {error && <Unavailable what="The ledger" reason={error} />}
      {!rows && !error && <p className="empty">Loading the ledger…</p>}
      {L && P && (
        <div className="cols">
          <div className="col-main" style={{ display: "flex", flexDirection: "column", gap: 16 }}>
            <LivePanel live={live} last={last} m={L.state} />
            <NextBoot L={L} P={P} reload={reload} />
            <RecordBoot L={L} P={P} live={live} reload={reload} />
            <MemoryTest L={L} reload={reload} />
            <MemLedgerTable L={L} reload={reload} />
          </div>
          <div className="col-side">
            <KitCard L={L} reload={reload} />
            <Verdict L={L} P={P} />
            <TestSet L={L} P={P} />
          </div>
        </div>
      )}
    </div>
  );
}
