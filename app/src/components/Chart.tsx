// Plain inline-SVG line chart for the sensor history. No chart library.
//
// Time runs on x (the newest sample at the right, labelled "now"), the value on y with a unit.
// One y scale per chart: two different units are two charts, never a second axis. Hovering (or
// the arrow keys while the chart has focus) shows a crosshair and one readout with every series.
// A series that has no data is never drawn; nothing is ever plotted as 0 for "unknown".

import { useEffect, useRef, useState, type KeyboardEvent, type PointerEvent } from "react";
import { agoText, clockTime } from "../lib/format";
import { GAP_MS } from "../lib/history";

export interface ChartSeries {
  id: string;
  label: string;
  /** CSS colour: one of SERIES, the same for the same sensor everywhere. */
  color: string;
  values: (number | null)[];
  /** A quieter reference line, e.g. the reported clock next to the effective clock. */
  quiet?: boolean;
}

/** Categorical slots in fixed order (validated against the panel surface, see styles.css). */
export const SERIES = [
  "var(--series-1)",
  "var(--series-2)",
  "var(--series-3)",
  "var(--series-4)",
  "var(--series-5)",
  "var(--series-6)",
  "var(--series-7)",
  "var(--series-8)",
] as const;
export const QUIET = "var(--muted)";

export interface Domain {
  lo: number;
  hi: number;
}

/** min / max over several value arrays; zero pulls the lower end down to 0. */
export function domainOf(arrays: (number | null)[][], zero = false): Domain | null {
  let lo = Infinity;
  let hi = -Infinity;
  for (const a of arrays) {
    for (const v of a) {
      if (v === null) continue;
      if (v < lo) lo = v;
      if (v > hi) hi = v;
    }
  }
  if (lo === Infinity) return null;
  if (zero) lo = Math.min(lo, 0);
  return { lo, hi };
}

/** CPU clock graphs run 0..7000 MHz (a Ryzen boosts to about 5.8 GHz, so 7000 leaves headroom without a silly axis). */
export const CLOCK_AXIS_MHZ = 7000;

/** A shared MHz scale for CPU clock charts: 0..7000, grown (to the next 1000) only when a value goes above 7000. */
export function clockScale(arrays: (number | null)[][]): { domain: Domain; ticks: number[] } {
  let top = 0;
  for (const a of arrays) for (const v of a) if (v !== null && v > top) top = v;
  const hi = top > CLOCK_AXIS_MHZ ? Math.ceil(top / 1000) * 1000 : CLOCK_AXIS_MHZ;
  const step = hi <= 10000 ? 2000 : 5000;
  const ticks: number[] = [];
  for (let v = 0; v <= hi; v += step) ticks.push(v);
  return { domain: { lo: 0, hi }, ticks };
}

export function niceTicks(lo: number, hi: number, target = 5): { ticks: number[]; lo: number; hi: number; step: number } {
  if (hi - lo < 1e-9) {
    const pad = Math.abs(hi) * 0.01 || 1;
    lo -= pad;
    hi += pad;
  }
  const rough = (hi - lo) / target;
  const pow = 10 ** Math.floor(Math.log10(rough));
  const n = rough / pow;
  const step = (n <= 1 ? 1 : n <= 2 ? 2 : n <= 5 ? 5 : 10) * pow;
  const start = Math.floor(lo / step + 1e-9) * step;
  const end = Math.ceil(hi / step - 1e-9) * step;
  const ticks: number[] = [];
  for (let v = start; v <= end + step / 2; v += step) ticks.push(Number(v.toFixed(10)));
  return { ticks, lo: start, hi: end, step };
}

const decimalsFor = (step: number): number => Math.max(0, Math.min(4, -Math.floor(Math.log10(step) + 1e-9)));

/** Time ticks, in ms before the newest sample. */
function timeTicks(spanMs: number): number[] {
  const steps = [10, 30, 60, 120, 300, 600].map((s) => s * 1000);
  const step = steps.find((s) => spanMs / s <= 6) ?? steps[steps.length - 1];
  const out: number[] = [];
  for (let k = 0; k * step <= spanMs; k++) out.push(k * step);
  return out;
}

function useWidth(): [React.RefObject<HTMLDivElement | null>, number] {
  const ref = useRef<HTMLDivElement | null>(null);
  const [w, setW] = useState(0);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const read = () => setW(Math.floor(el.getBoundingClientRect().width));
    read();
    if (typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(read);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);
  return [ref, w];
}

function path(ts: number[], values: (number | null)[], x: (t: number) => number, y: (v: number) => number): string {
  let d = "";
  let prevT = -Infinity;
  let open = false;
  for (let i = 0; i < values.length; i++) {
    const v = values[i];
    if (v === null) {
      open = false;
      continue;
    }
    const t = ts[i];
    const cmd = open && t - prevT <= GAP_MS ? "L" : "M";
    d += `${cmd}${x(t).toFixed(1)} ${y(v).toFixed(1)}`;
    open = true;
    prevT = t;
  }
  return d;
}

