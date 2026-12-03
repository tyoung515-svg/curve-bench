// The detail panels that open from the Monitor tiles. They draw the sensor history (store.history);
// a series whose sensor is absent in the chosen window is not drawn and not listed.

import { useEffect, useMemo, useState, type ReactNode } from "react";
import { DetailPanel, RANGES } from "../components/DetailPanel";
import { clockScale, domainOf, LineChart, QUIET, SERIES as S, type ChartSeries, type Domain } from "../components/Chart";
import { bytesText, fx, rateUnit } from "../lib/format";
import { adapterFor, freeText, gbText, hiddenCount, heldByApps, processName, SHARED_NOTE, sizeText, USED_EXPLAINED, USED_LABEL, vramOf } from "../lib/gpumem";
import { viewOf, type HistoryView } from "../lib/history";
import { VID_MISSING_TEXT } from "../lib/score";
import { diskList, distinctNames, driveList, gpuList, sourceOf, storageEntries, type Index, type StorageEntry } from "../lib/sensors";
import { refreshGpuMem, setPrefs, setUi, useStore, type DetailId } from "../lib/store";
import type { GpuMemAdapter } from "../lib/types";

// ---------- building blocks ----------

function ser(v: HistoryView, id: string, label: string, color: string, div = 1, quiet = false): ChartSeries | null {
  const vals = v.values(id);
  if (!vals) return null;
  return { id, label, color, quiet, values: div === 1 ? vals : vals.map((x) => (x === null ? null : x / div)) };
}
const some = (xs: (ChartSeries | null)[]): ChartSeries[] => xs.filter((x): x is ChartSeries => x !== null);
const numOf = (id: string, re: RegExp): number => Number(re.exec(id)?.[1] ?? 0);

function Chart({ view, title, unit, series, zero, domain, fixed, height, digits, note }: { view: HistoryView; title: string; unit: string; series: ChartSeries[]; zero?: boolean; domain?: Domain | null; fixed?: boolean; height?: number; digits?: number; note?: string }) {
  if (!series.length) return null;
  return <LineChart title={title} unit={unit} ts={view.ts} series={series} zero={zero} domain={domain} fixed={fixed} height={height} digits={digits} note={note} />;
}

function Section({ title, hint, children }: { title: string; hint?: ReactNode; children: ReactNode }) {
  return (
    <section className="dsec" aria-label={title}>
      <div className="dsec-h">
        <h3>{title}</h3>
        {hint && <span className="note-3">{hint}</span>}
      </div>
      {children}
    </section>
  );
}

function Nothing({ what }: { what: string }) {
  return <p className="empty">No {what} readings in this time range.</p>;
}

/** Small multiples: one compact chart per core, all on the same scale so cores can be compared by eye. */
function Multiples({
  view,
  unit,
  items,
  zero,
  domain,
  fixed,
  ticks,
  digits,
  legend,
}: {
  view: HistoryView;
  unit: string;
  items: { key: string; title: string; series: ChartSeries[] }[];
  zero?: boolean;
  domain?: Domain;
  fixed?: boolean;
  ticks?: number[];
  digits?: number;
  legend?: ReactNode;
}) {
  const live = items.filter((i) => i.series.length);
  const shared = domain ?? domainOf(live.flatMap((i) => i.series.map((s) => s.values)), zero);
  if (!live.length) return null;
  return (
    <>
      {legend && <div className="legend-line">{legend}</div>}
      <div className="multiples">
        {live.map((i) => (
          <LineChart key={i.key} compact title={i.title} unit={unit} ts={view.ts} series={i.series} domain={shared} zero={zero} fixed={fixed} ticks={ticks} digits={digits} legend={false} />
        ))}
      </div>
    </>
  );
}

const Key = ({ color, children }: { color: string; children: ReactNode }) => (
  <span className="legend-key">
    <i className="key" style={{ background: color }} aria-hidden="true" />
    {children}
  </span>
);

/** Where a number came from, small and quiet: "HWiNFO" / "LHM". Nothing when the reading has no source. */
function SrcTag({ name, title }: { name: string | null; title: string }) {
  if (!name) return null;
  return (
    <span className="src-tag" title={title}>
      {name}
    </span>
  );
}

