// Content of each Monitor tile. A row whose sensor is absent is simply not rendered: never a 0.

import type { CSSProperties, ReactNode } from "react";
import { epoch, fx, ghz, gib, rateText, shortTime } from "../lib/format";
import { freeText, USED_EXPLAINED, USED_LABEL, usedOfTotalText, vramOf } from "../lib/gpumem";
import {
  ccdNumbers,
  clockGapPct,
  coreNumbers,
  cpuLabel,
  dimmSlots,
  diskList,
  distinctNames,
  driveList,
  fanKeys,
  fanName,
  gpuList,
  isStretching,
  mainGpu,
  sourceName,
  sourceOf,
  statText,
  type Index,
} from "../lib/sensors";
import { ALARM_LABEL, currentProfileId, setPrefs, setUi, useStore, worstLevel, type CoreView } from "../lib/store";
import type { CbEvent } from "../lib/types";
import { Lamp } from "../components/Ui";

// ---------- small building blocks ----------

/** The grey "min / avg / max" line for one sensor, when the toggle is on. */
function Mam({ id, d, div = 1, className = "mam", style }: { id: string; d: number; div?: number; className?: string; style?: CSSProperties }) {
  const show = useStore((s) => s.prefs.showStats);
  const st = useStore((s) => s.stats?.stats[id]);
  if (!show) return null;
  return (
    <div className={className} style={style}>
      <span className="sr-only">Minimum, average, maximum: </span>
      {statText(st, d, div)}
    </div>
  );
}

function MamInline({ id, d, div = 1 }: { id: string; d: number; div?: number }) {
  const show = useStore((s) => s.prefs.showStats);
  const st = useStore((s) => s.stats?.stats[id]);
  if (!show) return null;
  return (
    <span className="mam">
      {" "}
      <span className="sr-only">Minimum, average, maximum: </span>
      {statText(st, d, div)}
    </span>
  );
}

function Row({ ix, id, label, d, unit, div = 1 }: { ix: Index; id: string; label?: string; d: number; unit: string; div?: number }) {
  const r = ix[id];
  if (!r) return null;
  return (
    <div className="row">
      <span title={label ?? r.label}>{label ?? r.label}</span>
      <span>
        <span className="mono">
          {fx(r.value / div, d)}
          {unit}
        </span>
        <MamInline id={id} d={d} div={div} />
      </span>
    </div>
  );
}

/** The CPU name for the tile header: the helper's system.info, else the device name on a cpu reading. */
export function CpuName({ ix }: { ix: Index }) {
  const sys = useStore((s) => s.sysinfo.data?.cpu.name);
  const name = cpuLabel(sys, ix);
  if (!name) return null;
  return (
    <span className="tile-sub" title={sys || name}>
      {name}
    </span>
  );
}

function Empty({ children = "No sensors reported for this tile." }: { children?: ReactNode }) {
  return <p className="empty">{children}</p>;
}

function Sparkline({ values }: { values: number[] }) {
  if (values.length < 2) return <svg className="spark" aria-hidden="true" viewBox="0 0 120 36" preserveAspectRatio="none" />;
  const lo = Math.min(...values, 40);
  const hi = Math.max(...values, 75);
  const pts = values.map((x, i) => `${i * 2},${(34 - ((x - lo) / (hi - lo)) * 32).toFixed(1)}`).join(" ");
  return (
    <svg className="spark" viewBox="0 0 120 36" preserveAspectRatio="none" aria-hidden="true">
      <polyline points={pts} fill="none" stroke="#4FB3FF" strokeWidth="1.5" vectorEffect="non-scaling-stroke" />
    </svg>
  );
}

/** PBO limit from the SMU if readable, else from the BIOS read. */
function usePbo() {
  const live = useStore((s) => s.live.data?.pbo ?? null);
  const bios = useStore((s) => s.bios.data?.pbo ?? null);
  return { live, bios, pbo: live ?? bios };
}

