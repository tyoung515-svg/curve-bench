import { retryConnection, setDemo, useStore } from "../lib/store";
import { inTauri } from "../lib/rpc";

/** Shown instead of a page while there is no helper connection. Never a blank page. */
export function Gate() {
  const backend = useStore((s) => s.backend);
  const connecting = backend.state === "connecting";
  const native = inTauri();
  return (
    <div className="gate">
      <section className="panel" role="status" aria-live="polite">
        <h1>{connecting ? "Connecting to the helper…" : "Helper not running"}</h1>
        {connecting ? (
          <p>Looking for the Curve Bench helper (benchd).</p>
        ) : (
          <>
            <p>
              Curve Bench reads your CPU, board and sensors through a small background helper. It is not answering, so there is nothing to show yet. If you just
              installed Curve Bench, restart the PC once; otherwise start the Curve Bench helper service and press Retry.
            </p>
            {backend.error && (
              <p>
                <code>{backend.error}</code>
              </p>
            )}
          </>
        )}
        <div className="btn-row">
          <button type="button" className="cb-btn cb-primary" onClick={() => void retryConnection()} disabled={!native}>
            Retry
          </button>
          <button type="button" className="cb-btn" onClick={() => void setDemo(true)} disabled={!native}>
            Use demo data
          </button>
        </div>
        <p className="note-3">Curve Bench keeps retrying every couple of seconds. Demo data is made up: it lets you look around without the helper and never touches your hardware.</p>
      </section>
    </div>
  );
}
