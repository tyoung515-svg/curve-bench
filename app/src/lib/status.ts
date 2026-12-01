// The connection lamps: pure logic (state to colour, what to show before the helper has answered, the one app-side component, the
// summary line). Everything here is tested in status.test.ts; the components only draw what these functions return.

import { epoch, dayTime, shortTime } from "./format";
import type { BackendStatus, ComponentState, StatusComponent } from "./types";
import { STATUS_IDS } from "./types";

export type Tone = "green" | "amber" | "red" | "grey";

/** `ok` green, `warn` amber, `fail` red, `off` grey. `off` is grey whether or not the component is optional: nothing about "off" is an alarm. */
export function tone(state: string): Tone {
  switch (state) {
    case "ok":
      return "green";
    case "warn":
      return "amber";
    case "fail":
      return "red";
    default:
      return "grey"; // off, and any state a newer helper might invent: unknown is grey, never a false alarm and never a false "ok"
  }
}

/** The state as the stylesheet's lamp class knows it (`lamp-ok`, `lamp-warn`, `lamp-fail`, `lamp-off`). */
export function lampState(state: string): ComponentState {
  return state === "ok" || state === "warn" || state === "fail" ? state : "off";
}

export const SHORT_NAME: Record<string, string> = {
  helper: "Helper",
  bridge: "Bridge",
  driver: "Driver",
  hwinfo: "HWiNFO",
  events: "Events",
  bios: "BIOS",
  smu: "SMU",
};

const LABELS: Record<string, string> = {
  helper: "Helper (benchd)",
  bridge: "Sensor bridge",
  driver: "PawnIO driver",
  hwinfo: "HWiNFO shared memory",
  events: "Event log watch",
  bios: "BIOS settings (NVRAM)",
  smu: "SMU access",
};

/** Words for the state, for screen readers and the panel. */
export function stateWord(c: Pick<StatusComponent, "state" | "optional">): string {
  switch (lampState(c.state)) {
    case "ok":
      return "OK";
    case "warn":
      return "Warning";
    case "fail":
      return "Fault";
    default:
      return c.optional ? "Off (optional)" : "Off";
  }
}

/** The accessible name of a lamp: what it is, how it is, and why. */
export function lampLabel(c: StatusComponent): string {
  return `${SHORT_NAME[c.id] ?? c.label}: ${stateWord(c).toLowerCase()}. ${c.detail}`;
}

/** The app's own component: its connection to the helper. benchd never sends this one. */
export function helperComponent(b: BackendStatus, since?: string): StatusComponent {
  const base = { id: "helper", label: LABELS.helper, optional: false, ...(since ? { since } : {}) };
  const demo = b.mode === "fake";
  switch (b.state) {
    case "connected":
      return { ...base, state: "ok", detail: demo ? "Showing built-in demo data. No helper is involved and nothing here comes from your PC." : "Connected to the helper (benchd)." };
    case "connecting":
      return { ...base, state: "warn", detail: b.generation > 0 ? "Reconnecting to the helper (benchd)…" : "Connecting to the helper (benchd)…" };
    default:
      return {
        ...base,
        state: "fail",
        detail: `Not connected to the helper (benchd).${b.error ? ` ${b.error}` : ""} Curve Bench retries every couple of seconds.`,
      };
  }
}

const OPTIONAL_IDS: ReadonlySet<string> = new Set(["hwinfo"]);

function placeholder(id: string, detail: string): StatusComponent {
  return { id, label: LABELS[id] ?? id, state: "off", detail, optional: OPTIONAL_IDS.has(id) };
}

/**
 * The seven lamps in display order: the app's own `helper`, then what the helper reported. While the app is not connected, or the helper is
 * older than the status methods, the others are grey placeholders that say so: stale answers from an earlier connection are never shown.
 * A component the helper reports that this app does not know is kept (after the known ones); a `helper` sent by the helper is ignored.
 */