// ---------- tiles ----------

export function CpuTile({ ix }: { ix: Index }) {
  const hist = useStore((s) => s.tctlHist);
  const { pbo } = usePbo();
  // AMD reports Tctl; Intel the package temperature (cpu.package.temp)
  const tctl = ix["cpu.tctl"] ?? ix["cpu.package.temp"];
  const tempLabel = ix["cpu.tctl"] ? "Tctl" : "Package";
  const pw = ix["cpu.package_power"];
  if (!tctl && !pw) return <Empty />;
  return (
    <>
      <div className="hero">
        {tctl && (
          <div>
            <div className="big" style={{ fontSize: 34 }}>
              {fx(tctl.value, 1)}
              <small> °C</small>
            </div>
            <div className="k" style={{ marginTop: 4 }}>
              {tempLabel}
            </div>
            <Mam id={ix["cpu.tctl"] ? "cpu.tctl" : "cpu.package.temp"} d={1} />
          </div>
        )}
        {pw && (
          <div>
            <div className="big" style={{ fontSize: 22 }}>
              {fx(pw.value, 0)}
              <small style={{ fontSize: 13 }}> W</small>
            </div>
            <div className="k" style={{ marginTop: 4 }}>
              package{pbo?.ppt_w != null ? ` · PPT ${pbo.ppt_w}` : ""}
            </div>
            <Mam id="cpu.package_power" d={0} />
          </div>
        )}
      </div>
      {tctl && <Sparkline values={hist} />}
    </>
  );
}

export function CcdTile({ ix }: { ix: Index }) {
  const { pbo } = usePbo();
  const ccds = ccdNumbers(ix);
  const usage = ix["cpu.usage"];
  if (!ccds.length && !usage) return <Empty />;
  return (
    <>
      {ccds.length > 0 && (
        <div className="kv" style={{ gap: 10 }}>
          {ccds.map((k) => (
            <div key={k}>
              <div className="k">CCD{k}</div>
              <div className="big" style={{ fontSize: 26 }}>
                {fx(ix[`cpu.ccd${k}.temp`].value, 1)}
                <small style={{ fontSize: 13 }}> °C</small>
              </div>
              <Mam id={`cpu.ccd${k}.temp`} d={1} />
            </div>
          ))}
        </div>
      )}
      <Row ix={ix} id="cpu.usage" label="CPU usage" d={0} unit=" %" />
      {pbo?.tctl_max_c != null && <div className="k">Limit {pbo.tctl_max_c} °C (PBO setting)</div>}
    </>
  );
}

const VOLTS: [string, string][] = [
  ["cpu.vcore", "Vcore (SVI3)"],
  ["cpu.vid", "VID"],
  ["cpu.vsoc", "VDDCR_SOC"],
  ["cpu.vmisc", "VDD_MISC"],
  ["cpu.vddio", "VDDIO"],
];

export function VoltTile({ ix }: { ix: Index }) {
  const rows = VOLTS.filter(([id]) => ix[id]);
  if (!rows.length) return <Empty />;
  return (
    <>
      {rows.map(([id, name]) => (
        <div key={id} style={{ display: "flex", flexDirection: "column" }}>
          <div className="row">
            <span>
              {ix[id].label || name}
              {sourceName(ix[id].source) && (
                <span className="src-tag" title="Where this number came from">
                  {sourceName(ix[id].source)}
                </span>
              )}
            </span>
            <span className="mono">{fx(ix[id].value, 3)} V</span>
          </div>
          <Mam id={id} d={3} style={{ textAlign: "right" }} />
        </div>
      ))}
    </>
  );
}

function lastUncleanStop(events: CbEvent[]): CbEvent | null {
  let best: CbEvent | null = null;
  for (const e of events) if (e.kind === "unclean_shutdown" && (!best || epoch(e.ts) > epoch(best.ts))) best = e;
  return best;
}

