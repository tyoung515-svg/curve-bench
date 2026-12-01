import { useEffect, useState, type CSSProperties, type DragEvent, type MouseEvent, type ReactNode } from "react";
import { shortTime } from "../lib/format";
import {
  DEFAULT_LAYOUT,
  DETAIL_IDS,
  refreshStats,
  resetStats,
  setLayout,
  setPrefs,
  setUi,
  SPAN_STEPS,
  TILE_TITLES,
  useStore,
  type DetailId,
  type Layout,
} from "../lib/store";
import { DetailHost } from "./details";
import { FanPanel } from "./FanPanel";
import { HeadroomTile } from "./Headroom";
import { BoardTile, CcdTile, CoresTile, CoreViewSwitch, CpuName, CpuTile, DrivesTile, ErrorsTile, GpuTile, MemTile, TuneStatusTile, VoltTile } from "./tiles";

function move(l: Layout, id: string, d: number): Layout {
  const o = l.order.slice();
  const i = o.indexOf(id);
  const j = i + d;
  if (i < 0 || j < 0 || j >= o.length) return l;
  o.splice(i, 1);
  o.splice(j, 0, id);
  return { ...l, order: o };
}

function resize(l: Layout, id: string, d: number): Layout {
  let k = SPAN_STEPS.indexOf(l.spans[id]);
  if (k < 0) k = 0;
  const next = SPAN_STEPS[Math.max(0, Math.min(SPAN_STEPS.length - 1, k + d))];
  return { ...l, spans: { ...l.spans, [id]: next } };
}

function dropOn(l: Layout, from: string, onto: string): Layout {
  if (from === onto) return l;
  const o = l.order.filter((x) => x !== from);
  o.splice(o.indexOf(onto), 0, from);
  return { ...l, order: o };
}

interface TileProps {
  id: string;
  editing: boolean;
  drag: string | null;
  over: string | null;
  setDrag: (id: string | null) => void;
  setOver: (id: string | null) => void;
  children: ReactNode;
}

function Tile({ id, editing, drag, over, setDrag, setOver, children }: TileProps) {
  const span = useStore((s) => s.prefs.layout.spans[id]);
  const fansOpen = useStore((s) => s.ui.fans);
  const ix = useStore((s) => s.ix);
  const title = TILE_TITLES[id];
  const detail = (DETAIL_IDS as readonly string[]).includes(id) ? (id as DetailId) : null;
  const openable = detail !== null && !editing;
  // A click anywhere on the tile opens its graphs, except on the tile's own buttons and links.
  const onOpen = (e: MouseEvent) => {
    if (!openable) return;
    if ((e.target as HTMLElement).closest("button, a, input, select, summary")) return;
    if (window.getSelection()?.toString()) return;
    setUi({ detail });
  };
  const onDragStart = (e: DragEvent) => {
    if (!editing) return;
    setDrag(id);
    e.dataTransfer.effectAllowed = "move";
    e.dataTransfer.setData("text/plain", id);
  };
  const onDragOver = (e: DragEvent) => {
    if (!drag) return;
    e.preventDefault();
    if (over !== id) setOver(id);
  };
  const onDrop = (e: DragEvent) => {
    e.preventDefault();
    if (drag) setLayout((l) => dropOn(l, drag, id));
    setDrag(null);
    setOver(null);
  };
  return (
    <section
      className="tile"
      aria-label={title}
      data-drop={over === id && drag !== id ? "true" : "false"}
      data-dragging={drag === id ? "true" : "false"}
      data-openable={openable ? "true" : "false"}
      onClick={onOpen}
      draggable={editing}
      onDragStart={onDragStart}
      onDragOver={onDragOver}
      onDragLeave={() => over === id && setOver(null)}
      onDrop={onDrop}
      onDragEnd={() => {
        setDrag(null);
        setOver(null);
      }}
      style={{ "--span": span, "--span-md": span <= 4 ? 6 : 12, cursor: editing ? "grab" : "default" } as CSSProperties}
    >
      <div className="tile-h">
        {editing && (
          <svg width="14" height="14" viewBox="0 0 24 24" fill="#8792A2" aria-hidden="true">
            <circle cx="8" cy="6" r="1.6" /><circle cx="16" cy="6" r="1.6" /><circle cx="8" cy="12" r="1.6" /><circle cx="16" cy="12" r="1.6" /><circle cx="8" cy="18" r="1.6" /><circle cx="16" cy="18" r="1.6" />
          </svg>
        )}
        <h2>{title}</h2>
        {id === "cpu" && <CpuName ix={ix} />}
        <div className="spacer" style={{ flexBasis: 8 }} />
        {openable && (
          <button type="button" className="cb-btn cb-mini" aria-haspopup="dialog" aria-label={`Open graphs for ${title}`} title="Graphs over the last 10 minutes" onClick={() => setUi({ detail })}>
            Graphs
          </button>
        )}
        {id === "cores" && <CoreViewSwitch />}
        {id === "board" && (
          <button type="button" className="cb-btn cb-mini" aria-expanded={fansOpen} onClick={() => setUi({ fans: !fansOpen })}>
            Fan curves
          </button>
        )}
        {editing && (
          <div className="tile-ctl">
            <button type="button" className="cb-btn cb-mini" aria-label={`Move ${title} earlier`} onClick={() => setLayout((l) => move(l, id, -1))}>‹</button>
            <button type="button" className="cb-btn cb-mini" aria-label={`Move ${title} later`} onClick={() => setLayout((l) => move(l, id, 1))}>›</button>
            <button type="button" className="cb-btn cb-mini" aria-label={`Make ${title} narrower`} onClick={() => setLayout((l) => resize(l, id, -1))}>−</button>
            <button type="button" className="cb-btn cb-mini" aria-label={`Make ${title} wider`} onClick={() => setLayout((l) => resize(l, id, 1))}>+</button>
            <button type="button" className="cb-btn cb-mini" aria-label={`Hide ${title}`} onClick={() => setLayout((l) => ({ ...l, hidden: { ...l.hidden, [id]: true } }))}>Hide</button>
          </div>
        )}
      </div>
      {children}
    </section>
  );
}

