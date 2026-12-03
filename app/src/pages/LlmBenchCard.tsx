import { useCallback, useEffect, useRef, useState } from "react";
import { rpc } from "../lib/rpc";

/** One `stat_json` block from benchd's llmbench (median, min, max, spread_pct). */
interface Stat {
  median: number;
  min: number;
  max: number;
  spread_pct: number;
}
interface LlmResult {
  target: "builtin" | "linked";
  mode: string;
  model?: string;
  url?: string;
  result: {
    estimate: boolean;
    runs: number;
    prompt_tokens?: number;
    decode_tokens: number;
    prefill_tps: Stat | null;
    ttft_ms: Stat | null;
    decode_tps: Stat | null;
    decode_power_w: Stat | null;
    decode_tps_per_w: Stat | null;
    decode_j_per_token?: Stat | null;
    decode_kwh_per_mtok?: Stat | null;
    /** energy per million input / cached-input / output tokens (llama.cpp servers) */
    energy_kwh_per_mtok?: { input: Stat | null; cached_input: Stat | null; output: Stat | null };
    decode_gbs_est?: number;
    decode_gibs_est?: number;
    peak_of?: "vram" | "dram";
    /** MBU: memory bandwidth utilization, effective / peak of VRAM (gpu) or RAM (cpu) */
    mbu_pct_est?: number;
  };
}
interface LlmStatus {
  state: "idle" | "running" | "done" | "failed";
  started: string | null;
  finished: string | null;
  lines: string[];
  results: LlmResult[];
  /** newest result per target (gpu, cpu, linked), kept across runs */
  latest: LlmResult[];
  error: string | null;
  builtin: { name: string; size_bytes: number; downloaded: boolean; bench_set: string };
  /** the MoE model for split mode; local_copy = an identical file already on this PC (linked in, no download) */
  moe?: { name: string; size_bytes: number; downloaded: boolean; local_copy: boolean };
}

const PRICE_KEY = "cb.llm.price_per_kwh";

/** $ per 1M tokens from kWh per 1M tokens x the user's electricity price. */
function dollars(kwh: Stat | null | undefined, price: number | null): string {
  if (!kwh || price === null) return "–";
  const d = kwh.median * price;
  return d >= 0.01 ? `$${d.toFixed(3)}` : `$${d.toPrecision(2)}`;
}

function cell(s: Stat | null | undefined, digits: number): string {
  if (!s) return "–";
  const v = s.median.toLocaleString(undefined, { minimumFractionDigits: digits, maximumFractionDigits: digits });
  return `${v} ±${Math.round(s.spread_pct / 2)}%`;
}

