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
  | "bridge_down";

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
  /** param name -> { type, default, min?, max? } */
  params: Record<string, { type: string; default?: unknown; min?: number; max?: number }>;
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

export interface BenchTests {
  builtin: TestDef[];
  recipes: Recipe[];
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
