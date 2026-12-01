// The owner's real probe (Ryzen 9 9950X, profile C10, 2026-12-01 14:41, both SMT threads loaded, 7-9 W per core), as test data for the score and
// the probe compare. Every core sat at its Fmax with no stretching, so this probe ranks the voltage a core needs at Fmax, not its stability.
// Only the tests import this file. The mock helper (scripts/mock-benchd.mjs) carries its own copy of the same numbers.

import type { LedgerRow, ProbeCore, ProbeResult } from "./types";
import type { CoreError } from "./score";

/** [CO, effective MHz, VID V, power W] per core. CCD1's clocks were all about 5450 MHz (the two threads of a core at the same clock). */
export const REAL_ROWS: [number, number, number, number][] = [
  [-26, 5781, 1.22, 7.2], // 0
  [-25, 5772, 1.214, 7.3], // 1  (WHEA x12 history, frozen)
  [-26, 5768, 1.249, 7.8], // 2
  [-26, 5770, 1.252, 7.8], // 3
  [-25, 5769, 1.254, 7.9], // 4
  [-25, 5767, 1.261, 8.0], // 5
  [-25, 5763, 1.309, 9.2], // 6
  [-25, 5767, 1.298, 8.9], // 7
  [-21, 5450, 1.265, 7.4], // 8
  [-22, 5452, 1.248, 7.2], // 9
  [-22, 5449, 1.253, 7.4], // 10
  [-21, 5451, 1.251, 7.4], // 11
  [-24, 5450, 1.236, 7.1], // 12
  [-24, 5448, 1.246, 7.2], // 13
  [-21, 5451, 1.281, 7.9], // 14
  [-21, 5450, 1.269, 7.7], // 15
];

export const REAL_CO_C10: number[] = REAL_ROWS.map((r) => r[0]);

/** The planned C11: every core two steps deeper. */
export const REAL_CO_C11: number[] = REAL_CO_C10.map((c) => c - 2);

export const realCore = (core: number, over: Partial<ProbeCore> = {}): ProbeCore => {
  const [, eff, vid, w] = REAL_ROWS[core];
  return { core, samples: 10, eff_mhz: eff, clock_mhz: eff + 10, usage_pct: 99.6, usage_min_pct: 99.3, vid_v: vid, power_w: w, tctl_c: 66, ccd_temp_c: 64, vcore_v: 1.2, ...over };
};

export const realProbe = (over: Partial<ProbeResult> = {}, patch: (c: ProbeCore) => ProbeCore = (c) => c): ProbeResult => ({
  secs_per_core: 15,
  load: "2 threads (both SMT siblings), spin, pinned",
  profile: "C10",
  load_kind: "spin",
  cores: REAL_ROWS.map((_, i) => patch(realCore(i))),
  ...over,
});

/** Twelve WHEA events on core 1 (the frozen core), as the ledger counts them. */
export const REAL_ERRORS: CoreError[] = Array.from({ length: 12 }, (_, i) => ({ core: 1, kind: "whea" as const, ts: `2026-11-29T18:${String(10 + i).padStart(2, "0")}:00+07:00`, profile: "C9" }));

export const profileRow = (name: string, co: number[], ts = "2026-12-01T12:00:00+07:00"): LedgerRow => ({ id: name, kind: "profile", ts, profile: name, data: { co } });
export const probeRow = (id: string, profile: string, ts: string, probe: ProbeResult): LedgerRow => ({ id, kind: "run", ts, profile, data: { bench: "Core probe", result: "pass", probe } });