const SRC_TITLE: Record<string, string> = {
  HWiNFO: "From HWiNFO's shared memory: the effective clock of the core's busier thread, and the real per-core VID.",
  LHM: "From LibreHardwareMonitor: the effective clock is the average of the core's two threads, so it only measures clock stretching while both threads are busy.",
  MSR: "Read by the helper from each thread's APERF/MPERF counters: the effective clock of the core's busier thread.",
  SMU: "From the CPU's SMU power table. A loaded core reads the package VID (what HWiNFO shows for every core); an idle core reads its own, lower voltage.",
};

const coreNums = (v: HistoryView, kinds: string): number[] => {
  const re = new RegExp(`^cpu\\.core\\.(\\d+)\\.(?:${kinds})$`);
  return [...new Set(v.ids(re).map((id) => numOf(id, re)))].sort((a, b) => a - b);
};

// ---------- CPU package ----------

function CpuDetail({ view, ix }: { view: HistoryView; ix: Index }) {
  const ccds = view.ids(/^cpu\.ccd(\d+)\.temp$/);
  const temps = some([ser(view, "cpu.tctl", "Tctl", S[0]), ...ccds.map((id) => ser(view, id, `CCD${numOf(id, /ccd(\d+)/)}`, S[1 + numOf(id, /ccd(\d+)/)]))]);
  const power = some([ser(view, "cpu.package_power", "Package power", S[0])]);
  const clockCores = coreNums(view, "clock|eff_clock");
  const usageCores = coreNums(view, "usage");
  const powerCores = coreNums(view, "power");
  // one MHz scale for every core: 0..7000, grown only when a clock goes above it
  const clockAxis = clockScale(clockCores.flatMap((n) => [view.values(`cpu.core.${n}.clock`), view.values(`cpu.core.${n}.eff_clock`)]).filter((a): a is (number | null)[] => a !== undefined));
  const effSrc = sourceOf(ix, clockCores.map((n) => `cpu.core.${n}.eff_clock`));
  return (
    <>
      <p className="dnote">
        Zen 5 reports no CPU hotspot and no per-core temperature. Tctl is the hottest point AMD reports; the CCD lines are the temperature of each chiplet. So there is no per-core temperature graph here, on purpose.
      </p>
      <Section title="Temperature">
        {temps.length ? <Chart view={view} title="Tctl and CCD temperatures" unit="°C" series={temps} digits={1} /> : <Nothing what="temperature" />}
      </Section>
      {power.length > 0 && (
        <Section title="Package power">
          <Chart view={view} title="CPU package power" unit="W" series={power} zero />
        </Section>
      )}
      {clockCores.length > 0 && (
        <Section title="Per-core clock" hint="All cores share one scale, 0 to 7 GHz. Effective clock well below the reported clock while both threads of the core are busy is clock stretching.">
          <Multiples
            view={view}
            unit="MHz"
            zero
            fixed
            domain={clockAxis.domain}
            ticks={clockAxis.ticks}
            legend={
              <>
                <Key color={QUIET}>reported clock</Key>
                <Key color={S[0]}>
                  effective clock
                  <SrcTag name={effSrc} title={SRC_TITLE[effSrc ?? ""] ?? ""} />
                </Key>
              </>
            }
            items={clockCores.map((n) => ({ key: `c${n}`, title: `Core ${n}`, series: some([ser(view, `cpu.core.${n}.clock`, "Reported", QUIET, 1, true), ser(view, `cpu.core.${n}.eff_clock`, "Effective", S[0])]) }))}
          />
        </Section>
      )}
      {usageCores.length > 0 && (
        <Section title="Per-core usage" hint="The busier of the core's two threads.">
          <Multiples view={view} unit="%" zero fixed domain={{ lo: 0, hi: 100 }} items={usageCores.map((n) => ({ key: `u${n}`, title: `Core ${n}`, series: some([ser(view, `cpu.core.${n}.usage`, "Usage", S[0])]) }))} />
        </Section>
      )}
      {powerCores.length > 0 && (
        <Section title="Per-core power">
          <Multiples view={view} unit="W" zero digits={1} items={powerCores.map((n) => ({ key: `p${n}`, title: `Core ${n}`, series: some([ser(view, `cpu.core.${n}.power`, "Power", S[0])]) }))} />
        </Section>
      )}
    </>
  );
}

// ---------- CCD temperatures ----------

