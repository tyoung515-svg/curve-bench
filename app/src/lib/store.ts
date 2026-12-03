// One small external store for everything the pages share. Plain TypeScript, read in React with
// useStore(selector). Selectors must return existing references (fields of the state), never new
// arrays or objects, or React re-renders in a loop. That includes `history`: pushSnapshot builds a
// new History per sample and the old one is never mutated, so `s => s.history` is safe, and
// anything derived from it (a window, a score) is computed in the component with useMemo.

import { cpuTimeline, inEffectAt, profileName } from "./ledgerview";
import { useSyncExternalStore } from "react";
import {
  backendRetry,
  backendSetFake,
  backendStatus,
  configLoad,
  configSave,
  inTauri,
  listenAll,
  rpc,
  RpcFail,
} from "./rpc";
import { newestFirst } from "./format";
import { emptyHistory, pushSnapshot, type History } from "./history";
import { indexReadings, type Index } from "./sensors";
import type {
  BackendStatus,
  BenchTests,
  BiosTune,
  CbEvent,
  GpuMemory,
  LedgerRow,
  LiveTune,
  RunProgress,
  Snapshot,
  StatsResult,
  StatusComponent,
  StatusResult,
  SystemInfo,
  TestDef,
} from "./types";
import { ERR } from "./types";

export type Mode = "approve" | "auto" | "yolo";
export type CoreView = "clock" | "eff" | "gap";

export interface Layout {
  order: string[];
  spans: Record<string, number>;
  hidden: Record<string, boolean>;
}

export interface Prefs {
  mode: Mode;
  showStats: boolean;
  coreView: CoreView;
  layout: Layout;
  /** Show the integrated GPU in the GPU tile (hidden by default behind a toggle). */
  showIgpu: boolean;
}

/** The tiles that open a detail panel with graphs. */
export type DetailId = "cpu" | "ccd" | "volt" | "gpu" | "drives";
export const DETAIL_IDS: readonly DetailId[] = ["cpu", "ccd", "volt", "gpu", "drives"];

export interface Res<T> {
  data: T | null;
  /** Message to show where the data would be. null while loading or when fine. */
  error: string | null;
  loaded: boolean;
}

export interface Notice {
  id: number;
  text: string;
}

export interface State {
  backend: BackendStatus;
  /** Bumped whenever a bootstrap finished for the current connection. */
  ready: boolean;
  sysinfo: Res<SystemInfo>;
  snap: Snapshot | null;
  ix: Index;
  stats: StatsResult | null;
  tctlHist: number[];
  /** Every reading's recent values (about 10 minutes), for the detail graphs. */
  history: History;
  /** Highest clock seen this session (MHz), rounded up; keeps the per-core bars stable. */
  clockMax: number;
  live: Res<LiveTune>;
  bios: Res<BiosTune>;
  eventsCur: CbEvent[];
  eventsPrev: CbEvent[];
  eventsError: string | null;
  tests: Res<BenchTests>;
  runs: LedgerRow[];
  /** Ledger rows of kind "event" (the core headroom score reads WHEA history from them). */
  ledgerEvents: LedgerRow[];
  ledgerError: string | null;
  /** The CPU profile row in effect now (not a draft, a planned row or a memory boot; see lib/ledgerview.ts). Its NAME tags runs. */
  profile: LedgerRow | null;
  /** Every profile row (newest first, the last 200, memory boots and drafts included): the probe compare reads the CO of two profiles from them. */
  profiles: LedgerRow[];
  progress: Record<string, RunProgress>;
  notice: Notice | null;
  /** What the helper last said about its connections (the lamps), or null before it said anything on this connection. */
  status: StatusComponent[] | null;
  /** Why the status could not be read (an older helper has no status methods). */
  statusError: string | null;
  /** When the connection to the helper last changed state (RFC 3339), for the helper lamp. */
  helperSince: string | null;
  /** `gpu.memory` (per-process GPU memory): fetched only while the GPU detail panel is open. An older helper has none (`error` says so). */
  gpuMem: Res<GpuMemory>;
  ui: { drawer: boolean; fans: boolean; editing: boolean; detail: DetailId | null; status: boolean };
  prefs: Prefs;
}

