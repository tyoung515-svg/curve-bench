// Wire types, mirrored by hand from crates/cb-types/src/lib.rs (source of truth).
// Do not add fields here that the contract does not have.

export type Ts = string;

export interface SystemInfo {
  v: number;
  cpu: { name: string; codename: string; cores: number; threads: number; ccds: number };
  board: { vendor: string; model: string; bios_version: string; bios_date: string | null };
  smu_version: string | null;
  os: string;
  caps: Caps;
  benchd_version: string;
  /** "up" | "down" | "n/a" */
  bridge: string;
}

export interface Caps {
  co_read: boolean;
  co_write: boolean;
  pbo_read: boolean;
  pbo_write: boolean;
  shaper_read: boolean;
  shaper_write: boolean;
  nvram_read: boolean;
  ifr_layout: string | null;
  sensors: boolean;
  dimm_temps: boolean;
  fans_read: boolean;
  fans_write: boolean;
}

export interface Reading {
  id: string;
  label: string;
  group: string;
  unit: string;
  value: number;
  core?: number;
  /** 0.2: the hardware's own name (cpu, gpu, drive and disk readings the source can name). */
  device?: string;
  /** 0.2: true only on readings of an integrated GPU; absent otherwise. */
  integrated?: boolean;
  /** 0.2 fix: where the number came from, on cpu.core.<n>.eff_clock, cpu.core.<n>.vid and cpu.vid: "hwinfo" (HWiNFO shared memory) | "lhm" (LibreHardwareMonitor). */
  source?: "lhm" | "hwinfo" | string;
}

export interface Snapshot {
  ts: Ts;
  readings: Reading[];
}

export interface Stat {
  min: number;
  avg: number;
  max: number;
  n: number;
}

export interface StatsResult {
  since: Ts;
  stats: Record<string, Stat>;
}

export interface Pbo {
  ppt_w: number | null;
  tdc_a: number | null;
  edc_a: number | null;
  scalar: number | null;
  tctl_max_c: number | null;
  boost_override_mhz: number | null;
}

export type CellState = "auto" | "enabled" | "disabled";
export interface ShaperCell {
  state: CellState;
  value?: number;
}
/** 5 tiers (Min, Low, Med, High, Max) x 3 temperature bands (low, med, high). */
export type ShaperGrid = ShaperCell[][];

export interface LiveTune {
  read_at: Ts;
  co: number[] | null;
  co_reason?: string;
  pbo: Pbo | null;
  pbo_reason?: string;
  shaper: ShaperGrid | null;
  shaper_reason?: string;
}

export interface BiosSetting {
  form: string;
  prompt: string;
  text: string;
  raw: number | null;
  offset: number;
  verified: boolean;
}

export interface BiosTune {
  read_at: Ts;
  bios_version: string;
  var: string;
  guid: string;
  layout: string;
  co_mode: string | null;
  co: number[] | null;
  pbo: Pbo | null;
  shaper: ShaperGrid | null;
  settings: BiosSetting[];
}

export type Level = "ok" | "warn" | "fail";
export type EventKind =
  | "whea_corrected"
  | "whea_fatal"
  | "unclean_shutdown"
  | "test_fail"
  | "temp_warn"
  | "temp_stop"
  | "dimm_temp"
  | "bridge_down"
  | "gpu_xid";

export interface CbEvent {
  id: string;
  ts: Ts;
  level: Level;
  kind: EventKind;
  title: string;
  core?: number;
  cpu?: number;
  bank?: number;
  bank_name?: string;
  status?: string;
  detail: string;
  profile: string | null;
  source: string;
}

export interface TestDef {
  id: string;
  name: string;
  /** "builtin" | "recipe" */
  kind: string;
  /** 0.2: which part of the Bench page it belongs to: "quick" | "soak" | "memory". Absent (an older helper) = quick. */
  group?: "quick" | "soak" | "memory" | string;
  /** param name -> { type, default, min?, max? }. Soak params add type "time" (format "HH:MM", optional) and "recipe" (the id of an approved recipe). */
  params: Record<string, { type: string; default?: unknown; min?: number; max?: number; format?: string; optional?: boolean; /** type "choice": the allowed values (the probe's `load`). */ options?: string[] }>;
  destructive: boolean;
}

export interface Recipe {
  id: string;
  tool: string;
  launch: { exe: string; args: string[]; cwd: string; env: Record<string, string> };
  done: unknown;
  fail: unknown;
  result: unknown;
  timeout_min: number;
  approved_by: string | null;
  approved_at: Ts | null;
}

export type RunState = "running" | "passed" | "failed" | "stopped";
export interface RunProgress {
  run_id: string;
  test: string;
  state: RunState;
  pct: number;
  crumb: string;
  started: Ts;
  ended: Ts | null;
  result: unknown;
}

export interface LedgerRow {
  id: string;
  kind: "run" | "event" | "profile" | string;
  ts: Ts;
  profile: string | null;
  data: Record<string, unknown>;
}