function CcdDetail({ view }: { view: HistoryView }) {
  const ids = view.ids(/^cpu\.ccd(\d+)\.temp$/);
  const all = some([ser(view, "cpu.tctl", "Tctl", S[0]), ...ids.map((id) => ser(view, id, `CCD${numOf(id, /ccd(\d+)/)}`, S[1 + numOf(id, /ccd(\d+)/)]))]);
  const usage = some([ser(view, "cpu.usage", "CPU usage", S[0])]);
  const domain = domainOf(ids.map((id) => view.values(id)!));
  return (
    <>
      <p className="dnote">Each CCD is one chiplet with its own temperature sensor. Tctl is shown for reference: it is the hottest point AMD reports.</p>
      <Section title="All CCDs">
        {ids.length ? <Chart view={view} title="CCD temperatures and Tctl" unit="°C" series={all} digits={1} /> : <Nothing what="CCD temperature" />}
      </Section>
      {ids.length > 1 && (
        <Section title="Each CCD on its own" hint="Same scale, so the difference between chiplets shows.">
          <div className="dgrid">
            {ids.map((id) => {
              const k = numOf(id, /ccd(\d+)/);
              return <Chart key={id} view={view} title={`CCD${k}`} unit="°C" series={some([ser(view, id, `CCD${k}`, S[1 + k])])} domain={domain} height={150} />;
            })}
          </div>
        </Section>
      )}
      {usage.length > 0 && (
        <Section title="Load">
          <Chart view={view} title="CPU usage" unit="%" series={usage} zero fixed domain={{ lo: 0, hi: 100 }} height={130} />
        </Section>
      )}
    </>
  );
}

// ---------- Voltages ----------

const RAILS: [string, string, number][] = [
  ["cpu.vsoc", "SoC (VDDCR_SOC)", 0],
  ["cpu.vmisc", "VDD_MISC", 1],
  ["cpu.vddio", "VDDIO", 2],
];