export const TILE_TITLES: Record<string, string> = {
  cpu: "CPU package",
  ccd: "CCD temperatures",
  volt: "Voltages",
  errors: "Errors",
  cores: "Per-core clocks",
  mem: "Memory",
  headroom: "Core headroom",
  gpu: "GPU",
  board: "Board and fans",
  drives: "Drives",
  tune: "Tune status",
};

export const DEFAULT_LAYOUT: Layout = {
  order: ["cpu", "ccd", "volt", "errors", "cores", "mem", "headroom", "gpu", "board", "drives", "tune"],
  spans: { cpu: 3, ccd: 3, volt: 3, errors: 3, cores: 7, mem: 5, headroom: 12, gpu: 3, board: 6, drives: 3, tune: 12 },
  hidden: {},
};

export const SPAN_STEPS = [3, 4, 5, 6, 7, 8, 12];

const emptyRes = <T,>(): Res<T> => ({ data: null, error: null, loaded: false });

function initial(): State {
  return {
    backend: { mode: "real", state: "connecting", error: null, endpoint: "", generation: 0 },
    ready: false,
    sysinfo: emptyRes(),
    snap: null,
    ix: {},
    stats: null,
    tctlHist: [],
    history: emptyHistory(),
    clockMax: 5750,
    live: emptyRes(),
    bios: emptyRes(),
    eventsCur: [],
    eventsPrev: [],
    eventsError: null,
    tests: emptyRes(),
    runs: [],
    ledgerEvents: [],
    ledgerError: null,
    profile: null,
    profiles: [],
    progress: {},
    notice: null,
    status: null,
    statusError: null,
    helperSince: null,
    gpuMem: emptyRes(),
    ui: { drawer: false, fans: false, editing: false, detail: null, status: false },
    prefs: { mode: "auto", showStats: true, coreView: "gap", layout: structuredClone(DEFAULT_LAYOUT), showIgpu: false },
  };
}

let state: State = initial();
const subs = new Set<() => void>();

export function getState(): State {
  return state;
}

export function setState(patch: Partial<State> | ((s: State) => Partial<State>)): void {
  const p = typeof patch === "function" ? patch(state) : patch;
  state = { ...state, ...p };
  subs.forEach((f) => f());
  if ("prefs" in p) scheduleSave();
}

function subscribe(f: () => void): () => void {
  subs.add(f);
  return () => subs.delete(f);
}

export function useStore<T>(sel: (s: State) => T): T {
  return useSyncExternalStore(subscribe, () => sel(state));
}

// ---------- prefs (saved in the app config) ----------

let saveTimer: ReturnType<typeof setTimeout> | undefined;
function scheduleSave(): void {
  if (saveTimer) clearTimeout(saveTimer);
  saveTimer = setTimeout(() => {
    const { mode, showStats, coreView, layout, showIgpu } = state.prefs;
    void configSave({ version: 1, mode, showStats, coreView, layout, showIgpu });
  }, 400);
}

export function mergeLayout(saved: unknown): Layout {
  const def = DEFAULT_LAYOUT;
  const l = (saved ?? {}) as Partial<Layout>;
  const known = new Set(def.order);
  const order = [...(Array.isArray(l.order) ? l.order.filter((id) => known.has(id)) : [])];
  for (const id of def.order) if (!order.includes(id)) order.push(id);
  const spans: Record<string, number> = { ...def.spans };
  if (l.spans && typeof l.spans === "object") {
    for (const [id, v] of Object.entries(l.spans)) if (known.has(id) && SPAN_STEPS.includes(v as number)) spans[id] = v as number;
  }
  const hidden: Record<string, boolean> = {};
  if (l.hidden && typeof l.hidden === "object") for (const [id, v] of Object.entries(l.hidden)) if (known.has(id) && v) hidden[id] = true;
  return { order, spans, hidden };
}

export function parsePrefs(saved: Record<string, unknown> | null): Prefs {
  const d = initial().prefs;
  if (!saved) return d;
  const mode = saved.mode === "approve" || saved.mode === "auto" || saved.mode === "yolo" ? saved.mode : d.mode;
  const coreView = saved.coreView === "clock" || saved.coreView === "eff" || saved.coreView === "gap" ? saved.coreView : d.coreView;
  const showStats = typeof saved.showStats === "boolean" ? saved.showStats : d.showStats;
  const showIgpu = typeof saved.showIgpu === "boolean" ? saved.showIgpu : d.showIgpu;
  return { mode, coreView, showStats, layout: mergeLayout(saved.layout), showIgpu };
}