export function ErrorsTile() {
  const cur = useStore((s) => s.eventsCur);
  const prev = useStore((s) => s.eventsPrev);
  const err = useStore((s) => s.eventsError);
  const alarm = worstLevel(cur);
  const corrected = cur.filter((e) => e.kind === "whea_corrected").length;
  const fatal = cur.filter((e) => e.kind === "whea_fatal").length;
  const stop = lastUncleanStop([...cur, ...prev]);
  return (
    <>
      <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
        <Lamp level={alarm} />
        <span style={{ fontSize: 20, fontWeight: 600 }}>{ALARM_LABEL[alarm]}</span>
      </div>
      {err && <p className="empty">Could not read events: {err}</p>}
      <div className="row">
        <span>WHEA this boot</span>
        <span className="mono">{fatal > 0 ? `${corrected} corrected, ${fatal} fatal` : corrected > 0 ? `${corrected} corrected` : "0"}</span>
      </div>
      <div className="row">
        <span>Last unclean stop</span>
        <span className="mono" style={{ textAlign: "right" }} title="Time the helper found it at boot">
          {stop ? `${shortTime(stop.ts)}${stop.profile ? ` · ${stop.profile}` : ""}` : "none recorded"}
        </span>
      </div>
      <button type="button" className="cb-btn" style={{ alignSelf: "flex-start" }} onClick={() => setUi({ drawer: true })}>
        Open events
      </button>
    </>
  );
}

const CORE_VIEWS: { id: CoreView; label: string }[] = [
  { id: "clock", label: "Clock" },
  { id: "eff", label: "Effective" },
  { id: "gap", label: "Gap" },
];

export function CoreViewSwitch() {
  const view = useStore((s) => s.prefs.coreView);
  return (
    <div role="group" aria-label="Per-core view" style={{ display: "flex", gap: 4 }}>
      {CORE_VIEWS.map((v) => (
        <button key={v.id} type="button" className="cb-btn cb-seg cb-mini" aria-pressed={view === v.id} onClick={() => setPrefs({ coreView: v.id })}>
          {v.label}
        </button>
      ))}
    </div>
  );
}

