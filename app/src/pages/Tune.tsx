import { useEffect } from "react";
import { DisabledButton, Loading, Tag, Unavailable, V1_WRITE_TIP } from "../components/Ui";
import { shortTime, signed } from "../lib/format";
import { currentProfileId, refreshTune, useStore, type Mode } from "../lib/store";
import { MARK_TAG, markValue, PBO_ROWS, SHAPER_COLS, SHAPER_ROWS, shaperNumber, shaperText, type Mark } from "../lib/tune";

const RULES: Record<Mode, string> = {
  approve: "every live step asks you first.",
  auto: "steps inside the current plan run on their own; anything outside it asks.",
  yolo: "any step inside the hard limits runs without asking.",
};
const MODE_NAME: Record<Mode, string> = { approve: "Approve", auto: "Auto", yolo: "YOLO" };

const VCLS: Record<Mark, string> = { plain: "v-plain", live: "v-live", unver: "v-unver", mism: "v-mism", pend: "v-pend" };
const TCLS: Record<Mark, string> = { plain: "", live: "tag-live", unver: "tag-unver", mism: "tag-mism", pend: "tag-pend" };

function Legend() {
  return (
    <section className="panel" aria-label="How values are marked">
      <div className="legend">
        <strong style={{ fontWeight: 600, fontSize: 13 }}>How values are marked</strong>
        <span>
          <span className="v-plain">-26</span>
          <span className="note">live = BIOS</span>
        </span>
        <span>
          <span className="v-live">-27</span>
          <Tag kind="tag-live">live, last entered</Tag>
          <span className="par">(BIOS -26)</span>
        </span>
        <span>
          <span className="v-unver">-6</span>
          <Tag kind="tag-unver">sent, not verifiable</Tag>
          <span className="par">(BIOS -4)</span>
        </span>
        <span>
          <span className="v-mism">-22</span>
          <Tag kind="tag-mism">differs, not written by us</Tag>
          <span className="par">(BIOS -24)</span>
        </span>
        <span>
          <span className="v-pend">-22</span>
          <Tag kind="tag-pend">pending BIOS</Tag>
        </span>
      </div>
      <p className="note-3">Curve Bench v1 only reads. Every difference you see below is something the BIOS, Ryzen Master or another tool changed, not us.</p>
    </section>
  );
}