export function setPrefs(patch: Partial<Prefs>): void {
  setState((s) => ({ prefs: { ...s.prefs, ...patch } }));
}
export function setLayout(fn: (l: Layout) => Layout): void {
  setState((s) => ({ prefs: { ...s.prefs, layout: fn(s.prefs.layout) } }));
}
export function setUi(patch: Partial<State["ui"]>): void {
  setState((s) => ({ ui: { ...s.ui, ...patch } }));
}

let noticeId = 0;
export function showNotice(text: string): void {
  setState({ notice: { id: ++noticeId, text } });
}
export function dismissNotice(): void {
  setState({ notice: null });
}

// ---------- loading ----------

const msg = (e: unknown): string => (e instanceof RpcFail ? e.message : String((e as Error)?.message ?? e));

async function loadRes<T>(method: string, params: Record<string, unknown>, gen: number): Promise<Res<T> | null> {
  try {
    const data = await rpc<T>(method, params);
    return gen === state.backend.generation ? { data, error: null, loaded: true } : null;
  } catch (e) {
    return gen === state.backend.generation ? { data: null, error: msg(e), loaded: true } : null;
  }
}

function roundUp250(x: number): number {
  return Math.ceil(x / 250) * 250;
}

export function applySnapshot(s: Snapshot): void {
  const ix = indexReadings(s);
  setState((st) => {
    const t = (ix["cpu.tctl"] ?? ix["cpu.package.temp"])?.value;
    const hist = t === undefined ? st.tctlHist : [...st.tctlHist, t].slice(-60);
    let clockMax = st.clockMax;
    for (const r of s.readings) {
      // the per-core bars scale with the CPU's own clocks: a GPU's memory clock (10 GHz and up) must not stretch them
      if (r.unit === "MHz" && /^cpu\.core\.\d+\./.test(r.id) && r.value > clockMax) clockMax = roundUp250(r.value);
    }
    return { snap: s, ix, tctlHist: hist, history: pushSnapshot(st.history, s), clockMax };
  });
}

export function applyEvent(e: CbEvent): void {
  setState((s) => (s.eventsCur.some((x) => x.id === e.id) ? {} : { eventsCur: [...s.eventsCur, e] }));
}

export function applyProgress(p: RunProgress): void {
  setState((s) => {
    const progress = { ...s.progress, [p.run_id]: p };
    const keys = Object.keys(progress);
    if (keys.length > 20) delete progress[keys[0]];
    return { progress };
  });
  if (p.state !== "running") void refreshLedger();
}

/** Ask the helper where the GPU memory goes (`gpu.memory`). The helper reads its counters at most every 5 s however often this is called. */
export async function refreshGpuMem(): Promise<void> {
  const gen = state.backend.generation;
  try {
    const data = await rpc<GpuMemory>("gpu.memory");
    if (gen === state.backend.generation && data && Array.isArray(data.adapters)) setState({ gpuMem: { data, error: null, loaded: true } });
  } catch (e) {
    // an older helper has no such method; keep what was shown and say why nothing is new
    if (gen === state.backend.generation) setState((s) => ({ gpuMem: { data: s.gpuMem.data, error: msg(e), loaded: true } }));
  }
}

/** `status.update` from the helper: the whole list, replacing the last one. */
export function applyStatus(r: StatusResult): void {
  if (!r || !Array.isArray(r.components)) return;
  setState({ status: r.components, statusError: null });
}

/** Ask the helper for its connection status. `refresh: true` makes it look again now ("check again"). Returns the list, or null when it could not be read. */
export async function refreshStatus(refresh = false): Promise<StatusComponent[] | null> {
  const gen = state.backend.generation;
  try {
    const r = await rpc<StatusResult>("status.get", refresh ? { refresh: true } : {});
    if (gen !== state.backend.generation) return null;
    applyStatus(r);
    return r.components;
  } catch (e) {
    if (gen === state.backend.generation) setState({ statusError: msg(e) });
    return null;
  }
}

export async function refreshStats(): Promise<void> {
  const gen = state.backend.generation;
  try {
    const stats = await rpc<StatsResult>("sensors.stats");
    if (gen === state.backend.generation) setState({ stats });
  } catch {
    /* stats are optional; the rest of the page works without them */
  }
}

