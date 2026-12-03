import { fx } from "../lib/format";
import { fanKeys, fanName } from "../lib/sensors";
import { setUi, useStore } from "../lib/store";

/** v1: fans are read-only. The panel says so and lists what the helper can read. */
export function FanPanel() {
  const ix = useStore((s) => s.ix);
  const caps = useStore((s) => s.sysinfo.data?.caps);
  const keys = fanKeys(ix);
  return (
    <section className="panel panel-strong drawer" aria-label="Fan curves">
      <div className="panel-h">
        <h2>Fan curves</h2>
        <span className="tag tag-warn">fan control comes in v1.1</span>
        <div className="spacer" />
        <button type="button" className="cb-btn" onClick={() => setUi({ fans: false })}>
          Close
        </button>
      </div>
      <p style={{ color: "var(--text-2)", fontSize: 13 }}>
        In v1 Curve Bench only reads your fans; the board (BIOS) keeps running them. Fan control comes in v1.1. It is planned with a floor per fan, every fan and the pump
        at 100 % above 85 °C on any source, and control handed back to the BIOS curve if Curve Bench exits or stops answering.
      </p>
      {caps && !caps.fans_read && keys.length === 0 && <p className="reason">This board does not report fan speeds to the helper.</p>}
      {keys.length === 0 ? (
        <p className="empty">No fans reported.</p>
      ) : (
        <div className="fan-list" role="list" aria-label="Fans, read only">
          {keys.map((k) => {
            const rpm = ix[`fan.${k}.rpm`];
            const duty = ix[`fan.${k}.duty`];
            return (
              <div className="fan-row" role="listitem" key={k}>
                <span>{fanName(ix, k)}</span>
                <span className="mono" style={{ color: "var(--text-2)" }}>
                  {rpm ? `${fx(rpm.value, 0)} rpm` : "rpm n/a"}
                  {duty ? ` · ${fx(duty.value, 0)}%` : ""}
                </span>
              </div>
            );
          })}
        </div>
      )}
    </section>
  );
}
