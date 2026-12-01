// --fake backend: answers every command from fixtures/json with no hardware access at all.
// No ZenStates-Core or LibreHardwareMonitor type is referenced here, so those DLLs are never loaded in fake mode.
using System;
using System.Collections.Generic;
using System.IO;
using System.Text.RegularExpressions;

namespace CurveBench.Bridge
{
    internal sealed class FakeBackend : IBackend
    {
        private readonly object _sysinfo;
        private readonly object _snapshot;
        private readonly object _live;
        private readonly object _status;

        public FakeBackend(string fixturesDir)
        {
            _sysinfo = Load(fixturesDir, "system_info.json");
            _snapshot = Load(fixturesDir, "snapshot.json");
            _live = Load(fixturesDir, "live_tune.json");
            _status = Load(fixturesDir, "bridge_status.json");
        }

        private static object Load(string dir, string name)
        {
            string path = Path.Combine(dir, name);
            if (!File.Exists(path)) throw new FileNotFoundException("fixture not found: " + path);
            return Json.Parse(File.ReadAllText(path));
        }

        /// <summary>Find fixtures/json: explicit arg, CB_FIXTURES_JSON, then walk up from the exe and the cwd.</summary>
        public static string FindFixtures(string explicitDir)
        {
            if (!string.IsNullOrEmpty(explicitDir)) return explicitDir;
            string env = Environment.GetEnvironmentVariable("CB_FIXTURES_JSON");
            if (!string.IsNullOrEmpty(env)) return env;

            string[] starts = new string[] { AppDomain.CurrentDomain.BaseDirectory, Directory.GetCurrentDirectory() };
            foreach (string start in starts)
            {
                string d = start;
                for (int i = 0; i < 8 && !string.IsNullOrEmpty(d); i++)
                {
                    string cand = Path.Combine(Path.Combine(d, "fixtures"), "json");
                    if (File.Exists(Path.Combine(cand, "system_info.json"))) return cand;
                    DirectoryInfo parent = Directory.GetParent(d);
                    d = parent == null ? null : parent.FullName;
                }
            }
            return null;
        }

        private static string StatusFor(bool ok) { return ok ? "OK" : "UNKNOWN_CMD"; }

        private static bool CapBool(object sysinfo, string cap)
        {
            object v = Json.Get(Json.Get(sysinfo, "caps"), cap);
            return v is bool && (bool)v;
        }

        public object Hello()
        {
            object cpu = Json.Get(_sysinfo, "cpu");
            JObj h = new JObj();
            h.Add("bridge_version", Program.Version + "+fake");
            h.Add("zenstates_version", "fake");
            h.Add("lhm_version", "fake");
            h.Add("pawnio", "ok");
            h.Add("smu_version", Json.Get(_sysinfo, "smu_version"));
            h.Add("codename", Json.Get(cpu, "codename"));
            h.Add("cpu_name", Json.Get(cpu, "name"));
            h.Add("cores", Json.Get(cpu, "cores"));
            h.Add("ccds", Json.Get(cpu, "ccds"));
            return h;
        }

        public object Probe()
        {
            bool co = CapBool(_sysinfo, "co_read");
            bool pbo = CapBool(_sysinfo, "pbo_read");
            bool shaper = CapBool(_sysinfo, "shaper_read");
            JObj statuses = new JObj();
            statuses.Add("GetDldoPsmMargin", StatusFor(co));
            statuses.Add("GetPBOScalar", StatusFor(pbo));
            statuses.Add("GetAllCurveShaperMargins", StatusFor(shaper));
            JObj p = new JObj();
            p.Add("co_read", co).Add("pbo_read", pbo).Add("shaper_read", shaper).Add("statuses", statuses);
            return p;
        }

        public object Sensors()
        {
            return new JObj().Add("readings", Json.Get(_snapshot, "readings"));
        }

        public object CoRead()
        {
            object co = Json.Get(_live, "co");
            if (co == null) throw new BridgeException("fixture live_tune.json has no co", null);
            return new JObj().Add("co", co);
        }

        public object PboRead()
        {
            object pbo = Json.Get(_live, "pbo");
            if (pbo == null) throw new BridgeException("fixture live_tune.json has no pbo", null);
            return pbo;
        }

        public object ShaperRead()
        {
            object shaper = Json.Get(_live, "shaper");
            if (shaper != null) return shaper;
            string reason = Json.Get(_live, "shaper_reason") as string ?? "Unsupported";
            Match m = Regex.Match(reason, @"answered\s+([A-Z_]+)");
            throw new BridgeException(reason, m.Success ? m.Groups[1].Value : "UNKNOWN_CMD");
        }

        /// <summary>The fixture's answer (bridge_status.json); CB_FAKE_HWINFO=ok|stale|off and CB_FAKE_PAWNIO=ok|missing|error pick another one for demos.</summary>
        public object Status()
        {
            string hw = Environment.GetEnvironmentVariable("CB_FAKE_HWINFO");
            string pawn = Environment.GetEnvironmentVariable("CB_FAKE_PAWNIO");
            JObj o = new JObj();
            o.Add("pawnio", string.IsNullOrEmpty(pawn) ? Json.Get(_status, "pawnio") : pawn);
            o.Add("pawnio_detail", string.IsNullOrEmpty(pawn) || pawn == "ok" ? null : "fake: " + pawn);
            if (hw == "stale" || hw == "off")
            {
                HwinfoStatus s = new HwinfoStatus();
                s.State = hw;
                s.Reason = hw == "stale" ? "fake: last poll 45 s ago" : "fake: there is no HWiNFO shared memory";
                if (hw == "stale") s.PollAgeSeconds = 45;
                o.Add("hwinfo", HwinfoShm.BuildReport(s, true, true));
            }
            else o.Add("hwinfo", Json.Get(_status, "hwinfo"));
            return o;
        }

        public void Dispose() { }
    }
}