function CoPanel() {
  const live = useStore((s) => s.live);
  const bios = useStore((s) => s.bios);
  const sys = useStore((s) => s.sysinfo.data);
  const mode = useStore((s) => s.prefs.mode);
  const liveCo = live.data?.co ?? null;
  const biosCo = bios.data?.co ?? null;
  const n = Math.max(liveCo?.length ?? 0, biosCo?.length ?? 0);
  const perCcd = sys && sys.cpu.ccds > 0 ? Math.ceil(sys.cpu.cores / sys.cpu.ccds) : 0;
  const writable = sys?.caps.co_write ?? false;
  const loading = !live.loaded && !bios.loaded;

  return (
    <section className="panel col-main" aria-label="Per-core Curve Optimizer">
      <div className="panel-h">
        <h2>Per-core Curve Optimizer</h2>
        <Tag>{writable ? "live writable" : "read-only in v1"}</Tag>
        {bios.data?.co_mode && <Tag title="Curve Optimizer mode set in the BIOS">BIOS mode: {bios.data.co_mode}</Tag>}
        <div className="spacer" />
        <DisabledButton title={V1_WRITE_TIP}>Put all back to BIOS</DisabledButton>
      </div>
      {loading && <Loading what="Curve Optimizer values" />}
      {!loading && liveCo === null && live.loaded && (
        <Unavailable what="Live Curve Optimizer read" reason={live.data?.co_reason ?? live.error ?? "The helper did not report one."} />
      )}
      {!loading && biosCo === null && bios.loaded && (
        <Unavailable what="BIOS Curve Optimizer read" reason={bios.error ?? "The BIOS settings did not include a Curve Optimizer table."} />
      )}
      {n > 0 && (
        <div className="scroll-x">
          <table className="co-table">
            <thead>
              <tr>
                <th scope="col">Core</th>
                <th scope="col">Value now</th>
                <th scope="col">State</th>
                <th scope="col">Step live</th>
              </tr>
            </thead>
            <tbody>
              {Array.from({ length: n }, (_, i) => {
                const m = markValue(liveCo?.[i], biosCo?.[i]);
                return (
                  <tr key={i}>
                    <td className="mono nowrap" style={{ color: "var(--text-2)" }}>
                      Core {i}
                      {perCcd ? ` · CCD${Math.floor(i / perCcd)}` : ""}
                    </td>
                    <td className="nowrap">
                      {m.value === null ? <span className="v-dim">n/a</span> : <span className={VCLS[m.mark]}>{signed(m.value)}</span>}{" "}
                      {m.biosParen !== null && <span className="par">(BIOS {signed(m.biosParen)})</span>}
                    </td>
                    <td>
                      {m.source === "bios" ? (
                        <Tag title="The live value could not be read, so this is the BIOS value.">BIOS value only</Tag>
                      ) : MARK_TAG[m.mark] ? (
                        <Tag kind={TCLS[m.mark]}>{MARK_TAG[m.mark]}</Tag>
                      ) : null}
                    </td>
                    <td className="nowrap">
                      <DisabledButton className="cb-btn cb-step" title={V1_WRITE_TIP} label={`Core ${i} one step stronger, live (not available in v1)`}>
                        −1
                      </DisabledButton>{" "}
                      <DisabledButton className="cb-btn cb-step" title={V1_WRITE_TIP} label={`Core ${i} one step weaker, live (not available in v1)`}>
                        +1
                      </DisabledButton>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}
      <p className="note">
        {V1_WRITE_TIP}. When they do, they last until the next reboot and a freeze reboots into the BIOS values. Agent mode {MODE_NAME[mode]}: {RULES[mode]}
      </p>
    </section>
  );
}

function ShaperPanel() {
  const live = useStore((s) => s.live);
  const bios = useStore((s) => s.bios);
  const liveGrid = live.data?.shaper ?? null;
  const biosGrid = bios.data?.shaper ?? null;
  const grid = liveGrid ?? biosGrid;
  const reason = live.data?.shaper_reason;

  return (
    <section className="panel" aria-label="Curve Shaper">
      <div className="panel-h">
        <h2>Curve Shaper</h2>
        {!liveGrid && live.loaded && (
          <Tag kind="tag-unver" title={reason}>
            live read not supported
          </Tag>
        )}
        <Tag>read-only in v1</Tag>
      </div>
      {!liveGrid && live.loaded && reason && (
        <p className="note-3" role="note">
          Why: {reason}
        </p>
      )}
      {!grid && (live.loaded || bios.loaded) && (
        <Unavailable what="Curve Shaper" reason={bios.error ?? reason ?? "Neither the SMU nor the BIOS settings gave a Curve Shaper table."} />
      )}
      {grid && (
        <div className="scroll-x">
          <table>
            <thead>
              <tr>
                <th scope="col">Freq tier</th>
                {SHAPER_COLS.map((c) => (
                  <th scope="col" key={c}>
                    {c}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {SHAPER_ROWS.map((name, r) => (
                <tr key={name}>
                  <th scope="row" style={{ color: "var(--text-2)", borderBottom: "1px solid var(--line-3)" }}>
                    {name}
                  </th>
                  {[0, 1, 2].map((c) => {
                    const cell = grid[r]?.[c];
                    const m = markValue(shaperNumber(liveGrid?.[r]?.[c]), shaperNumber(biosGrid?.[r]?.[c]));
                    const numeric = cell?.state === "enabled" && cell.value !== undefined;
                    return (
                      <td key={c} className="nowrap">
                        <span className={numeric ? VCLS[m.mark] : "v-dim"}>{shaperText(cell)}</span>{" "}
                        {liveGrid && biosGrid && m.biosParen !== null && <span className="par">(BIOS {signed(m.biosParen)})</span>}
                      </td>
                    );
                  })}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      <p className="note">
        {liveGrid ? "Read from the SMU and compared with the BIOS." : "Read from the BIOS settings (NVRAM)."} Each cell is added to the per-core Curve Optimizer value in that frequency tier and
        temperature band.
      </p>
    </section>
  );
}

function PboPanel() {
  const live = useStore((s) => s.live);
  const bios = useStore((s) => s.bios);
  const sys = useStore((s) => s.sysinfo.data);
  const lp = live.data?.pbo ?? null;
  const bp = bios.data?.pbo ?? null;
  const none = !lp && !bp && (live.loaded || bios.loaded);
  return (
    <section className="panel" aria-label="PBO limits">
      <div className="panel-h">
        <h2>PBO limits</h2>
        <Tag>{sys?.caps.pbo_write ? "live writable" : "read-only in v1"}</Tag>
      </div>
      {none && <Unavailable what="PBO limits" reason={live.data?.pbo_reason ?? bios.error ?? "Neither the SMU nor the BIOS gave PBO values."} />}
      {!none &&
        PBO_ROWS.map((row) => {
          const l = lp?.[row.key] ?? null;
          const b = bp?.[row.key] ?? null;
          const m = markValue(l, b);
          return (
            <div className="pbo-row" key={row.key}>
              <span>{row.name}</span>
              <span>
                {m.value === null ? <span className="v-dim">n/a</span> : <span className={VCLS[m.mark]}>{row.format(m.value)}</span>}{" "}
                {m.biosParen !== null && <span className="par">(BIOS {row.format(m.biosParen)})</span>}
                {m.source === "bios" && <span className="par"> BIOS value</span>}
                {m.mark !== "plain" && MARK_TAG[m.mark] && (
                  <>
                    {" "}
                    <Tag kind={TCLS[m.mark]}>{MARK_TAG[m.mark]}</Tag>
                  </>
                )}
              </span>
            </div>
          );
        })}
      <p className="note">Limits are the typed values the BIOS stores, compared with what the SMU reports right now.</p>
    </section>
  );
}

function BiosOnlyPanel() {
  const bios = useStore((s) => s.bios);
  const settings = (bios.data?.settings ?? []).filter((s) => s.form !== "Precision Boost Overdrive");
  return (
    <section className="panel col-main" aria-label="BIOS-only settings">
      <div className="panel-h">
        <h2>BIOS-only settings</h2>
        <Tag>change needs a reboot · read without one</Tag>
      </div>
      {!bios.loaded && <Loading what="BIOS settings" />}
      {bios.loaded && bios.error && <Unavailable what="BIOS settings" reason={bios.error} />}
      {bios.loaded && !bios.error && settings.length === 0 && <p className="empty">No other settings were decoded for this BIOS ({bios.data?.layout}).</p>}
      <div className="bios-grid">
        {settings.map((s) => (
          <div className="bios-row" key={`${s.form}/${s.prompt}/${s.offset}`}>
            <span style={{ color: "var(--text-2)" }}>
              {s.prompt}
              <span className="form">{s.form}</span>
            </span>
            <span className="val">
              <span className="v-plain">{s.text}</span>
              {!s.verified && (
                <Tag kind="tag-unver" title="Decoded from the BIOS variable, but not yet checked against a BIOS screen for this BIOS version.">
                  unverified
                </Tag>
              )}
            </span>
          </div>
        ))}
      </div>
    </section>
  );
}

function CommitPanel() {
  return (
    <section className="panel" style={{ flex: "1 1 420px" }} aria-label="Commit to BIOS">
      <h2 style={{ fontSize: 15, fontWeight: 600 }}>Commit passed steps to the BIOS</h2>
      <p style={{ color: "var(--text-2)" }}>No live changes yet. {V1_WRITE_TIP}: step a core, and once a step passes its test it shows up here as a line to enter in the BIOS.</p>
      <DisabledButton title={V1_WRITE_TIP}>Plan these for the next boot</DisabledButton>
      <p className="note-3">After the reboot, the BIOS read checks every line. A line that does not match stays dashed and is flagged.</p>
    </section>
  );
}

export function Tune() {
  const live = useStore((s) => s.live);
  const bios = useStore((s) => s.bios);
  const smu = useStore((s) => s.sysinfo.data?.smu_version);
  const profile = useStore(currentProfileId);

  useEffect(() => {
    void refreshTune();
  }, []);

  return (
    <div className="page">
      <div className="page-h">
        <h1>Tune{profile ? ` · ${profile}` : ""}</h1>
        <span className="note" style={{ fontSize: 13 }}>
          {bios.data ? `BIOS: read ${shortTime(bios.data.read_at)} from NVRAM (BIOS ${bios.data.bios_version}, ${bios.data.layout})` : bios.error ? "BIOS: not available" : "BIOS: reading…"}
          {" · "}
          {live.data ? `Live: read ${shortTime(live.data.read_at)} from the SMU${smu ? ` (${smu})` : ""}` : live.error ? "Live: not available" : "Live: reading…"}
        </span>
        <button type="button" className="cb-btn cb-mini" onClick={() => void refreshTune()}>
          Read again
        </button>
      </div>
      {(live.error || bios.error) && (
        <div className="reason" role="status">
          {live.error && <div>Live read failed: {live.error}</div>}
          {bios.error && <div>BIOS read failed: {bios.error}</div>}
        </div>
      )}
      <Legend />
      <div className="cols">
        <CoPanel />
        <div className="col-side">
          <ShaperPanel />
          <PboPanel />
        </div>
      </div>
      <div className="cols">
        <BiosOnlyPanel />
        <CommitPanel />
      </div>
    </div>
  );
}