export function CoresTile({ ix }: { ix: Index }) {
  const view = useStore((s) => s.prefs.coreView);
  const clockMax = useStore((s) => s.clockMax);
  const nums = coreNumbers(ix);
  if (!nums.length) return <Empty />;

  const stretched: string[] = [];
  const rows = nums.map((i) => {
    const clk = ix[`cpu.core.${i}.clock`]?.value;
    const eff = ix[`cpu.core.${i}.eff_clock`]?.value;
    const use = ix[`cpu.core.${i}.usage`]?.value;
    const useMin = ix[`cpu.core.${i}.usage_min`]?.value;
    const gap = clk !== undefined && eff !== undefined ? clockGapPct(clk, eff) : undefined;
    // judged only while BOTH threads of the core are busy; without usage_min nothing is flagged
    const stretch = gap !== undefined && isStretching(useMin, gap);
    if (stretch && view !== "clock") stretched.push(`C${i} ${fx(gap!, 1)}%`);
    const warn = stretch && view !== "clock";
    let outer = 0;
    let inner = 0;
    let text = "n/a";
    if (view === "clock") {
      if (clk !== undefined) { inner = (clk / clockMax) * 100; text = `${ghz(clk)} GHz`; }
    } else if (view === "eff") {
      if (eff !== undefined) { inner = (eff / clockMax) * 100; text = `${ghz(eff)} GHz`; }
    } else if (clk !== undefined && eff !== undefined) {
      outer = (clk / clockMax) * 100;
      inner = (eff / clockMax) * 100;
      text = `${ghz(clk)}→${ghz(eff)}`;
    } else if (clk !== undefined) {
      inner = (clk / clockMax) * 100;
      text = `${ghz(clk)} GHz`;
    }
    return { i, outer: Math.min(100, outer), inner: Math.min(100, inner), text, use, warn, lead: i < 2 };
  });

  const effSource = sourceOf(ix, nums.map((i) => `cpu.core.${i}.eff_clock`));
  const effWhat = effSource === "HWiNFO" ? " (from HWiNFO: the busier thread of the core)" : effSource === "LHM" ? " (from LHM: the average of the core's two threads)" : "";
  const noUsageMin = nums.every((i) => ix[`cpu.core.${i}.usage_min`] === undefined);
  const note =
    view === "gap"
      ? `Grey = reported clock, blue = effective clock, text = reported → effective (GHz). A core is only judged when both of its threads are busy (the less busy one at 95 % or more): with a thread idle the effective clock is an average with an idle thread, so the gap is not stretching.${noUsageMin ? " This helper sends no usage for the less busy thread, so nothing can be judged: one thread idle, or unknown." : ""}`
      : view === "eff"
        ? `Effective clock: the clock averaged over the time the core was actually running${effWhat}. % = usage (the busier thread).`
        : "Reported clock (what the core is asked to run at). % = usage (the busier thread).";

  return (
    <>
      <div className="core-grid" style={{ "--rows": Math.ceil(rows.length / 2) } as CSSProperties}>
        {rows.map((c) => (
          <div className="core" key={c.i}>
            <span className="name">C{c.i}</span>
            <div className="bar-track" role="img" aria-label={`Core ${c.i}: ${c.text}`}>
              {c.outer > 0 && <div className="bar-fill" style={{ width: `${c.outer}%`, background: "var(--bar-grey)" }} />}
              <div className="bar-fill" style={{ width: `${c.inner}%`, background: c.warn ? "var(--amber)" : c.lead ? "var(--blue-2)" : "var(--blue)" }} />
            </div>
            <span className="num" style={{ color: c.warn ? "var(--amber-text)" : "var(--text)" }}>
              {c.text}
            </span>
            <span className="use">{c.use !== undefined ? `${fx(c.use, 0)}%` : ""}</span>
          </div>
        ))}
      </div>
      <div className="k" style={{ lineHeight: 1.45 }}>
        {note}
      </div>
      {view !== "clock" && stretched.length > 0 && (
        <div style={{ display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap" }}>
          <span className="tag tag-warn">clock stretching</span>
          <span style={{ color: "var(--amber-text)", fontSize: 12 }}>{stretched.join(" · ")} below the reported clock at full load</span>
        </div>
      )}
    </>
  );
}

function ramRow(ix: Index, usedId: string, totalId: string, label: string, color: string, title?: string) {
  const used = ix[usedId]?.value;
  const total = ix[totalId]?.value;
  if (used === undefined || total === undefined || total <= 0) return null;
  return (
    <div key={usedId} title={title}>
      <div className="row">
        <span>{label}</span>
        <span className="mono">
          {fx(gib(used), 1)} / {fx(gib(total), 1)} GB
        </span>
      </div>
      <div className="thin">
        <div style={{ width: `${Math.min(100, (used / total) * 100)}%`, background: color }} />
      </div>
      <Mam id={usedId} d={1} div={1024 * 1024 * 1024} />
    </div>
  );
}

export function MemTile({ ix }: { ix: Index }) {
  const bios = useStore((s) => s.bios.data);
  const slots = dimmSlots(ix);
  const gpu0 = mainGpu(gpuList(ix))?.i;
  const ram = ramRow(ix, "mem.ram.used", "mem.ram.total", "System RAM", "var(--blue)");
  const vram = gpu0 !== undefined ? ramRow(ix, `gpu.${gpu0}.vram.used`, `gpu.${gpu0}.vram.total`, "GPU VRAM", "var(--blue-2)", USED_EXPLAINED) : null;
  if (!slots.length && !ram && !vram) return <Empty />;

  const vdd = bios?.settings.find((s) => /memory vdd voltage/i.test(s.prompt))?.text;
  const vddq = bios?.settings.find((s) => /memory vddq voltage/i.test(s.prompt))?.text;
  const volt = (t: string | undefined) => (t && Number.isFinite(parseFloat(t)) ? `${parseFloat(t)} V` : undefined);
  const vText = volt(vdd) && volt(vddq) ? (volt(vdd) === volt(vddq) ? `VDD/VDDQ ${volt(vdd)} (BIOS)` : `VDD ${volt(vdd)} · VDDQ ${volt(vddq)} (BIOS)`) : null;

  return (
    <>
      {slots.map((slot) => {
        const r = ix[`mem.dimm.${slot}.temp`];
        return (
          <div key={slot} style={{ display: "flex", flexDirection: "column", gap: 4 }}>
            <div className="row">
              <span>{r.label || `DIMM ${slot}`}</span>
              <span>
                <span className="mono">{fx(r.value, 1)} °C</span>
                <MamInline id={r.id} d={1} />
              </span>
            </div>
            <div className="dimm-track" role="img" aria-label={`${r.label || slot}: ${fx(r.value, 1)} °C, warn at 50, stop at 60`}>
              <div className="bar-fill" style={{ width: `${Math.max(0, Math.min(100, ((r.value - 20) / 50) * 100))}%`, background: "var(--green)" }} />
              <div className="dimm-mark" title="warn 50 °C" style={{ left: "60%", background: "var(--amber)" }} />
              <div className="dimm-mark" title="stop 60 °C" style={{ left: "80%", background: "var(--red)" }} />
            </div>
          </div>
        );
      })}
      {(ram || vram) && (
        <div className="kv" style={{ marginTop: 2 }}>
          {ram}
          {vram}
        </div>
      )}
      <div className="legend-line">
        {vText && <span>{vText}</span>}
        {vram && <span>VRAM used = {USED_LABEL}</span>}
        {slots.length > 0 && <span style={{ color: "var(--amber-text)" }}>DIMM warn 50 · stop 60 °C</span>}
      </div>
    </>
  );
}

/** Used / total and free for one GPU, the used figure labelled with where it comes from (the driver's total minus free). */
function VramRows({ ix, g }: { ix: Index; g: number }) {
  const v = vramOf(ix, g);
  if (!v) return null;
  return (
    <div className="vram" title={USED_EXPLAINED}>
      <div className="row">
        <span>VRAM used</span>
        <span className="mono">{usedOfTotalText(v)}</span>
      </div>
      <div className="thin" role="img" aria-label={`VRAM used ${usedOfTotalText(v)}, free ${freeText(v)}`}>
        <div style={{ width: `${v.pct}%`, background: "var(--blue-2)" }} />
      </div>
      <Mam id={`gpu.${g}.vram.used`} d={1} div={1024 * 1024 * 1024} />
      <div className="row">
        <span>VRAM free</span>
        <span className="mono">{freeText(v)}</span>
      </div>
      <div className="k vram-src">used = {USED_LABEL}</div>
    </div>
  );
}

/** GDDR effective data rate per pin for a reported memory clock. NVIDIA GDDR6 / GDDR6X: NVML and HWiNFO report half the effective rate
 * (10501 MHz on a 21 Gbps card). Other makers report other fractions, so no rate is claimed for them. */
export function gpuMemRate(clockMhz: number, name: string, integrated: boolean): number | null {
  if (integrated || !/nvidia|geforce|rtx|gtx|quadro/i.test(name)) return null;
  return (clockMhz * 2) / 1000;
}

function MemClockRow({ ix, g, name, integrated }: { ix: Index; g: number; name: string; integrated: boolean }) {
  const r = ix[`gpu.${g}.mem_clock`];
  if (!r) return null;
  const gbps = gpuMemRate(r.value, name, integrated);
  return (
    <div className="row">
      <span title={gbps === null ? "The memory clock the driver reports. Its effective rate depends on the memory type, which is not known for this card." : "The memory clock the driver reports; GDDR6/6X moves data at twice it"}>Memory clock</span>
      <span>
        <span className="mono">
          {fx(r.value, 0)} MHz{gbps !== null ? ` (${gbps.toFixed(1)} Gbps eff.)` : ""}
        </span>
        <MamInline id={`gpu.${g}.mem_clock`} d={0} />
      </span>
    </div>
  );
}

function GpuBlock({ ix, g, name, integrated }: { ix: Index; g: number; name: string; integrated: boolean }) {
  const temp = ix[`gpu.${g}.temp`];
  return (
    <div className="gpu-block" style={{ display: "flex", flexDirection: "column", gap: 8 }}>
      <div className="dev-name" title={name}>
        <span>{name}</span>
        {integrated && <span className="tag">integrated</span>}
      </div>
      {temp && (
        <div className="big" style={{ fontSize: 26 }}>
          {fx(temp.value, 0)}
          <small style={{ fontSize: 13 }}> °C</small>
        </div>
      )}
      <Row ix={ix} id={`gpu.${g}.temp`} label="Temp" d={0} unit=" °C" />
      <Row ix={ix} id={`gpu.${g}.hotspot`} label="Hotspot" d={0} unit=" °C" />
      <Row ix={ix} id={`gpu.${g}.mem_temp`} label="Memory" d={0} unit=" °C" />
      <Row ix={ix} id={`gpu.${g}.power`} label="Power" d={0} unit=" W" />
      <Row ix={ix} id={`gpu.${g}.usage`} label="Usage" d={0} unit=" %" />
      <Row ix={ix} id={`gpu.${g}.core_clock`} label="Core clock" d={0} unit=" MHz" />
      <MemClockRow ix={ix} g={g} name={name} integrated={integrated} />
      <VramRows ix={ix} g={g} />
    </div>
  );
}

export function GpuTile({ ix }: { ix: Index }) {
  const showIgpu = useStore((s) => s.prefs.showIgpu);
  const gpus = gpuList(ix);
  if (!gpus.length) return <Empty />;
  const integrated = gpus.filter((g) => g.integrated);
  // An integrated GPU is hidden behind a toggle, unless it is the only one there is.
  const open = showIgpu || integrated.length === gpus.length;
  const shown = gpus.filter((g) => open || !g.integrated);
  return (
    <>
      {shown.map((g) => (
        <GpuBlock key={g.i} ix={ix} g={g.i} name={g.name} integrated={g.integrated} />
      ))}
      {integrated.length > 0 && integrated.length < gpus.length && (
        <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 8 }}>
          <button type="button" className="cb-btn cb-mini" aria-pressed={showIgpu} onClick={() => setPrefs({ showIgpu: !showIgpu })}>
            {showIgpu ? "Hide" : "Show"} integrated GPU
          </button>
          {!showIgpu && <span className="k">{integrated.map((g) => g.name).join(", ")} hidden</span>}
        </div>
      )}
    </>
  );
}