/** One core's means over the counted samples of the core probe (0.2). A missing sensor is omitted, never 0. */
export interface ProbeCore {
  core: number;
  samples: number;
  eff_mhz?: number;
  clock_mhz?: number;
  usage_pct?: number;
  /** Mean usage of the core's LESS busy thread (the probe loads both SMT siblings, so this is about 100). Absent in probes taken before the fix. */
  usage_min_pct?: number;
  vid_v?: number;
  power_w?: number;
  tctl_c?: number;
  ccd_temp_c?: number;
  vcore_v?: number;
}

/** `data.probe` of a ledger run row, and `RunProgress.result` of a passed probe (0.2). */
export interface ProbeResult {
  secs_per_core: number;
  load: string;
  profile?: string | null;
  /** "spin" | "heavy" | "low": what ran on the cores. Absent in a probe taken before the options existed (a spin). Probes are only compared like with like. */
  load_kind?: string;
  /** Heavy load only: the code that ran, "avx2+fma" | "scalar". */
  kernel?: string;
  /** Low load only: the power plan's maximum processor state (percent) the cores ran under. */
  max_cpu_state_pct?: number;
  cores: ProbeCore[];
}

/** `RunProgress.result.live` while an overnight soak runs (0.2). */
export interface SoakLive {
  kind: string;
  /** 1-based cycle (for soak_heavy: the iteration of the recipe). */
  cycle: number;
  /** "catch" | "idle-transition" | "idle" | "heavy" */
  phase: string;
  detail: string;
  elapsed_s: number;
  remaining_s: number;
  ends_at: Ts;
  cycles_done: number;
  whea: number;
}

/** `data.summary` of a soak's ledger run row, and `RunProgress.result.soak` (0.2). */
export interface SoakSummary {
  kind: string;
  /** "finished" | "stopped" | "aborted" | "interrupted" */
  outcome: string;
  planned_hours: number;
  ran_hours: number;
  cycles: number;
  cycles_complete: number;
  whea: { total: number; by_core: Record<string, number> };
  unclean_shutdowns: number;
  tctl_peak_c?: number;
  ccd_peak_c: Record<string, number>;
  dimm_peak_c: Record<string, number>;
  /** "held" | "not_held: <why>" | "not_available: <why>" */
  keep_awake: string;
  power?: { plan?: string; ac_sleep_min?: number; idle_min?: number; idle_source?: string; may_sleep: boolean; note?: string };
  iterations?: { n: number; outcome: string; seconds: number; reason?: string }[];
  interrupted?: boolean;
  text: string;
}

export interface BenchTests {
  builtin: TestDef[];
  recipes: Recipe[];
}

/** Status lamps (0.2). `off` = not running or not applicable, never a fault by itself. */
export type ComponentState = "ok" | "warn" | "fail" | "off";
/** The component ids, in display order. `helper` is the app's own; benchd never sends it. */
export const STATUS_IDS = ["helper", "bridge", "driver", "hwinfo", "events", "bios", "smu"] as const;
export type StatusId = (typeof STATUS_IDS)[number];

export interface StatusComponent {
  id: string;
  label: string;
  state: ComponentState;
  detail: string;
  /** When `state` last changed (RFC 3339); absent when unknown. */
  since?: Ts;
  /** The app works without it: absence is `off`, never `warn` or `fail`. */
  optional: boolean;
}

/** `status.get` result and `status.update` params. */
export interface StatusResult {
  components: StatusComponent[];
}

/** `gpu.memory` (0.2): what Windows' GPU counters say, per adapter and per process. */
export interface GpuMemProcess {
  pid: number;
  /** Executable file name; absent when the process was gone from the process list. */
  name?: string;
  /** Dedicated memory this process holds on the adapter, bytes. */
  dedicated: number;
}
export interface GpuMemAdapter {
  /** `i` of the `gpu.<i>.*` sensors this adapter is, or null when it could not be matched. */
  gpu: number | null;
  luid: string;
  name?: string;
  dedicated_total?: number;
  /** What Windows says the applications hold on this adapter (not the driver's total - free). */
  dedicated_used?: number;
  processes: GpuMemProcess[];
  process_count: number;
}
export interface GpuMemory {
  ts: Ts;
  adapters: GpuMemAdapter[];
  note: string;
}

// ---- app-local (Tauri side) ----
export interface BackendStatus {
  mode: "real" | "fake";
  state: "connecting" | "connected" | "down";
  error: string | null;
  endpoint: string;
  generation: number;
}

export interface RpcErrorShape {
  code: number;
  message: string;
  data?: unknown;
}

export const ERR = {
  NOT_IN_V1: -32001,
  UNSUPPORTED: -32002,
  LIMIT_REFUSED: -32003,
  BUSY: -32004,
  BRIDGE_DOWN: -32005,
  NOT_FOUND: -32006,
  /** app-local: helper not reachable */
  HELPER_UNAVAILABLE: -33001,
  /** app-local: helper did not answer */
  HELPER_TIMEOUT: -33002,
} as const;