/** LLM bench (docs/LLM-BENCH.md): the built-in Qwen3.5-0.8B on GPU and/or CPU, or a linked local server. Read-only towards the model server. */
export function LlmBenchCard() {
  const [st, setSt] = useState<LlmStatus | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [download, setDownload] = useState(false);
  const [url, setUrl] = useState("");
  const [priceText, setPriceText] = useState(() => localStorage.getItem(PRICE_KEY) ?? "");
  const price = (() => {
    const v = parseFloat(priceText);
    return Number.isFinite(v) && v >= 0 ? v : null;
  })();
  const savePrice = (t: string) => {
    setPriceText(t);
    localStorage.setItem(PRICE_KEY, t);
  };
  const timer = useRef<number | null>(null);

  const poll = useCallback(async () => {
    try {
      setSt(await rpc<LlmStatus>("llm.bench.status"));
      setErr(null);
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
    }
  }, []);

  useEffect(() => {
    void poll();
    const running = st?.state === "running";
    timer.current = window.setInterval(() => void poll(), running ? 1000 : 10000);
    return () => {
      if (timer.current !== null) window.clearInterval(timer.current);
    };
  }, [poll, st?.state]);

  const start = async (params: Record<string, unknown>) => {
    try {
      await rpc("llm.bench.start", params);
      setErr(null);
      await poll();
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
    }
  };

  const running = st?.state === "running";
  const needsModel = st ? !st.builtin.downloaded : false;
  const builtinBlocked = running || (needsModel && !download);
  const sizeMb = st ? Math.round(st.builtin.size_bytes / 1e6) : 532;

  const inputStyle = { minHeight: 32, padding: "0 10px", borderRadius: 8, border: "1px solid var(--btn-border)", background: "var(--panel-2)", color: "var(--text)" };
  const latest = st?.latest ?? [];

  return (
    <article className="card" aria-label="LLM bench">
      <div className="card-h">
        <h3 style={{ margin: 0 }}>LLM bench</h3>
        <span className={`tag ${running ? "tag-warn" : st?.state === "failed" ? "tag-fail" : st?.state === "done" ? "tag-ok" : ""}`}>{st?.state ?? "…"}</span>
      </div>

      <div style={{ display: "flex", gap: 20, flexWrap: "wrap", alignItems: "flex-start" }}>
        {/* left: what to run */}
        <div style={{ flex: "1 1 380px", display: "flex", flexDirection: "column", gap: 10 }}>
          <p className="note" style={{ margin: 0 }}>
            Prefill (compute) and decode (memory) speed of a fixed prompt set, with power from the energy counters. Built-in:{" "}
            <strong>{st?.builtin.name ?? "Qwen3.5-0.8B Q4_K_M"}</strong>, the score that compares across machines. Never changes your model servers.
          </p>
          {needsModel && (
            <label className="note" style={{ display: "flex", gap: 8, alignItems: "center" }}>
              <input type="checkbox" checked={download} onChange={(e) => setDownload(e.target.checked)} />
              Download the built-in model first ({sizeMb} MB from Hugging Face, checked by SHA-256)
            </label>
          )}
          <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
            <button type="button" className="cb-btn" disabled={builtinBlocked} onClick={() => void start({ mode: "gpu", download })}>
              Run on GPU
            </button>
            <button type="button" className="cb-btn" disabled={builtinBlocked} onClick={() => void start({ mode: "cpu", download })}>
              Run on CPU
            </button>
            <button type="button" className="cb-btn" disabled={builtinBlocked} onClick={() => void start({ mode: "both", download })}>
              Run both
            </button>
            <button
              type="button"
              className="cb-btn"
              disabled={running || (!!st?.moe && !st.moe.downloaded && !st.moe.local_copy && !download)}
              title={st?.moe ? `${st.moe.name}: GPU holds the shared layers, the expert weights stay in system RAM (llama.cpp --cpu-moe). Power = GPU board + CPU package.` : undefined}
              onClick={() => void start({ mode: "split", download })}
            >
              Run MoE split
            </button>
          </div>
          {st?.moe && !st.moe.downloaded && (
            <p className="note" style={{ margin: 0 }}>
              MoE split uses {st.moe.name} ({(st.moe.size_bytes / 1e9).toFixed(1)} GB).{" "}
              {st.moe.local_copy ? "An identical copy is already on this PC; it will be linked in, no download." : "Tick the download box above to fetch it."}
            </p>
          )}
          <div style={{ display: "flex", gap: 8, flexWrap: "wrap", alignItems: "center" }}>
            <input
              type="text"
              className="mono"
              placeholder="Link your server: http://127.0.0.1:PORT"
              value={url}
              onChange={(e) => setUrl(e.target.value)}
              style={{ ...inputStyle, flex: "1 1 220px" }}
            />
            <button type="button" className="cb-btn" disabled={running || !url.trim()} onClick={() => void start({ url: url.trim(), runs: 3 })}>
              Bench linked server
            </button>
          </div>
          {err && (
            <p className="note" role="alert" style={{ color: "var(--red-text)", margin: 0 }}>
              {err}
            </p>
          )}
          {st?.state === "failed" && st.error && (
            <p className="note" role="alert" style={{ color: "var(--red-text)", margin: 0 }}>
              {st.error}
            </p>
          )}
          {st && st.lines.length > 0 && (
            <pre className="mono note" style={{ margin: 0, maxHeight: 130, overflow: "auto", whiteSpace: "pre-wrap" }}>
              {st.lines.slice(-8).join("\n")}
            </pre>
          )}
        </div>

        {/* right: what it costs, provider-style */}
        <div style={{ flex: "1 1 340px", display: "flex", flexDirection: "column", gap: 8 }} aria-label="Cost per million tokens">
          <label className="note" style={{ display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap" }}>
            Electricity price
            <input type="number" min="0" step="0.01" className="mono" placeholder="0.15" value={priceText} onChange={(e) => savePrice(e.target.value)} style={{ ...inputStyle, width: 90 }} />
            per kWh <span style={{ opacity: 0.7 }}>(saved on this PC only)</span>
          </label>
          <table aria-label="Electricity cost per million tokens">
            <thead>
              <tr>
                <th style={{ textAlign: "left" }}>Per 1M tokens</th>
                <th style={{ textAlign: "right" }}>Input</th>
                <th style={{ textAlign: "right" }}>Cached input</th>
                <th style={{ textAlign: "right" }}>Output</th>
              </tr>
            </thead>
            <tbody>
              {latest.length === 0 && (
                <tr>
                  <td colSpan={4} className="note">
                    Run a bench to fill this in.
                  </td>
                </tr>
              )}
              {latest.map((r, i) => {
                const e = r.result.energy_kwh_per_mtok;
                const k = (s: Stat | null | undefined) => (s ? `${s.median.toPrecision(3)} kWh` : "–");
                return (
                  <tr key={i}>
                    <td>{r.target === "linked" ? "linked" : r.mode === "split" ? "MoE SPLIT" : r.mode.toUpperCase()}</td>
                    <td className="mono" style={{ textAlign: "right" }} title={k(e?.input)}>{price === null ? k(e?.input) : dollars(e?.input, price)}</td>
                    <td className="mono" style={{ textAlign: "right" }} title={k(e?.cached_input)}>{price === null ? k(e?.cached_input) : dollars(e?.cached_input, price)}</td>
                    <td className="mono" style={{ textAlign: "right" }} title={k(e?.output)}>{price === null ? k(e?.output) : dollars(e?.output, price)}</td>
                  </tr>
                );
              })}
            </tbody>
          </table>
          <p className="note" style={{ margin: 0 }}>
            {price === null ? "Shown in kWh until you enter a price. " : "Hover a price for its kWh. "}
            Electricity only, for the GPU board (GPU mode) or CPU package (CPU mode): not the whole PC at the wall, and no hardware cost. Cached input =
            a prompt served from llama.cpp's prompt cache.
          </p>
        </div>
      </div>

      {latest.length > 0 && (
        <table aria-label="LLM bench results">
          <thead>
            <tr>
              <th style={{ textAlign: "left" }}>Target</th>
              <th style={{ textAlign: "right" }}>Prefill tok/s</th>
              <th style={{ textAlign: "right" }}>TTFT ms</th>
              <th style={{ textAlign: "right" }}>Decode tok/s</th>
              <th style={{ textAlign: "right" }}>Watts</th>
              <th style={{ textAlign: "right" }}>tok/s per W</th>
              <th style={{ textAlign: "right" }} title="Energy per generated token: watts / tok/s. kWh per single token is about 1e-7, so shown per million tokens; hover a value for joules per token. GPU board or CPU package only, not the whole PC at the wall.">kWh / 1M tok</th>
              <th style={{ textAlign: "right" }} title="Effective bandwidth: model weight bytes x decode tok/s (KV-cache reads not included, so the real figure is a little higher)">Effective GiB/s</th>
              <th style={{ textAlign: "right" }} title="Memory bandwidth utilization: effective GiB/s divided by the peak of the memory holding the weights (VRAM for GPU, RAM for CPU)">MBU</th>
            </tr>
          </thead>
          <tbody>
            {latest.map((r, i) => (
              <tr key={i}>
                <td>
                  {r.target === "linked" ? `linked ${r.url ?? ""}` : r.mode === "split" ? "MoE SPLIT" : r.mode.toUpperCase()}
                  {r.result.estimate && <span className="tag tag-warn" style={{ marginLeft: 6 }}>estimate</span>}
                </td>
                <td className="mono" style={{ textAlign: "right" }}>{cell(r.result.prefill_tps, 0)}</td>
                <td className="mono" style={{ textAlign: "right" }}>{cell(r.result.ttft_ms, 0)}</td>
                <td className="mono" style={{ textAlign: "right" }}>{cell(r.result.decode_tps, 1)}</td>
                <td className="mono" style={{ textAlign: "right" }}>{cell(r.result.decode_power_w, 0)}</td>
                <td className="mono" style={{ textAlign: "right" }}>{cell(r.result.decode_tps_per_w, 2)}</td>
                <td className="mono" style={{ textAlign: "right" }} title={r.result.decode_j_per_token ? `${r.result.decode_j_per_token.median.toFixed(3)} J per token` : undefined}>
                  {cell(r.result.decode_kwh_per_mtok, 3)}
                </td>
                <td className="mono" style={{ textAlign: "right" }} title={r.mode === "split" ? "Not estimated for MoE: each token reads only the active experts, split between VRAM and RAM" : undefined}>
                  {r.result.decode_gibs_est !== undefined ? r.result.decode_gibs_est.toFixed(1) : "–"}
                </td>
                <td className="mono" style={{ textAlign: "right" }} title={r.result.peak_of === "dram" ? "of the RAM peak" : r.result.peak_of === "vram" ? "of the VRAM peak" : "peak unknown (RAM speed needs the helper to run as root)"}>
                  {r.result.mbu_pct_est !== undefined ? `${Math.round(r.result.mbu_pct_est)}% ${r.result.peak_of === "dram" ? "RAM" : "VRAM"}` : "–"}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {latest.length > 0 && (
        <p className="note" style={{ margin: 0 }}>
          Latest result per target. Median of {latest[0].result.runs} runs; ± is half the min–max spread, so a change smaller than that is noise. GPU
          watts are the board, CPU watts the package. A 0.8B model cannot fill a big GPU: per-token overhead, not memory, limits it, so its MBU stays
          low. Bench a larger model you run (link it above) to see the card's real ceiling. {st?.finished ? `Finished ${new Date(st.finished).toLocaleTimeString()}.` : ""}
        </p>
      )}
    </article>
  );
}