export function BoardTile({ ix }: { ix: Index }) {
  const fans = fanKeys(ix).filter((k) => ix[`fan.${k}.rpm`]);
  const hasTemps = ix["board.vrm.temp"] || ix["board.chipset.temp"];
  if (!hasTemps && !fans.length) return <Empty />;
  return (
    <>
      <div className="kv">
        <Row ix={ix} id="board.vrm.temp" label="VRM" d={0} unit=" °C" />
        <Row ix={ix} id="board.chipset.temp" label="Chipset" d={0} unit=" °C" />
        {fans.map((k) => (
          <Row key={k} ix={ix} id={`fan.${k}.rpm`} label={fanName(ix, k)} d={0} unit=" rpm" />
        ))}
      </div>
      {fans.length > 0 && <div className="k">Fans are read-only in v1.</div>}
    </>
  );
}

export function DrivesTile({ ix }: { ix: Index }) {
  const drives = driveList(ix).filter((d) => ix[`drive.${d.i}.temp`]);
  const disks = diskList(ix);
  const reads = disks.map((d) => ix[`disk.${d.n}.read_rate`]?.value).filter((v): v is number => v !== undefined);
  const writes = disks.map((d) => ix[`disk.${d.n}.write_rate`]?.value).filter((v): v is number => v !== undefined);
  if (!drives.length && !reads.length && !writes.length) return <Empty />;
  const names = distinctNames(drives, (d) => `drive ${d.i}`);
  const sum = (xs: number[]) => xs.reduce((a, b) => a + b, 0);
  return (
    <>
      {drives.map((d, k) => (
        <div key={d.i} style={{ display: "flex", flexDirection: "column" }}>
          <div className="row">
            <span title={names[k]}>{names[k]}</span>
            <span className="mono">{fx(ix[`drive.${d.i}.temp`].value, 0)} °C</span>
          </div>
          <Mam id={`drive.${d.i}.temp`} d={0} style={{ textAlign: "right" }} />
        </div>
      ))}
      {(reads.length > 0 || writes.length > 0) && (
        <div className="drive-rate">
          <span className="k">All disks</span>
          <span className="mono">
            {reads.length > 0 && <span>R {rateText(sum(reads))}</span>}
            {reads.length > 0 && writes.length > 0 && <span className="sep"> · </span>}
            {writes.length > 0 && <span>W {rateText(sum(writes))}</span>}
          </span>
        </div>
      )}
    </>
  );
}

