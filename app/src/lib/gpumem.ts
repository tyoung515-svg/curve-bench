// GPU memory figures for the GPU tile and detail panel (pure, no React).
//
// `gpu.<i>.vram.used` is the graphics driver's total minus free, so it reads about 0.35-0.65 GB above what applications hold and above
// HWiNFO's "Allocated". HWiNFO's "GPU Memory Available" is the free amount. The UI shows used, total and free together and says where
// "used" comes from. `gpu.memory` (when the helper has it) adds what Windows counts per process.

import { gib } from "./format";
import type { Index } from "./sensors";
import type { GpuMemAdapter, GpuMemory } from "./types";

/** Printed next to the used figure everywhere it is shown. */
export const USED_LABEL = "driver: total − free";

/** Printed next to the process list (the helper sends the same sentence in `note`). */
export const SHARED_NOTE = "Shared memory counts under each process.";

/** The two numbers behind the "used" figure, for a tooltip and the detail panel's note. */
export const USED_EXPLAINED =
  "Used is the graphics driver's total minus its free amount. It reads about 0.35 to 0.65 GB above what applications hold, and above HWiNFO's “Allocated”. HWiNFO's “GPU Memory Available” is the free amount.";

export interface Vram {
  /** Driver total minus free, bytes (`gpu.<i>.vram.used`). */
  used: number;
  total: number;
  /** total - used, never negative. */
  free: number;
  /** used / total, 0..100. */
  pct: number;
}

/** Used, total and free of one GPU from the latest readings; null when either sensor is missing (never a made-up 0). */
export function vramOf(ix: Index, g: number): Vram | null {
  const used = ix[`gpu.${g}.vram.used`]?.value;
  const total = ix[`gpu.${g}.vram.total`]?.value;
  if (used === undefined || total === undefined || !Number.isFinite(used) || !Number.isFinite(total) || total <= 0) return null;
  return { used, total, free: Math.max(0, total - used), pct: Math.max(0, Math.min(100, (used / total) * 100)) };
}

/** "8.3" for bytes, one decimal, in the UI's GB (1024^3). */
export const gbText = (bytes: number, d = 1): string => gib(bytes).toFixed(d);

/** "8.3 / 16.0 GB" */
export const usedOfTotalText = (v: Vram): string => `${gbText(v.used)} / ${gbText(v.total)} GB`;

/** "7.7 GB" */
export const freeText = (v: Vram): string => `${gbText(v.free)} GB`;

/** The adapter the helper matched to `gpu.<g>`, or null (an older helper, no counters, or the adapter was not matched). */
export function adapterFor(mem: GpuMemory | null | undefined, g: number): GpuMemAdapter | null {
  return mem?.adapters.find((a) => a.gpu === g) ?? null;
}

/** "MB" below 1 GB, else "GB", with the digits that keep two or three figures: 1.2 GB, 612 MB, 48 MB. */
export function sizeText(bytes: number): string {
  const mb = bytes / (1024 * 1024);
  if (mb >= 1024) return `${(mb / 1024).toFixed(1)} GB`;
  return `${Math.round(mb)} MB`;
}

/** How the process list is named when the executable's name is gone from the process list. */
export const processName = (p: { pid: number; name?: string }): string => p.name || `pid ${p.pid}`;

/** How many processes the list leaves out (the helper cuts it to its biggest few). */
export const hiddenCount = (a: GpuMemAdapter): number => Math.max(0, a.process_count - a.processes.length);

/**
 * Windows' own figure for what applications hold on this GPU, shown beside the driver's used figure (never instead of it). Null when the
 * helper did not send it. It is sampled by the helper up to 5 s before the sensor readings, so the two are not subtracted on screen.
 */
export function heldByApps(a: GpuMemAdapter | null): number | null {
  return a && a.dedicated_used !== undefined ? a.dedicated_used : null;
}