export async function resetStats(): Promise<void> {
  try {
    await rpc("sensors.reset_stats");
  } catch (e) {
    showNotice(`Could not reset the min / avg / max numbers: ${msg(e)}`);
  }
  await refreshStats();
}

export async function refreshTune(): Promise<void> {
  const gen = state.backend.generation;
  const [live, bios] = await Promise.all([loadRes<LiveTune>("tune.live", {}, gen), loadRes<BiosTune>("tune.bios", {}, gen)]);
  setState({ ...(live ? { live } : {}), ...(bios ? { bios } : {}) });
}

/** How many profile rows to read: drafts, planned rows, revisions and memory boots all count, and the one in effect must be among them. */
const PROFILE_LIMIT = 200;

/**
 * The CPU profile row in effect now: the newest entry of the CPU timeline that has taken effect (drafts, planned rows and memory boots are
 * not on it). Before 0.2 this was simply the newest profile row, so a planned C11 or a draft revision "C12-r2" tagged runs.
 */
export function profileInEffect(rows: LedgerRow[], now = Date.now()): LedgerRow | null {
  return inEffectAt(cpuTimeline(rows), now)?.row ?? null;
}

/** How many run rows to keep: a probe from a while ago must still be found (the Bench page shows the first 30). */
const RUN_LIMIT = 200;

export async function refreshLedger(): Promise<void> {
  const gen = state.backend.generation;
  try {
    const [runs, profiles] = await Promise.all([
      rpc<{ rows: LedgerRow[] }>("ledger.query", { kind: "run", limit: RUN_LIMIT }),
      rpc<{ rows: LedgerRow[] }>("ledger.query", { kind: "profile", limit: PROFILE_LIMIT }),
    ]);
    // Event rows only feed the core headroom score; an older helper or a failed read must not break the rest.
    const events = await rpc<{ rows: LedgerRow[] }>("ledger.query", { kind: "event", limit: 500 }).catch(() => ({ rows: [] as LedgerRow[] }));
    if (gen === state.backend.generation) {
      const sorted = newestFirst(profiles.rows);
      setState({ runs: newestFirst(runs.rows), ledgerEvents: newestFirst(events.rows), profile: profileInEffect(sorted), profiles: sorted, ledgerError: null });
    }
  } catch (e) {
    if (gen === state.backend.generation) setState({ ledgerError: msg(e) });
  }
}

export async function refreshEvents(): Promise<void> {
  const gen = state.backend.generation;
  try {
    const [cur, prev] = await Promise.all([
      rpc<{ events: CbEvent[] }>("events.list", { boot: "current" }),
      rpc<{ events: CbEvent[] }>("events.list", { boot: "previous" }),
    ]);
    if (gen === state.backend.generation) setState({ eventsCur: cur.events, eventsPrev: prev.events, eventsError: null });
  } catch (e) {
    if (gen === state.backend.generation) setState({ eventsError: msg(e) });
  }
}

/** Everything the pages need, after a (re)connection. Subscriptions live per connection. */
export async function bootstrap(gen: number): Promise<void> {
  setState({ ready: false });
  const [sysinfo, tests] = await Promise.all([loadRes<SystemInfo>("system.info", {}, gen), loadRes<BenchTests>("bench.tests", {}, gen)]);
  if (gen !== state.backend.generation) return;
  setState({ ...(sysinfo ? { sysinfo } : {}), ...(tests ? { tests } : {}) });
  try {
    const snap = await rpc<Snapshot>("sensors.snapshot");
    if (gen === state.backend.generation) applySnapshot(snap);
  } catch {
    /* the subscription below fills it in */
  }
  await Promise.all([
    rpc("sensors.subscribe", { interval_ms: 1000 }).catch(() => undefined),
    rpc("events.subscribe").catch(() => undefined),
    rpc("status.subscribe").catch(() => undefined),
    refreshStatus(),
    refreshEvents(),
    refreshTune(),
    refreshLedger(),
    refreshStats(),
  ]);
  if (gen === state.backend.generation) setState({ ready: true });
}

let started = false;