function VoltDetail({ view, ix }: { view: HistoryView; ix: Index }) {
  const main = some([ser(view, "cpu.vcore", "Vcore (SVI3)", S[0]), ser(view, "cpu.vid", "VID (highest core)", S[1])]);
  const rails = some(RAILS.map(([id, label, n]) => ser(view, id, label, S[n])));
  const vidCores = coreNums(view, "vid");
  const vidSrc = sourceOf(ix, [...vidCores.map((n) => `cpu.core.${n}.vid`), "cpu.vid"]);
  const noVid = vidCores.length === 0 && !view.values("cpu.vid");
  return (
    <>
      <p className="dnote">
        Vcore is the voltage the board delivers, VID is what the CPU asks for; under load the two follow each other. The per-core VID shows how much voltage each core asks for at its clock.
      </p>
      <Section title="Vcore and VID" hint={vidSrc ? <>VID source <SrcTag name={vidSrc} title={SRC_TITLE[vidSrc] ?? ""} /></> : undefined}>
        {main.length ? <Chart view={view} title="Vcore and VID" unit="V" series={main} digits={3} /> : <Nothing what="voltage" />}
        {noVid && <p className="dnote">{VID_MISSING_TEXT}. LibreHardwareMonitor's per-core VID is wrong on Zen 5, so the bridge does not send it.</p>}
      </Section>
      {vidCores.length > 0 && (
        <Section title="Per-core VID" hint={<>All cores share one scale. {vidSrc && <SrcTag name={vidSrc} title={SRC_TITLE[vidSrc] ?? ""} />}</>}>
          <Multiples view={view} unit="V" digits={3} items={vidCores.map((n) => ({ key: `v${n}`, title: `Core ${n}`, series: some([ser(view, `cpu.core.${n}.vid`, "VID", S[0])]) }))} />
        </Section>
      )}
      {rails.length > 0 && (
        <Section title="Other rails">
          <Chart view={view} title="SoC, MISC and DRAM I/O" unit="V" series={rails} digits={3} />
        </Section>
      )}
    </>
  );
}

// ---------- GPU ----------

/** Used, total and free now, the used figure labelled with where it comes from, and (when the helper reports it) what Windows counts. */
function VramFigures({ ix, i, adapter }: { ix: Index; i: number; adapter: GpuMemAdapter | null }) {
  const v = vramOf(ix, i);
  if (!v) return null;
  const held = heldByApps(adapter);
  return (
    <div className="vram-fig" title={USED_EXPLAINED}>
      <div className="vf">
        <div className="k">Used</div>
        <div className="vf-n mono">{gbText(v.used)} GB</div>
        <div className="k">{USED_LABEL}</div>
      </div>
      <div className="vf">
        <div className="k">Total</div>
        <div className="vf-n mono">{gbText(v.total)} GB</div>
      </div>
      <div className="vf">
        <div className="k">Free</div>
        <div className="vf-n mono">{freeText(v)}</div>
        <div className="k">HWiNFO “GPU Memory Available”</div>
      </div>
      {held !== null && (
        <div className="vf">
          <div className="k">Held by applications</div>
          <div className="vf-n mono">{sizeText(held)}</div>
          <div className="k">Windows GPU counters</div>
        </div>
      )}
    </div>
  );
}

/** The biggest dedicated-memory users on one GPU, from Windows' counters (names stay on screen; the mock's are made up). */
function TopUsers({ adapter, error }: { adapter: GpuMemAdapter | null; error: string | null }) {
  if (!adapter) {
    return error ? <p className="dnote">Per-process GPU memory is not available from this helper ({error}).</p> : null;
  }
  const max = Math.max(1, ...adapter.processes.map((p) => p.dedicated));
  const more = hiddenCount(adapter);
  return (
    <div className="gm-users">
      <div className="dsec-h">
        <h4>Top GPU memory users</h4>
        <span className="note-3">dedicated memory, Windows counters</span>
      </div>
      {adapter.processes.length === 0 ? (
        <p className="empty">No process holds more than 16 MB of this GPU's dedicated memory.</p>
      ) : (
        <table className="gm-table">
          <thead>
            <tr>
              <th scope="col">Process</th>
              <th scope="col" className="num">
                PID
              </th>
              <th scope="col" className="num">
                Dedicated
              </th>
              <th scope="col">
                <span className="sr-only">Share of the largest</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {adapter.processes.map((p) => (
              <tr key={p.pid}>
                <td title={processName(p)}>{processName(p)}</td>
                <td className="num mono">{p.pid}</td>
                <td className="num mono">{sizeText(p.dedicated)}</td>
                <td>
                  <div className="gm-bar" aria-hidden="true">
                    <div style={{ width: `${Math.max(2, (p.dedicated / max) * 100)}%` }} />
                  </div>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      <p className="dnote">
        {SHARED_NOTE} So the rows can add up to more than the adapter's total{more > 0 ? `, and ${more} more ${more === 1 ? "process holds" : "processes hold"} smaller amounts` : ""}.
      </p>
    </div>
  );
}

function GpuBlock({ view, ix, i, name, integrated, adapter, memError }: { view: HistoryView; ix: Index; i: number; name: string; integrated: boolean; adapter: GpuMemAdapter | null; memError: string | null }) {
  const p = `gpu.${i}`;
  const temps = some([ser(view, `${p}.temp`, "GPU", S[0]), ser(view, `${p}.hotspot`, "Hotspot", S[1]), ser(view, `${p}.mem_temp`, "Memory junction", S[2])]);
  const power = some([ser(view, `${p}.power`, "Power", S[0])]);
  const usage = some([ser(view, `${p}.usage`, "Usage", S[0])]);
  const coreClock = some([ser(view, `${p}.core_clock`, "Core clock", S[0])]);
  const memClock = some([ser(view, `${p}.mem_clock`, "Memory clock", S[1])]);
  const GB = 1024 ** 3;
  const vram = some([ser(view, `${p}.vram.used`, `Used (${USED_LABEL})`, S[0], GB), ser(view, `${p}.vram.total`, "Total", QUIET, GB, true)]);
  const fanRe = new RegExp(`^gpu\\.${i}\\.fan\\.(\\d+)\\.rpm$`);
  const fans = view.ids(fanRe).map((id) => ser(view, id, `Fan ${numOf(id, fanRe)}`, S[numOf(id, fanRe) - 1] ?? S[0]));
  const volt = some([ser(view, `${p}.vcore`, "Core voltage", S[0])]);
  const any = temps.length + power.length + usage.length + coreClock.length + memClock.length + vram.length + fans.length + volt.length;
  return (
    <Section title={name} hint={integrated ? "integrated GPU" : undefined}>
      {any === 0 && <Nothing what="GPU" />}
      <VramFigures ix={ix} i={i} adapter={adapter} />
      <div className="dgrid">
        <Chart view={view} title="Temperatures" unit="°C" series={temps} />
        <Chart view={view} title="Power" unit="W" series={power} zero />
        <Chart view={view} title="Usage" unit="%" series={usage} zero fixed domain={{ lo: 0, hi: 100 }} />
        <Chart view={view} title="Core clock" unit="MHz" series={coreClock} zero />
        <Chart view={view} title="Memory clock" unit="MHz" series={memClock} zero />
        <Chart view={view} title="VRAM" unit="GB" series={vram} zero />
        <Chart view={view} title="Fans" unit="rpm" series={some(fans)} zero />
        <Chart view={view} title="Core voltage" unit="V" series={volt} />
      </div>
      <TopUsers adapter={adapter} error={memError} />
    </Section>
  );
}

function GpuDetail({ view, ix }: { view: HistoryView; ix: Index }) {
  const showIgpu = useStore((s) => s.prefs.showIgpu);
  const gpus = gpuList(ix).filter((g) => showIgpu || !g.integrated);
  const mem = useStore((s) => s.gpuMem);
  // where the memory goes: ask the helper while this panel is open (it reads its counters at most every 5 s however often it is asked)
  useEffect(() => {
    void refreshGpuMem();
    const t = setInterval(() => void refreshGpuMem(), 5000);
    return () => clearInterval(t);
  }, []);
  return (
    <>
      <p className="dnote">One block per GPU. Graphs for a sensor this GPU does not report are left out.</p>
      <p className="dnote">
        VRAM “used” is the graphics driver's total minus free, so it reads about 0.35 to 0.65 GB above what applications hold and above HWiNFO's “Allocated”; HWiNFO's “GPU Memory Available” is the free amount.
      </p>
      {gpus.length === 0 && <p className="empty">No GPU readings.</p>}
      {gpus.map((g) => (
        <GpuBlock key={g.i} view={view} ix={ix} i={g.i} name={g.name} integrated={g.integrated} adapter={adapterFor(mem.data, g.i)} memError={mem.error} />
      ))}
    </>
  );
}

// ---------- Drives ----------

/** Sum of several series sample by sample; a sample where none of them reported stays a gap. */
function sumSeries(arrays: (number | null)[][]): (number | null)[] {
  const n = arrays[0]?.length ?? 0;
  return Array.from({ length: n }, (_, i) => {
    let s = 0;
    let any = false;
    for (const a of arrays) {
      const v = a[i];
      if (v !== null && v !== undefined) {
        s += v;
        any = true;
      }
    }
    return any ? s : null;
  });
}

function DriveCard({ view, ix, e, name }: { view: HistoryView; ix: Index; e: StorageEntry; name: string }) {
  const temp = e.drive !== null ? some([ser(view, `drive.${e.drive}.temp`, "Temperature", S[0])]) : [];
  const rd = e.disk !== null ? view.values(`disk.${e.disk}.read_rate`) : undefined;
  const wr = e.disk !== null ? view.values(`disk.${e.disk}.write_rate`) : undefined;
  const max = Math.max(0, ...[rd, wr].flatMap((a) => (a ?? []).filter((x): x is number => x !== null)));
  const ru = rateUnit(max);
  const rates = some([
    rd ? { id: "r", label: "Read", color: S[0], values: rd.map((x) => (x === null ? null : x / ru.div)) } : null,
    wr ? { id: "w", label: "Write", color: S[1], values: wr.map((x) => (x === null ? null : x / ru.div)) } : null,
  ]);
  const busy = e.disk !== null ? some([ser(view, `disk.${e.disk}.busy`, "Busy", S[2])]) : [];
  const rt = e.drive !== null ? ix[`drive.${e.drive}.read_total`]?.value : undefined;
  const wt = e.drive !== null ? ix[`drive.${e.drive}.write_total`]?.value : undefined;
  const label = e.disk !== null ? ix[`disk.${e.disk}.read_rate`]?.label : undefined;
  if (!temp.length && !rates.length && !busy.length && rt === undefined && wt === undefined) return null;
  return (
    <article className="dcard" aria-label={name}>
      <div className="dcard-h">
        <h4 title={name}>{name}</h4>
        <span className="note-3">
          {[e.drive !== null ? `SMART drive ${e.drive}` : null, e.disk !== null ? `counters: disk ${e.disk}${label ? ` (${label})` : ""}` : null].filter(Boolean).join(" · ")}
        </span>
      </div>
      {e.ambiguous && (
        <p className="empty" style={{ fontSize: 12 }}>
          Several drives share this name, so the temperatures and the read/write counters cannot be matched to each other; they are listed separately.
        </p>
      )}
      {(rt !== undefined || wt !== undefined) && (
        <div className="row" style={{ fontSize: 13 }}>
          <span>Lifetime (SMART, coarse)</span>
          <span className="mono">
            {rt !== undefined ? `read ${bytesText(rt)}` : ""}
            {rt !== undefined && wt !== undefined ? " · " : ""}
            {wt !== undefined ? `written ${bytesText(wt)}` : ""}
          </span>
        </div>
      )}
      <div className="dgrid dgrid-sm">
        <Chart view={view} title="Temperature" unit="°C" series={temp} height={140} />
        <Chart view={view} title="Read and write speed" unit={ru.unit} series={rates} zero height={140} />
        <Chart view={view} title="Busy" unit="%" series={busy} zero fixed domain={{ lo: 0, hi: 100 }} height={140} />
      </div>
    </article>
  );
}

function DrivesDetail({ view, ix }: { view: HistoryView; ix: Index }) {
  const drives = driveList(ix);
  const disks = diskList(ix);
  const entries = storageEntries(drives, disks);
  const labels = distinctNames(entries.map((e) => ({ label: e.name, e })), (t) => (t.e.drive !== null ? `drive ${t.e.drive}` : `disk ${t.e.disk}`));
  const rIds = view.ids(/^disk\.(\d+)\.read_rate$/);
  const wIds = view.ids(/^disk\.(\d+)\.write_rate$/);
  const totalR = rIds.length > 1 ? sumSeries(rIds.map((id) => view.values(id)!)) : null;
  const totalW = wIds.length > 1 ? sumSeries(wIds.map((id) => view.values(id)!)) : null;
  const max = Math.max(0, ...[totalR, totalW].flatMap((a) => (a ?? []).filter((x): x is number => x !== null)));
  const ru = rateUnit(max);
  const total = some([
    totalR ? { id: "tr", label: "Read", color: S[0], values: totalR.map((x) => (x === null ? null : x / ru.div)) } : null,
    totalW ? { id: "tw", label: "Write", color: S[1], values: totalW.map((x) => (x === null ? null : x / ru.div)) } : null,
  ]);
  return (
    <>
      <p className="dnote">
        Temperatures and lifetime totals come from the drive (SMART); read and write speed and busy time from the Windows disk counters. The two are matched only by the drive's name, never by number.
      </p>
      {total.length > 0 && (
        <Section title="All disks together">
          <Chart view={view} title="Total read and write speed" unit={ru.unit} series={total} zero height={150} />
        </Section>
      )}
      {entries.length === 0 && <p className="empty">No drive readings.</p>}
      <div className="dcards">
        {entries.map((e, i) => (
          <DriveCard key={e.key} view={view} ix={ix} e={e} name={labels[i]} />
        ))}
      </div>
    </>
  );
}

// ---------- host ----------

const TITLES: Record<DetailId, string> = {
  cpu: "CPU package: graphs",
  ccd: "CCD temperatures: graphs",
  volt: "Voltages: graphs",
  gpu: "GPU: graphs",
  drives: "Drives: graphs",
};

export function DetailHost() {
  const id = useStore((s) => s.ui.detail);
  if (!id) return null;
  return <Panel id={id} />;
}

function Panel({ id }: { id: DetailId }) {
  const history = useStore((s) => s.history);
  const ix = useStore((s) => s.ix);
  const showIgpu = useStore((s) => s.prefs.showIgpu);
  const [range, setRange] = useState("all");
  const ms = RANGES.find((r) => r.id === range)?.ms ?? null;
  const view = useMemo(() => viewOf(history, ms), [history, ms]);
  const hasIgpu = id === "gpu" && gpuList(ix).some((g) => g.integrated);
  const n = history.ts.length;
  return (
    <DetailPanel
      title={TITLES[id]}
      subtitle={n < 2 ? "collecting samples…" : `${n} samples, about ${fx(((history.ts[n - 1] - history.ts[0]) / 60000), 1)} min`}
      range={range}
      onRange={setRange}
      onClose={() => setUi({ detail: null })}
      extra={
        hasIgpu ? (
          <button type="button" className="cb-btn cb-mini" aria-pressed={showIgpu} onClick={() => setPrefs({ showIgpu: !showIgpu })}>
            Integrated GPU
          </button>
        ) : undefined
      }
    >
      {id === "cpu" && <CpuDetail view={view} ix={ix} />}
      {id === "ccd" && <CcdDetail view={view} />}
      {id === "volt" && <VoltDetail view={view} ix={ix} />}
      {id === "gpu" && <GpuDetail view={view} ix={ix} />}
      {id === "drives" && <DrivesDetail view={view} ix={ix} />}
    </DetailPanel>
  );
}
