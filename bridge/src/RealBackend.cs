// Real backend: ZenStates-Core (SMU) + LibreHardwareMonitorLib (sensors). Needs an elevated process and the
// PawnIO driver. NOT exercised by the automated tests (they use no hardware); see bridge/REAL-CHECK.md.
using System;
using System.Collections.Generic;
using System.IO;
using System.Security.Principal;

namespace CurveBench.Bridge
{
    internal sealed class RealBackend : IBackend
    {
        private readonly ZsSide _zs;
        private readonly LhmSide _lhm;
        private readonly MapConfig _map;
        private readonly HwinfoShm _hwinfo;   // optional second source (per-core VID, per-thread effective clocks); null with --no-hwinfo

        public RealBackend(Options o)
        {
            _map = BuildMapConfig(o);
            _hwinfo = o.NoHwinfo ? null : new HwinfoShm();
            _zs = new ZsSide(o.PmLimits);
            _lhm = new LhmSide();

            if (!IsElevated())
            {
                string why = "process is not elevated (run as Administrator or LocalSystem)";
                Program.Log(why);
                _zs.InitError = why;
                _zs.PawnIoState = "error";
                _lhm.InitError = why;
                return;
            }

            // Two independent halves: a failure in one must not take the other down.
            _zs.Init();
            _lhm.Init();
        }

        /// <summary>
        /// Everything the mapper needs that is not a sensor: user overrides, the board profile for this board, and the OS logical-processor
        /// to physical-core table. None of it touches hardware (file reads, a registry read, one OS query).
        /// </summary>
        internal static MapConfig BuildMapConfig(Options o)
        {
            MapConfig cfg = new MapConfig();
            string baseDir = AppDomain.CurrentDomain.BaseDirectory;

            // sensor-overrides.json
            string path = o.OverridesPath;
            bool explicitPath = !string.IsNullOrEmpty(path);
            if (!explicitPath) path = Path.Combine(baseDir, "sensor-overrides.json");
            if (File.Exists(path))
            {
                cfg.UserRules = SensorMapper.ParseOverrides(File.ReadAllText(path), Program.Log);
                Program.Log("sensor overrides: " + cfg.UserRules.Count + " rule(s) from " + path);
            }
            else if (explicitPath) Program.Log("--overrides: file not found: " + path);

            // board profile
            string maker, model;
            BoardProfiles.ReadBoard(out maker, out model);
            Program.Log("board: " + (maker ?? "?") + " / " + (model ?? "?"));
            BoardProfile profile = BoardProfiles.Select(o.BoardsDir ?? Path.Combine(baseDir, "boards"), maker, model, Program.Log);
            if (profile != null)
            {
                cfg.ProfileRules = profile.Rules;
                cfg.DimmSlots = profile.DimmSlots;
                Program.Log("board profile: " + profile.Name + " (" + profile.Rules.Count + " rule(s)) from " + profile.Path);
            }
            else Program.Log("board profile: none for this board; only the built-in name rules apply");

            // CPU family from the OS ("AMD64 Family 26 Model 68 Stepping 0, AuthenticAMD"): 26 = 1Ah = Zen 5, whose LHM per-core VID is wrong
            cfg.CpuFamily = FamilyFromIdentifier(Environment.GetEnvironmentVariable("PROCESSOR_IDENTIFIER"));
            Program.Log("cpu family: " + (cfg.CpuFamily == 0 ? "unknown" : cfg.CpuFamily.ToString() + " (0x" + cfg.CpuFamily.ToString("X") + ")"));

            // logical processor -> core
            cfg.LogicalToCore = Topology.Read(Program.Log);
            if (cfg.LogicalToCore != null)
                Program.Log("topology: " + Topology.LogicalCount(cfg.LogicalToCore) + " logical processors on " + Topology.CoreCount(cfg.LogicalToCore) + " cores (from the OS)");
            return cfg;
        }