export function mergeStatus(helper: StatusComponent, benchd: StatusComponent[] | null, connected: boolean): StatusComponent[] {
  const out: StatusComponent[] = [helper];
  const rest = STATUS_IDS.filter((id) => id !== "helper");
  if (!connected) return [...out, ...rest.map((id) => placeholder(id, "Unknown: not connected to the helper."))];
  if (benchd === null) return [...out, ...rest.map((id) => placeholder(id, "Unknown: the helper has not reported its status (yet)."))];
  const byId = new Map(benchd.filter((c) => c.id !== "helper").map((c) => [c.id, c] as const));
  for (const id of rest) out.push(byId.get(id) ?? placeholder(id, "Unknown: this helper does not report it."));
  for (const c of benchd) if (c.id !== "helper" && !(rest as readonly string[]).includes(c.id)) out.push(c);
  return out;
}

export interface Summary {
  fail: number;
  warn: number;
  /** `off` on a component that is not optional (unknown or not available): counted, but never red or amber. */
  unavailable: number;
  /** The worst of the four, for the one-line headline. */
  worst: "ok" | "warn" | "fail";
  text: string;
}

export function summarize(list: StatusComponent[]): Summary {
  const fail = list.filter((c) => lampState(c.state) === "fail").length;
  const warn = list.filter((c) => lampState(c.state) === "warn").length;
  const unavailable = list.filter((c) => lampState(c.state) === "off" && !c.optional).length;
  const parts: string[] = [];
  if (fail) parts.push(fail === 1 ? "1 fault" : `${fail} faults`);
  if (warn) parts.push(warn === 1 ? "1 warning" : `${warn} warnings`);
  if (unavailable) parts.push(`${unavailable} not available`);
  return { fail, warn, unavailable, worst: fail ? "fail" : warn ? "warn" : "ok", text: parts.length ? parts.join(", ") : "All connections are fine" };
}

/**
 * Off because it cannot be known (the bridge is not answering, the helper is not connected or too old): the detail starts with "Unknown".
 * Nothing can be done about such a lamp from its own row.
 */
export function isUnknown(c: Pick<StatusComponent, "state" | "detail">): boolean {
  return lampState(c.state) === "off" && c.detail.startsWith("Unknown");
}

/**
 * The HWiNFO row offers its action only when sharing is known not to be live: `warn` (stale or stopped) or `off`. Never when it works, never on
 * another row, and never when the state is simply unknown (switching HWiNFO's sharing on would not help a bridge that is down).
 */
export function showHwinfoFix(c: Pick<StatusComponent, "id" | "state" | "detail">): boolean {
  return c.id === "hwinfo" && (c.state === "warn" || c.state === "off") && !isUnknown(c);
}

/** What the "check again" button reports for the HWiNFO row. */
export function recheckMessage(c: StatusComponent | undefined): string {
  if (!c) return "The helper did not report HWiNFO.";
  if (c.state === "ok") return "HWiNFO is sharing again.";
  if (c.state === "warn") return `HWiNFO is still not updating. ${c.detail}`;
  return "HWiNFO is still not sharing. Check that Shared Memory Support is ticked and that you pressed OK.";
}

/** The steps of the guided panel. Curve Bench cannot do any of them for you. */
export const HWINFO_STEPS: readonly string[] = [
  "Open HWiNFO (start it if it is not running).",
  "Open its Settings and go to General / User interface.",
  "Tick Shared Memory Support and press OK.",
];

export const HWINFO_NOTE = "The free version of HWiNFO switches this off again after 12 hours; HWiNFO Pro does not have that limit. Curve Bench never changes HWiNFO for you.";

/** "since 14:02" today, "since 30 Nov 14:02" on another day, "" when unknown. */
export function sinceText(since: string | undefined, nowMs: number): string {
  const t = epoch(since);
  if (!t) return "";
  const a = new Date(t);
  const b = new Date(nowMs);
  const sameDay = a.getFullYear() === b.getFullYear() && a.getMonth() === b.getMonth() && a.getDate() === b.getDate();
  return `since ${sameDay ? shortTime(since) : dayTime(since)}`;
}