const nearest = (ts: number[], t: number): number => {
  let lo = 0;
  let hi = ts.length - 1;
  while (hi - lo > 1) {
    const mid = (lo + hi) >> 1;
    if (ts[mid] < t) lo = mid;
    else hi = mid;
  }
  return Math.abs(ts[lo] - t) <= Math.abs(ts[hi] - t) ? lo : hi;
};

export interface LineChartProps {
  title: string;
  /** Unit text for the y axis and the readout, e.g. "°C", "MHz", "MB/s". */
  unit: string;
  ts: number[];
  series: ChartSeries[];
  /** A small multiple: shorter, fewer labels, the title and legend on one line. */
  compact?: boolean;
  height?: number;
  /** A shared scale for a group of charts. Without it the scale follows the data. */
  domain?: Domain | null;
  /** Include 0 in the scale (power, usage, rates, rpm). */
  zero?: boolean;
  /** Use `domain` exactly (usage 0..100), without the margin that keeps lines off the edges. */
  fixed?: boolean;
  /** With `domain` and `fixed`: label these values on the y axis instead of picking "nice" ones (0, 2000, 4000, 6000 on a 0..7000 clock scale). */
  ticks?: number[];
  /** Digits for values in the readout and legend. Default: from the tick step. */
  digits?: number;
  /** Extra line under the title (a one-line note). */
  note?: string;
  /** false: no legend (a group of charts shares one). Default true. */
  legend?: boolean;
}