export function Monitor() {
  const ix = useStore((s) => s.ix);
  const layout = useStore((s) => s.prefs.layout);
  const showStats = useStore((s) => s.prefs.showStats);
  const since = useStore((s) => s.stats?.since);
  const editing = useStore((s) => s.ui.editing);
  const fans = useStore((s) => s.ui.fans);
  const hasData = useStore((s) => s.snap !== null);
  const [drag, setDrag] = useState<string | null>(null);
  const [over, setOver] = useState<string | null>(null);

  // A panel left open must not come back the next time the page is opened.
  useEffect(() => () => setUi({ detail: null }), []);

  useEffect(() => {
    if (!showStats) return;
    void refreshStats();
    const t = setInterval(() => void refreshStats(), 3000);
    return () => clearInterval(t);
  }, [showStats]);

  const visible = layout.order.filter((id) => !layout.hidden[id]);
  const hidden = layout.order.filter((id) => layout.hidden[id]);

  const body = (id: string): ReactNode => {
    switch (id) {
      case "cpu": return <CpuTile ix={ix} />;
      case "ccd": return <CcdTile ix={ix} />;
      case "volt": return <VoltTile ix={ix} />;
      case "errors": return <ErrorsTile />;
      case "cores": return <CoresTile ix={ix} />;
      case "mem": return <MemTile ix={ix} />;
      case "headroom": return <HeadroomTile />;
      case "gpu": return <GpuTile ix={ix} />;
      case "board": return <BoardTile ix={ix} />;
      case "drives": return <DrivesTile ix={ix} />;
      case "tune": return <TuneStatusTile />;
      default: return null;
    }
  };

  return (
    <>
      {fans && <FanPanel />}
      <DetailHost />
      <div className="mon-h">
        <h1>Monitor</h1>
        <span className="note-3">
          Layout “Tuning” · updates every second{showStats ? ` · small grey numbers: min / avg / max since ${since ? shortTime(since) : "start"}` : ""}
        </span>
        <div className="spacer" />
        {hidden.length > 0 && (
          <div className="hidden-tiles">
            <span className="note-3">Hidden:</span>
            {hidden.map((id) => (
              <button key={id} type="button" className="cb-btn cb-mini" onClick={() => setLayout((l) => ({ ...l, hidden: { ...l.hidden, [id]: false } }))}>
                + {TILE_TITLES[id]}
              </button>
            ))}
          </div>
        )}
        <button type="button" className="cb-btn" aria-pressed={showStats} onClick={() => setPrefs({ showStats: !showStats })}>
          Min / avg / max
        </button>
        <button type="button" className="cb-btn" onClick={() => void resetStats()} title="Start the min / avg / max numbers again from now">
          Reset
        </button>
        <button type="button" className="cb-btn" aria-pressed={editing} onClick={() => setUi({ editing: !editing })}>
          {editing ? "Done" : "Edit layout"}
        </button>
        {editing && (
          <button type="button" className="cb-btn" onClick={() => setLayout(() => structuredClone(DEFAULT_LAYOUT))}>
            Reset layout
          </button>
        )}
      </div>
      {editing && (
        <p style={{ margin: "4px 20px 0", color: "var(--text-2)", fontSize: 13 }}>
          Drag a tile by its header to move it, or use the arrow buttons. − and + change its width. Hidden tiles wait above until you add them back.
        </p>
      )}
      {!hasData && (
        <p className="empty" role="status" style={{ margin: "12px 20px 0" }}>
          Waiting for the first sensor reading…
        </p>
      )}
      <main className="grid">
        {visible.map((id) => (
          <Tile key={id} id={id} editing={editing} drag={drag} over={over} setDrag={setDrag} setOver={setOver}>
            {body(id)}
          </Tile>
        ))}
      </main>
    </>
  );
}
