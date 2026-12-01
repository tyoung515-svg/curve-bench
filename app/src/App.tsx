import { EventsDrawer } from "./components/EventsDrawer";
import { Gate } from "./components/Gate";
import { StatusPanel } from "./components/StatusPanel";
import { TopBar } from "./components/TopBar";
import { useRoute } from "./lib/route";
import { dismissNotice, useStore } from "./lib/store";
import { Bench } from "./pages/Bench";
import { Ledger } from "./pages/Ledger";
import { Memory } from "./pages/Memory";
import { Monitor } from "./pages/Monitor";
import { Tune } from "./pages/Tune";

export function App() {
  const route = useRoute();
  const backend = useStore((s) => s.backend);
  const bridge = useStore((s) => s.sysinfo.data?.bridge);
  const notice = useStore((s) => s.notice);
  const connected = backend.state === "connected";

  return (
    <div className="app">
      <TopBar route={route} />
      <StatusPanel />
      {connected && bridge === "down" && (
        <div className="banner" role="status">
          <strong>Sensor bridge is down.</strong> Some sensors may be missing until it comes back. The helper restarts it once on its own.
        </div>
      )}
      {notice && (
        <div className="banner" role="alert" style={{ borderColor: "var(--red)", color: "var(--red-text)", background: "rgba(255,93,93,0.08)" }}>
          <span>{notice.text}</span>
          <button type="button" className="cb-btn cb-mini" onClick={dismissNotice}>
            Dismiss
          </button>
        </div>
      )}
      {connected && <EventsDrawer />}
      {connected ? (
        route === "monitor" ? <Monitor /> : route === "tune" ? <Tune /> : route === "memory" ? <Memory /> : route === "ledger" ? <Ledger /> : <Bench />
      ) : (
        <Gate />
      )}
    </div>
  );
}