export function LineChart({ title, unit, ts, series, compact = false, height, domain, zero = false, fixed = false, ticks: fixedTicks, digits, note, legend = true }: LineChartProps) {
  const [ref, measured] = useWidth();
  const [hover, setHover] = useState<number | null>(null);
  const W = measured || 560;
  const H = height ?? (compact ? 86 : 190);
  const m = compact ? { l: 38, r: 8, t: 6, b: 17 } : { l: 48, r: 14, t: 22, b: 38 };
  const pw = Math.max(20, W - m.l - m.r);
  const ph = Math.max(20, H - m.t - m.b);

  const live = series.filter((s) => s.values.some((v) => v !== null));
  const data = domainOf(live.map((s) => s.values), zero);
  const has = live.length > 0 && data !== null && ts.length >= 2;

  let ticks: number[] = [];
  let lo = 0;
  let hi = 1;
  let dig = digits ?? 0;
  let tickDig = 0;
  if (has) {
    const d = domain ?? data!;
    if (fixed && domain && fixedTicks && fixedTicks.length) {
      ticks = fixedTicks;
      lo = domain.lo;
      hi = domain.hi;
      tickDig = 0;
    } else {
      const padv = fixed ? 0 : (d.hi - d.lo) * 0.06;
      const nt = niceTicks(zero && d.lo >= 0 ? 0 : d.lo - padv, d.hi + padv, compact ? 3 : 5);
      ticks = nt.ticks;
      lo = nt.lo;
      hi = nt.hi;
      tickDig = decimalsFor(nt.step);
    }
    if (digits === undefined) dig = tickDig;
  }
  const t0 = ts[0] ?? 0;
  const tN = ts[ts.length - 1] ?? 1;
  const span = Math.max(1, tN - t0);
  const x = (t: number) => m.l + ((t - t0) / span) * pw;
  const y = (v: number) => m.t + ph - ((v - lo) / (hi - lo || 1)) * ph;
  const fmt = (v: number) => v.toFixed(dig);
  const fmtTick = (v: number) => v.toFixed(tickDig);

  const idxAt = (clientX: number, rect: DOMRect): number => nearest(ts, t0 + ((clientX - rect.left - m.l) / pw) * span);
  const onMove = (e: PointerEvent<HTMLDivElement>) => {
    if (!has) return;
    setHover(idxAt(e.clientX, e.currentTarget.getBoundingClientRect()));
  };
  const onKey = (e: KeyboardEvent<HTMLDivElement>) => {
    if (!has) return;
    if (e.key === "ArrowLeft" || e.key === "ArrowRight") {
      e.preventDefault();
      const cur = hover ?? ts.length - 1;
      setHover(Math.max(0, Math.min(ts.length - 1, cur + (e.key === "ArrowLeft" ? -1 : 1) * (e.shiftKey ? 10 : 1))));
    } else if (e.key === "Escape" && hover !== null) {
      // Esc clears the readout first; the panel's own Esc handler only closes when nothing is shown
      e.stopPropagation();
      setHover(null);
    }
  };

  const last = (s: ChartSeries): number | null => {
    for (let i = s.values.length - 1; i >= 0; i--) if (s.values[i] !== null) return s.values[i];
    return null;
  };
  const summary = has
    ? `${title}, ${unit}: ${live.map((s) => `${s.label} ${last(s) !== null ? fmt(last(s)!) : "no value"}`).join(", ")}; range ${fmt(data!.lo)} to ${fmt(data!.hi)} over ${agoText(span).replace("-", "")}`
    : `${title}: no data yet`;
  const hx = hover !== null ? x(ts[hover]) : 0;
  const tipRight = hover !== null && hx > W * 0.55;

  return (
    <figure className={compact ? "chart chart-compact" : "chart"}>
      <figcaption className="chart-h">
        <span className="chart-title">{title}</span>
        <span className="chart-unit">{unit}</span>
        {live.length > 1 && legend && (
          <ul className="chart-legend" aria-label={`${title} legend`}>
            {live.map((s) => (
              <li key={s.id}>
                <span className="key" style={{ background: s.color }} aria-hidden="true" />
                <span>{s.label}</span>
                {!compact && last(s) !== null && <span className="mono chart-now">{fmt(last(s)!)}</span>}
              </li>
            ))}
          </ul>
        )}
        {live.length === 1 && last(live[0]) !== null && (
          <span className="chart-now mono" title="Newest value">
            {fmt(last(live[0])!)} {unit}
          </span>
        )}
      </figcaption>
      {note && <div className="chart-note">{note}</div>}
      <div
        ref={ref}
        className="chart-plot"
        style={{ height: H }}
        tabIndex={has ? 0 : -1}
        role="img"
        aria-label={summary}
        onPointerMove={onMove}
        onPointerLeave={() => setHover(null)}
        onKeyDown={onKey}
        onBlur={() => setHover(null)}
      >
        {!has ? (
          <div className="chart-empty">{ts.length < 2 ? "Collecting samples…" : "No sensor data for this graph."}</div>
        ) : (
          <>
            <svg width={W} height={H} viewBox={`0 0 ${W} ${H}`} aria-hidden="true">
              {ticks.map((v) => (
                <g key={v}>
                  <line className="cg-grid" x1={m.l} x2={m.l + pw} y1={y(v)} y2={y(v)} />
                  <text className="cg-ax" x={m.l - 6} y={y(v) + 3.5} textAnchor="end">
                    {fmtTick(v)}
                  </text>
                </g>
              ))}
              <line className="cg-base" x1={m.l} x2={m.l + pw} y1={m.t + ph} y2={m.t + ph} />
              {compact ? (
                <>
                  <text className="cg-ax" x={m.l} y={H - 4} textAnchor="start">
                    {agoText(span)}
                  </text>
                  <text className="cg-ax" x={m.l + pw} y={H - 4} textAnchor="end">
                    now
                  </text>
                </>
              ) : (
                <>
                  {timeTicks(span).map((k) => {
                    const tx = x(tN - k);
                    return (
                      <g key={k}>
                        <line className="cg-base" x1={tx} x2={tx} y1={m.t + ph} y2={m.t + ph + 4} />
                        <text className="cg-ax" x={tx} y={m.t + ph + 16} textAnchor={k === 0 ? "end" : "middle"}>
                          {agoText(k)}
                        </text>
                      </g>
                    );
                  })}
                  <text className="cg-ax cg-ax-title" x={m.l + pw / 2} y={H - 4} textAnchor="middle">
                    time before now
                  </text>
                  <text className="cg-ax cg-ax-title" x={m.l - 6} y={11} textAnchor="end">
                    {unit}
                  </text>
                </>
              )}
              {live.map((s) => (
                <path
                  key={s.id}
                  d={path(ts, s.values, x, y)}
                  fill="none"
                  style={{ stroke: s.quiet ? QUIET : s.color }}
                  strokeWidth={s.quiet ? 1.5 : compact ? 1.75 : 2}
                  strokeLinejoin="round"
                  strokeLinecap="round"
                  opacity={s.quiet ? 0.85 : 1}
                />
              ))}
              {hover !== null && (
                <g>
                  <line className="cg-cross" x1={hx} x2={hx} y1={m.t} y2={m.t + ph} />
                  {live.map((s) => {
                    const v = s.values[hover];
                    return v === null || v === undefined ? null : <circle key={s.id} cx={hx} cy={y(v)} r={4} className="cg-dot" style={{ fill: s.quiet ? QUIET : s.color }} />;
                  })}
                </g>
              )}
            </svg>
            {hover !== null && (
              <div className="chart-tip" style={tipRight ? { right: W - hx + 10, top: m.t } : { left: hx + 10, top: m.t }} role="status">
                <div className="tip-t">{clockTime(new Date(ts[hover]).toISOString())}</div>
                {live.map((s) => {
                  const v = s.values[hover];
                  return (
                    <div className="tip-r" key={s.id}>
                      <span className="key" style={{ background: s.quiet ? QUIET : s.color }} aria-hidden="true" />
                      <span className="tip-v mono">{v === null || v === undefined ? "n/a" : `${fmt(v)} ${unit}`}</span>
                      <span className="tip-l">{s.label}</span>
                    </div>
                  );
                })}
              </div>
            )}
          </>
        )}
      </div>
    </figure>
  );
}
