import { profileName } from "../lib/ledgerview";
import type { Route } from "../lib/route";
import { ALARM_LABEL, setDemo, setPrefs, setUi, useStore, worstLevel, type Mode } from "../lib/store";
import { StatusLamps } from "./StatusPanel";

const MODES: { id: Mode; label: string; tip: string }[] = [
  { id: "approve", label: "Approve", tip: "Ask before every test" },
  { id: "auto", label: "Auto", tip: "Start tests without asking (writes arrive in a later version)" },
  { id: "yolo", label: "YOLO", tip: "Start anything inside the hard limits without asking" },
];

const NAV: { id: Route; label: string; preview?: boolean }[] = [
  { id: "monitor", label: "Monitor" },
  { id: "tune", label: "Tune" },
  { id: "bench", label: "Bench" },
  { id: "memory", label: "Memory", preview: true },
  { id: "ledger", label: "Ledger", preview: true },
];

export function TopBar({ route }: { route: Route }) {
  const mode = useStore((s) => s.prefs.mode);
  const events = useStore((s) => s.eventsCur);
  const drawer = useStore((s) => s.ui.drawer);
  const profile = useStore((s) => s.profile);
  const backend = useStore((s) => s.backend);
  const known = useStore((s) => s.backend.state === "connected" && s.ready);
  const alarm = worstLevel(events);
  const label = known ? ALARM_LABEL[alarm] : "No data";
  const status = typeof profile?.data?.status === "string" ? profile.data.status : null;
  const profileId = profile ? profileName(profile) : null;

  return (
    <header className="bar">
      <div className="brand">
        <svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="#4FB3FF" strokeWidth="2" strokeLinecap="round" aria-hidden="true">
          <path d="M3 17c3 0 4-10 7-10s3 6 5 6 3-4 6-4" />
        </svg>
        <span className="brand-name">Curve Bench</span>
        {import.meta.env.DEV && backend.mode === "real" && (
          <button type="button" className="pill" onClick={() => void setDemo(true)} title="Development builds only: show built-in demo data instead of the helper.">
            dev: use demo data
          </button>
        )}
        {backend.mode === "fake" && (
          <button type="button" className="pill" onClick={() => void setDemo(false)} title="Showing built-in demo data, not your PC. Click to switch to the real helper.">
            demo data · switch off
          </button>
        )}
      </div>
      <nav className="nav" aria-label="Main">
        {NAV.map((n) => (
          <a key={n.id} className={`cb-nav${route === n.id ? " cb-nav-on" : ""}`} href={`#/${n.id}`} aria-current={route === n.id ? "page" : undefined}>
            {n.label}
            {n.preview && (
              <span className="preview-badge" title="Preview: works, but its layout and storage may still change">
                Preview
              </span>
            )}
          </a>
        ))}
      </nav>
      <div className="spacer" />
      <div className="bar-right">
        {profileId && (
          <span className="profile-chip">
            Profile <strong>{profileId}</strong>
            {status ? ` · ${status}` : ""}
          </span>
        )}
        <div role="group" aria-label="Agent mode" style={{ display: "flex", gap: 4 }}>
          {MODES.map((m) => (
            <button
              key={m.id}
              type="button"
              className={`cb-btn cb-seg${m.id === "yolo" ? " cb-seg-yolo" : ""}`}
              aria-pressed={mode === m.id}
              title={m.tip}
              onClick={() => setPrefs({ mode: m.id })}
            >
              {m.label}
            </button>
          ))}
        </div>
        <StatusLamps />
        <button
          type="button"
          className="cb-btn lamp-btn"
          aria-expanded={drawer}
          aria-label={known ? `Error light: ${label}. ${drawer ? "Close" : "Open"} events` : "Error light: no data, the helper is not connected"}
          disabled={!known}
          onClick={() => setUi({ drawer: !drawer })}
        >
          <span className={`lamp lamp-${known ? alarm : "off"}`} aria-hidden="true" />
          <span>{label}</span>
        </button>
      </div>
    </header>
  );
}