        /// <summary>"Family 26 Model 68 ..." -> 26; 0 when the text has no family.</summary>
        internal static int FamilyFromIdentifier(string identifier)
        {
            if (string.IsNullOrEmpty(identifier)) return 0;
            System.Text.RegularExpressions.Match m = System.Text.RegularExpressions.Regex.Match(identifier, @"Family\s+(\d+)", System.Text.RegularExpressions.RegexOptions.IgnoreCase);
            int fam;
            return m.Success && int.TryParse(m.Groups[1].Value, out fam) ? fam : 0;
        }

        private static bool IsElevated()
        {
            try
            {
                WindowsPrincipal p = new WindowsPrincipal(WindowsIdentity.GetCurrent());
                return p.IsInRole(WindowsBuiltInRole.Administrator);
            }
            catch (Exception) { return false; }
        }

        public object Hello()
        {
            JObj h = new JObj();
            h.Add("bridge_version", Program.Version);
            h.Add("zenstates_version", ZsSide.LibraryVersion());
            h.Add("lhm_version", LhmSide.LibraryVersion());
            h.Add("pawnio", _zs.PawnIoState);
            h.Add("smu_version", _zs.SmuVersionString());
            h.Add("codename", _zs.CodeName());
            h.Add("cpu_name", _zs.CpuName());
            h.Add("cores", _zs.Up ? (object)_zs.Cores() : null);
            h.Add("ccds", _zs.Up ? (object)_zs.Ccds() : null);
            return h;
        }

        public object Status()
        {
            bool pawnOk = _zs.PawnIoState == "ok";
            JObj o = new JObj();
            o.Add("pawnio", _zs.PawnIoState);
            o.Add("pawnio_detail", pawnOk ? null : (_zs.InitError ?? _lhm.InitError));
            o.Add("hwinfo", _hwinfo != null ? _hwinfo.Report() : HwinfoShm.DisabledReport());
            return o;
        }

        public object Probe() { return _zs.Probe(); }
        public object CoRead() { return _zs.CoRead(); }
        public object PboRead() { return _zs.PboRead(); }
        public object ShaperRead() { return _zs.ShaperRead(); }

        public object Sensors()
        {
            List<RawSensor> raws = _lhm.Collect();
            // HWiNFO's table, when it is running with shared memory on and fresh; null otherwise (then LHM alone, see HwinfoSource.cs)
            _map.Hwinfo = _hwinfo != null ? _hwinfo.Read() : null;
            if (_map.CpuCodename == null && _zs.Up) { try { _map.CpuCodename = _zs.CodeName(); } catch (Exception) { } }
            List<MappedReading> mapped = SensorMapper.Map(raws, _map);
            List<object> readings = new List<object>(mapped.Count);
            foreach (MappedReading m in mapped) readings.Add(m.ToJson());
            return new JObj().Add("readings", readings);
        }

        public void Dispose()
        {
            if (_hwinfo != null) _hwinfo.Dispose();
            _lhm.Dispose();
            _zs.Dispose();
        }

        /// <summary>--dump-sensors: one JSON line per raw LHM sensor with the id it maps to (null = dropped). For calibrating SENSOR-MAP.md.</summary>
        public static int DumpSensors(Options o, Action<string> emit)
        {
            if (!IsElevated()) { Program.Log("--dump-sensors needs an elevated process"); return 4; }
            LhmSide lhm = new LhmSide();
            try
            {
                lhm.Init();
                if (!lhm.Up) { Program.Log("LHM not available: " + lhm.InitError); return 5; }
                List<RawSensor> raws = lhm.Collect();
                List<MappedReading> mapped = SensorMapper.Map(raws, BuildMapConfig(o));
                foreach (RawSensor r in raws)
                {
                    JObj row = new JObj();
                    row.Add("hw_kind", r.HwKind).Add("hw_name", r.HwName).Add("hw_id", r.HwId);
                    row.Add("name", r.Name).Add("type", r.Type).Add("id", r.Id).Add("index", r.Index);
                    row.Add("value", r.Value).Add("mapped_to", r.MappedTo);
                    emit(Json.Write(row));
                }
                Program.Log("dumped " + raws.Count + " raw sensors, " + mapped.Count + " mapped");
                return 0;
            }
            finally
            {
                lhm.Dispose();
            }
        }
    }
}