export async function startApp(): Promise<void> {
  if (started) return;
  started = true;
  const saved = await configLoad();
  setState({ prefs: parsePrefs(saved) });
  // Do not re-save what we just loaded on every start.
  if (saveTimer) clearTimeout(saveTimer);
  if (!inTauri()) {
    setState({ backend: { mode: "real", state: "down", error: "Open Curve Bench from its own window; this page needs the app's Rust core.", endpoint: "", generation: 1 } });
    return;
  }
  await listenAll({
    status: onStatus,
    sensors: applySnapshot,
    event: applyEvent,
    progress: applyProgress,
    statusUpdate: applyStatus,
  });
  onStatus(await backendStatus());
}

/** Forget everything that came from the previous connection (or demo data). Prefs and UI state stay. */
function resetData(): void {
  const fresh = initial();
  setState({
    ready: false,
    sysinfo: fresh.sysinfo,
    snap: null,
    ix: {},
    stats: null,
    tctlHist: [],
    history: fresh.history,
    live: fresh.live,
    bios: fresh.bios,
    eventsCur: [],
    eventsPrev: [],
    eventsError: null,
    tests: fresh.tests,
    runs: [],
    ledgerEvents: [],
    ledgerError: null,
    profile: null,
    profiles: [],
    progress: {},
    status: null,
    statusError: null,
    gpuMem: fresh.gpuMem,
  });
}

let lastGen = -1;
function onStatus(s: BackendStatus): void {
  const prev = state.backend;
  setState({ backend: s, ...(prev.state !== s.state || prev.mode !== s.mode ? { helperSince: new Date().toISOString() } : {}) });
  if (s.state !== "connected") {
    if (prev.state === "connected") resetData();
    return;
  }
  if (s.generation !== lastGen) {
    lastGen = s.generation;
    resetData();
    void bootstrap(s.generation);
  }
}

export async function retryConnection(): Promise<void> {
  try {
    onStatus(await backendRetry());
  } catch {
    /* status events carry the result */
  }
}

export async function setDemo(on: boolean): Promise<void> {
  try {
    onStatus(await backendSetFake(on));
  } catch (e) {
    showNotice(`Could not switch demo data: ${msg(e)}`);
  }
}

// ---------- derived helpers ----------

export type Alarm = "ok" | "warn" | "fail";
export function worstLevel(events: CbEvent[]): Alarm {
  let w: Alarm = "ok";
  for (const e of events) {
    if (e.level === "fail") return "fail";
    if (e.level === "warn") w = "warn";
  }
  return w;
}
export const ALARM_LABEL: Record<Alarm, string> = { ok: "Clean", warn: "Warning", fail: "Fault" };

// ---------- bench ----------

/** Builds the params object from the defaults in a TestDef. */
export function defaultParams(def: TestDef | undefined): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  if (def) for (const [k, spec] of Object.entries(def.params ?? {})) if (spec && "default" in spec) out[k] = spec.default;
  return out;
}

/** The NAME of the CPU profile in effect ("C12", never a revision's row id like "C12-r2"); runs are tagged with it. */
export function currentProfileId(s: State): string | null {
  return s.profile ? profileName(s.profile) : null;
}

export function activeRun(s: State): RunProgress | null {
  for (const p of Object.values(s.progress)) if (p.state === "running") return p;
  return null;
}

/** Starts a test (the caller has already asked for approval where the mode needs it). `params` replaces the test's defaults (a soak sends its own). */
export async function startRun(testId: string, params?: Record<string, unknown>): Promise<void> {
  const s = state;
  const def = s.tests.data?.builtin.find((t) => t.id === testId);
  const profile = currentProfileId(s);
  try {
    await rpc<{ run_id: string }>("bench.run", { test: testId, params: params ?? defaultParams(def), ...(profile ? { profile } : {}) });
  } catch (e) {
    if (e instanceof RpcFail && e.code === ERR.BUSY) showNotice("A test is already running. Stop it first, or wait for it to finish.");
    else if (e instanceof RpcFail && e.code === ERR.LIMIT_REFUSED) {
      const limit = (e.data as { limit?: string } | undefined)?.limit;
      showNotice(`The helper refused this test${limit ? ` (limit: ${limit})` : ""}: ${e.message}`);
    } else showNotice(`Could not start the test: ${msg(e)}`);
  }
}

export async function stopRun(runId: string): Promise<void> {
  try {
    await rpc("bench.stop", { run_id: runId });
  } catch (e) {
    showNotice(`Could not stop the test: ${msg(e)}`);
  }
}
