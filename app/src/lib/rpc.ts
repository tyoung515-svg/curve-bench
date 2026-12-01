import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type { BackendStatus, CbEvent, RpcErrorShape, RunProgress, Snapshot, StatusResult } from "./types";

export class RpcFail extends Error {
  code: number;
  data?: unknown;
  constructor(e: RpcErrorShape) {
    super(e.message);
    this.name = "RpcFail";
    this.code = e.code;
    this.data = e.data;
  }
}

export function inTauri(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

function asFail(e: unknown): RpcFail {
  if (e && typeof e === "object" && "code" in e && "message" in e) return new RpcFail(e as RpcErrorShape);
  return new RpcFail({ code: -32603, message: typeof e === "string" ? e : String((e as Error)?.message ?? e) });
}

/** JSON-RPC call to benchd (or the fake) through the Rust core. Throws RpcFail. */
export async function rpc<T>(method: string, params: Record<string, unknown> = {}): Promise<T> {
  if (!inTauri()) throw new RpcFail({ code: -33001, message: "Not running inside the Curve Bench app." });
  try {
    return (await invoke("rpc", { method, params })) as T;
  } catch (e) {
    throw asFail(e);
  }
}

export async function backendStatus(): Promise<BackendStatus> {
  return (await invoke("backend_status")) as BackendStatus;
}
export async function backendRetry(): Promise<BackendStatus> {
  return (await invoke("backend_retry")) as BackendStatus;
}
export async function backendSetFake(enabled: boolean): Promise<BackendStatus> {
  return (await invoke("backend_set_fake", { enabled })) as BackendStatus;
}

export async function configLoad(): Promise<Record<string, unknown> | null> {
  if (inTauri()) {
    try {
      return ((await invoke("config_load")) as Record<string, unknown> | null) ?? null;
    } catch {
      return null;
    }
  }
  try {
    const s = localStorage.getItem("cb-config");
    return s ? (JSON.parse(s) as Record<string, unknown>) : null;
  } catch {
    return null;
  }
}

export async function configSave(value: Record<string, unknown>): Promise<void> {
  if (inTauri()) {
    try {
      await invoke("config_save", { value });
    } catch {
      /* the app keeps working with in-memory settings */
    }
    return;
  }
  try {
    localStorage.setItem("cb-config", JSON.stringify(value));
  } catch {
    /* ignore */
  }
}

export interface Handlers {
  status: (s: BackendStatus) => void;
  sensors: (s: Snapshot) => void;
  event: (e: CbEvent) => void;
  progress: (p: RunProgress) => void;
  statusUpdate: (r: StatusResult) => void;
}

/** Subscribes to the Rust core's forwarded notifications. Returns an unsubscribe function. */
export async function listenAll(h: Handlers): Promise<() => void> {
  if (!inTauri()) return () => {};
  const offs: UnlistenFn[] = await Promise.all([
    listen<BackendStatus>("cb:backend-status", (e) => h.status(e.payload)),
    listen<Snapshot>("cb:sensors-update", (e) => h.sensors(e.payload)),
    listen<CbEvent>("cb:events-new", (e) => h.event(e.payload)),
    listen<RunProgress>("cb:bench-progress", (e) => h.progress(e.payload)),
    listen<StatusResult>("cb:status-update", (e) => h.statusUpdate(e.payload)),
  ]);
  return () => offs.forEach((f) => f());
}