export function TuneStatusTile() {
  const live = useStore((s) => s.live);
  const bios = useStore((s) => s.bios);
  const runs = useStore((s) => s.runs);
  const profile = useStore(currentProfileId);
  const liveCo = live.data?.co ?? null;
  const biosCo = bios.data?.co ?? null;
  const n = Math.max(liveCo?.length ?? 0, biosCo?.length ?? 0);
  const same = liveCo && biosCo ? liveCo.filter((v, i) => v === biosCo[i]).length : null;
  const pbo = live.data?.pbo ?? bios.data?.pbo ?? null;
  const last = profile ? runs.find((r) => r.profile === profile) : runs[0];
  const lastResult = last && typeof last.data.result === "string" ? last.data.result : null;
  const shaper = live.data?.shaper ? "live = BIOS read" : bios.data?.shaper ? "BIOS only on this firmware" : "not available";

  return (
    <>
      <div style={{ display: "flex", flexWrap: "wrap", gap: "8px 24px" }}>
        <div>
          <div className="k">Per-core CO</div>
          <div style={{ fontWeight: 600 }}>
            {n === 0 ? "not available" : same === null ? `${n} cores, ${liveCo ? "live read only" : "BIOS read only"}` : same === n ? `${n} / ${n} live = BIOS` : `${same} / ${n} live = BIOS`}
          </div>
        </div>
        <div>
          <div className="k">Curve Shaper</div>
          <div style={{ fontWeight: 600 }}>{shaper}</div>
        </div>
        <div>
          <div className="k">PBO limits</div>
          <div style={{ fontWeight: 600 }}>
            {pbo && pbo.ppt_w != null ? [`${pbo.ppt_w} W`, pbo.tdc_a != null ? `${pbo.tdc_a} A` : null, pbo.edc_a != null ? `${pbo.edc_a} A` : null, pbo.scalar != null ? `${pbo.scalar}×` : null].filter(Boolean).join(" · ") : "not available"}
          </div>
        </div>
        {last && (
          <div>
            <div className="k">Last run{profile ? ` on ${profile}` : ""}</div>
            <div style={{ fontWeight: 600 }}>
              {String(last.data.bench ?? "run")}
              {lastResult ? `: ${lastResult}` : ""}
            </div>
          </div>
        )}
      </div>
      <a href="#/tune" style={{ alignSelf: "flex-start" }}>
        Open Tune
      </a>
    </>
  );
}
