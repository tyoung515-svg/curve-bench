// Maps raw LibreHardwareMonitor sensors to the Curve Bench sensor id table (docs/CONTRACTS.md).
// Pure data in, pure data out: no LHM types here, so it can be tested without hardware (--selftest-map,
// --map-dump) and calibrated on the real PC with --dump-sensors. Rules are documented in bridge/SENSOR-MAP.md.
//
// Order of precedence for one sensor: user overrides (sensor-overrides.json) > board profile (boards/*.json)
// > the built-in name rules below. A sensor claimed by an earlier layer is not offered to a later one.
using System;
using System.Collections.Generic;
using System.Globalization;
using System.Text.RegularExpressions;

namespace CurveBench.Bridge
{
    /// <summary>One sensor as LibreHardwareMonitor reported it (finite value only; null/NaN are dropped before this).</summary>
    internal sealed class RawSensor
    {
        public string HwKind;   // LHM HardwareType name: Cpu, Memory, GpuNvidia, GpuAmd, GpuIntel, Storage, Motherboard, SuperIO, EmbeddedController, ...
        public string HwName;
        public string HwId;     // LHM hardware identifier (unique per device)
        public string Name;     // sensor name as LHM shows it
        public string Type;     // LHM SensorType name: Temperature, Voltage, Power, Clock, Load, Fan, Control, Data, SmallData, ...
        public string Id;       // LHM sensor identifier, e.g. /amdcpu/0/temperature/2
        public int Index;
        public double Value;
        public string MappedTo; // filled in by SensorMapper (null = dropped)
    }

    internal sealed class MappedReading
    {
        public string Id;
        public string Label;
        public string Group;
        public string Unit;
        public double Value;
        public int Core = -1;   // -1 = no core field
        public RawSensor Source;
        public string Device;       // 0.2: the hardware's own name (LHM hardware name) on cpu.* / gpu.* / drive.* readings; null = not sent
        public bool Integrated;     // 0.2: true only on readings of an integrated GPU; false = field not sent
        public string Origin;       // 0.2 fix: "lhm" | "hwinfo" on cpu.core.<n>.eff_clock / .vid and cpu.vid (JSON "source"); null = not sent

        public JObj ToJson()
        {
            JObj o = new JObj();
            o.Add("id", Id).Add("label", Label).Add("group", Group).Add("unit", Unit).Add("value", Value);
            if (Core >= 0) o.Add("core", Core);
            o.AddIfSet("device", Device);
            if (Integrated) o.Add("integrated", true);
            o.AddIfSet("source", Origin);
            return o;
        }
    }

    /// <summary>
    /// One mapping rule from sensor-overrides.json or a board profile: claim a specific LHM sensor for one of our ids.
    /// Match either by LHM identifier (lhm_id), or by any combination of hw_kind / hw_name / type / name (all given fields must be equal,
    /// case-insensitive; at least type and name are required).
    /// </summary>
    internal sealed class OverrideRule
    {
        public string LhmId;
        public string HwKind;
        public string HwName;
        public string Type;
        public string Name;
        public string Id;
        public string Label;

        private static bool Eq(string a, string b) { return string.Equals(a, b, StringComparison.OrdinalIgnoreCase); }

        public bool Matches(RawSensor r)
        {
            if (LhmId != null) return r.Id != null && r.Id == LhmId;
            if (HwKind != null && !Eq(HwKind, r.HwKind)) return false;
            if (HwName != null && !Eq(HwName, r.HwName)) return false;
            return Eq(Type, r.Type) && Eq(Name, r.Name);
        }
    }

    /// <summary>Everything the mapper needs besides the sensors themselves, plus the little state it keeps between calls.</summary>
    internal sealed class MapConfig
    {
        public List<OverrideRule> UserRules = new List<OverrideRule>();     // sensor-overrides.json
        public List<OverrideRule> ProfileRules = new List<OverrideRule>();  // boards/<board>.json
        public string[] DimmSlots;       // LHM DIMM index -> slot name; null = A1,A2,B1,B2
        public int[] LogicalToCore;      // OS logical processor index -> physical core (Topology.Read); null = unknown

        /// <summary>Fan keys that have read above 0 rpm at some point in this process (see "unlabelled fan headers" in SENSOR-MAP.md).</summary>
        public readonly HashSet<string> LatchedFans = new HashSet<string>();

        public bool WarnedUsage; // log the "cannot assign loads to cores" problem once, not every second
        public bool WarnedVid;   // same for "per-core VID omitted"

        /// <summary>HWiNFO's shared-memory table, set by the real backend before each Map call; null = HWiNFO is not there (or its map is stale).</summary>
        public HwinfoTable Hwinfo;

        /// <summary>CPU family from the OS (PROCESSOR_IDENTIFIER "Family 26" = 1Ah = Zen 5); 0 = unknown.</summary>
        public int CpuFamily;
        /// <summary>ZenStates-Core's codename ("GraniteRidge"), when known.</summary>
        public string CpuCodename;

        /// <summary>Zen 5 (family 1Ah, e.g. Granite Ridge): LibreHardwareMonitor's per-core VID is wrong there.</summary>
        public bool IsZen5
        {
            get { return CpuFamily == 26 || (CpuCodename != null && CpuCodename.IndexOf("GraniteRidge", StringComparison.OrdinalIgnoreCase) >= 0); }
        }
    }

    internal static class SensorMapper
    {
        private const double GiB = 1073741824.0;
        private const double MiB = 1048576.0;

        private static readonly string[] DefaultDimmSlots = new string[] { "A1", "A2", "B1", "B2" };

        private static readonly Regex ReCcd = new Regex(@"^CCD\s*#?(\d+)(\s*\(Tdie\))?$", RegexOptions.IgnoreCase);
        private static readonly Regex ReCoreClock = new Regex(@"^Core\s*#(\d+)$", RegexOptions.IgnoreCase);
        private static readonly Regex ReCoreEff = new Regex(@"^Core\s*#(\d+)\s*\(Effective\)$", RegexOptions.IgnoreCase);
        private static readonly Regex ReCpuLoadN = new Regex(@"^CPU Core\s*#(\d+)$", RegexOptions.IgnoreCase);
        private static readonly Regex ReThreadLoad = new Regex(@"^CPU Core\s*#(\d+)\s+Thread\s*#(\d+)$", RegexOptions.IgnoreCase);
        private static readonly Regex ReCoreVid = new Regex(@"^Core\s*#(\d+)\s*VID$", RegexOptions.IgnoreCase);
        private static readonly Regex ReDimm = new Regex(@"^DIMM\s*#(\d+)$", RegexOptions.IgnoreCase);
        private static readonly Regex ReCorePower = new Regex(@"^Core\s*#(\d+)\s*\(SMU\)$", RegexOptions.IgnoreCase);
        private static readonly Regex ReGpuFan = new Regex(@"^GPU Fan(?:\s*#?(\d+))?$", RegexOptions.IgnoreCase);

        private sealed class Acc
        {
            public readonly List<MappedReading> Out = new List<MappedReading>();
            public readonly HashSet<string> Seen = new HashSet<string>();

            public bool Has(string id) { return Seen.Contains(id); }

            /// <summary>Add a reading; returns it, or null when it was not added (NaN / Infinity, or the id is already taken: first match wins).</summary>
            public MappedReading Add(string id, string label, string group, string unit, double value, int core, RawSensor src)
            {
                if (double.IsNaN(value) || double.IsInfinity(value)) return null; // never emit NaN / "unknown as 0"
                if (!Seen.Add(id)) return null;                                    // first match wins
                MappedReading r = new MappedReading();
                r.Id = id; r.Label = label; r.Group = group; r.Unit = unit;
                r.Value = value; r.Core = core; r.Source = src;
                Out.Add(r);
                if (src != null) src.MappedTo = id;
                return r;
            }
        }

        private static double R3(double v) { return Math.Round(v, 3); }

        private static bool IsCpu(RawSensor s) { return s.HwKind == "Cpu"; }
        private static bool IsGpu(RawSensor s) { return s.HwKind == "GpuNvidia" || s.HwKind == "GpuAmd" || s.HwKind == "GpuIntel"; }
        private static bool IsBoard(RawSensor s)
        {
            return s.HwKind == "Motherboard" || s.HwKind == "SuperIO" || s.HwKind == "EmbeddedController";
        }

        private static bool IsIntegratedGpu(RawSensor s)
        {
            string n = s.HwName ?? "";
            if (s.HwKind == "GpuAmd") return Regex.IsMatch(n, @"^AMD Radeon(\(TM\))?\s+Graphics$", RegexOptions.IgnoreCase);
            if (s.HwKind == "GpuIntel") return Regex.IsMatch(n, @"UHD|Iris|HD Graphics", RegexOptions.IgnoreCase);
            return false;
        }

        // ---------------------------------------------------------------- rules (overrides and board profiles)

        // Ids a rule may target: scalar readings whose LHM value needs no unit conversion
        // (so not mem.ram.*, gpu.<i>.vram.* and drive.<i>.read_total / write_total: those are scaled to bytes).
        private static readonly Regex ReRuleId = new Regex(
            @"^(cpu\.(tctl|package_power|usage|vcore|vid|vsoc|vmisc|vddio)|cpu\.ccd\d+\.temp|cpu\.core\.\d+\.(usage|usage_min|clock|eff_clock|vid|power)|mem\.dimm\.[A-Z]\d\.temp|gpu\.\d+\.(temp|hotspot|power|usage|core_clock|mem_clock|vcore|mem_temp)|gpu\.\d+\.fan\.\d+\.rpm|board\.(vrm|chipset|mb)\.temp|fan\.[a-z0-9_]+\.(rpm|duty)|drive\.\d+\.temp)$");
        private static readonly Regex ReCoreId = new Regex(@"^cpu\.core\.(\d+)\.");

        public static bool RuleIdAllowed(string id) { return id != null && ReRuleId.IsMatch(id); }

        private static string UnitFor(string id)
        {
            if (id.EndsWith(".rpm", StringComparison.Ordinal)) return "rpm";
            if (id.EndsWith(".temp", StringComparison.Ordinal) || id.EndsWith(".mem_temp", StringComparison.Ordinal) || id.EndsWith(".hotspot", StringComparison.Ordinal) || id == "cpu.tctl") return "C";
            if (id.EndsWith("power", StringComparison.Ordinal)) return "W";
            if (id.EndsWith(".usage", StringComparison.Ordinal) || id.EndsWith(".usage_min", StringComparison.Ordinal) || id == "cpu.usage" || id.EndsWith(".duty", StringComparison.Ordinal)) return "%";
            if (id.EndsWith("clock", StringComparison.Ordinal)) return "MHz";
            if (id.EndsWith(".vid", StringComparison.Ordinal) || id.EndsWith(".vcore", StringComparison.Ordinal) || id.StartsWith("cpu.v", StringComparison.Ordinal)) return "V";
            return null;
        }

        private static string GroupFor(string id)
        {
            if (id.StartsWith("cpu.core.", StringComparison.Ordinal)) return "cores";
            if (id.StartsWith("cpu.v", StringComparison.Ordinal)) return "volt";
            if (id.StartsWith("cpu.", StringComparison.Ordinal)) return "cpu";
            if (id.StartsWith("mem.", StringComparison.Ordinal)) return "mem";
            if (id.StartsWith("gpu.", StringComparison.Ordinal)) return "gpu";
            if (id.StartsWith("board.", StringComparison.Ordinal)) return "board";
            if (id.StartsWith("fan.", StringComparison.Ordinal)) return "fans";
            return "drives";
        }

        /// <summary>Turn a parsed "sensors" array (sensor-overrides.json or a board profile) into rules. Bad entries are skipped with a log line.</summary>
        public static List<OverrideRule> ParseRules(object[] arr, string source, Action<string> log)
        {
            List<OverrideRule> rules = new List<OverrideRule>();
            if (arr == null) return rules;
            foreach (object o in arr)
            {
                OverrideRule r = new OverrideRule();
                r.LhmId = Json.Get(o, "lhm_id") as string;
                r.HwKind = Json.Get(o, "hw_kind") as string;
                r.HwName = Json.Get(o, "hw_name") as string;
                r.Type = Json.Get(o, "type") as string;
                r.Name = Json.Get(o, "name") as string;
                r.Id = Json.Get(o, "id") as string;
                string label = Json.Get(o, "label") as string;
                r.Label = string.IsNullOrEmpty(label) ? r.Id : label;
                bool hasMatch = !string.IsNullOrEmpty(r.LhmId) || (!string.IsNullOrEmpty(r.Type) && !string.IsNullOrEmpty(r.Name));
                if (!hasMatch || !RuleIdAllowed(r.Id))
                {
                    log(source + ": skipped entry (needs lhm_id, or type + name, and an id from the CONTRACTS.md table that needs no unit conversion): " + Json.Write(o));
                    continue;
                }
                if (string.IsNullOrEmpty(r.LhmId)) r.LhmId = null;
                rules.Add(r);
            }
            return rules;
        }

        /// <summary>Parse sensor-overrides.json text. Never throws.</summary>
        public static List<OverrideRule> ParseOverrides(string text, Action<string> log)
        {
            try
            {
                object[] arr = Json.AsArray(Json.Get(Json.Parse(text), "sensors"));
                if (arr == null) { log("sensor overrides: no \"sensors\" array, ignoring file"); return new List<OverrideRule>(); }
                return ParseRules(arr, "sensor overrides", log);
            }
            catch (Exception ex) { log("sensor overrides: cannot parse file, ignoring it: " + ex.Message); return new List<OverrideRule>(); }
        }

        private static void ApplyRules(IList<OverrideRule> rules, IList<RawSensor> raws, Acc acc)
        {
            if (rules == null || rules.Count == 0) return;
            foreach (OverrideRule o in rules)
            {
                foreach (RawSensor r in raws)
                {
                    if (r.MappedTo != null || !o.Matches(r)) continue;
                    Match cm = ReCoreId.Match(o.Id);
                    int core = cm.Success ? int.Parse(cm.Groups[1].Value, CultureInfo.InvariantCulture) : -1;
                    string unit = UnitFor(o.Id);
                    double v = unit == "rpm" ? Math.Round(r.Value) : R3(r.Value);
                    acc.Add(o.Id, o.Label, GroupFor(o.Id), unit, v, core, r); // first sensor to match a rule's id wins
                }
            }
        }

        // ---------------------------------------------------------------- entry points

        /// <summary>Map with the built-in rules only (no overrides, no board profile, no topology).</summary>
        public static List<MappedReading> Map(IList<RawSensor> raws) { return Map(raws, null); }

        /// <summary>Map every raw sensor we know; leave the rest unmapped (RawSensor.MappedTo stays null).</summary>
        public static List<MappedReading> Map(IList<RawSensor> raws, MapConfig cfg)
        {
            if (cfg == null) cfg = new MapConfig();
            Acc acc = new Acc();
            foreach (RawSensor r in raws) r.MappedTo = null;

            ApplyRules(cfg.UserRules, raws, acc);
            ApplyRules(cfg.ProfileRules, raws, acc);

            List<RawSensor> rest = new List<RawSensor>();
            foreach (RawSensor r in raws) if (r.MappedTo == null) rest.Add(r);

            CpuPending pend = MapCpu(rest, cfg, acc);
            MapMemory(rest, cfg, acc);
            MapGpus(rest, acc);
            MapBoard(rest, cfg, acc);
            MapHwinfoMemory(cfg, acc);   // after LHM: HWiNFO fills what LHM lacks (memory clocks, timings, PMIC rails; SOC/MISC/VDDIO on boards LHM cannot read)
            FinishVid(pend, cfg, acc);   // after the board: whether LHM's per-core VID is believable depends on cpu.vcore
            MapStorage(rest, acc);
            Annotate(acc.Out, raws);
            return acc.Out;
        }

        /// <summary>
        /// 0.2 fields: `device` on every cpu.* / gpu.* / drive.* reading and `integrated` on readings of an integrated GPU.
        /// Done in one pass over the finished list so readings claimed by an override or board profile get them too.
        /// A cpu.* reading takes the name of the CPU package (the first Cpu hardware, the one MapCpu uses): that is also the case for
        /// cpu.vid (derived, no single source) and for the Super I/O fallbacks cpu.vcore / cpu.vddio, whose own LHM hardware is the
        /// board chip, not the CPU. gpu.* / drive.* take the hardware name of the sensor they came from.
        /// </summary>
        private static void Annotate(List<MappedReading> list, IList<RawSensor> raws)
        {
            string cpuName = null;
            foreach (RawSensor s in raws) { if (IsCpu(s)) { cpuName = s.HwName; break; } }
            foreach (MappedReading r in list)
            {
                RawSensor src = r.Source;
                string device = null;
                if (r.Id.StartsWith("cpu.", StringComparison.Ordinal))
                    device = (src != null && IsCpu(src)) ? src.HwName : cpuName;
                else if (r.Id.StartsWith("gpu.", StringComparison.Ordinal) || r.Id.StartsWith("drive.", StringComparison.Ordinal))
                    device = src != null ? src.HwName : null;
                r.Device = string.IsNullOrEmpty(device) ? null : device;
                r.Integrated = r.Id.StartsWith("gpu.", StringComparison.Ordinal) && src != null && IsGpu(src) && IsIntegratedGpu(src);
            }
        }

        // ---------------------------------------------------------------- CPU

        /// <summary>What MapCpu leaves for after the board sensors are mapped: the per-core VIDs LHM gave (whether to trust them depends on cpu.vcore).</summary>
        private sealed class CpuPending
        {
            public readonly SortedDictionary<int, RawSensor> Vids = new SortedDictionary<int, RawSensor>();
            public int CoreCap = int.MaxValue;
        }

        private static CpuPending MapCpu(IList<RawSensor> raws, MapConfig cfg, Acc acc)
        {
            CpuPending pend = new CpuPending();
            string cpuHw = null;
            foreach (RawSensor s in raws) { if (IsCpu(s)) { cpuHw = s.HwId; break; } } // first CPU package only
            if (cpuHw == null) return pend;

            // How many physical cores exist: the OS topology if we have it, else the number of per-core clock sensors.
            int clockCores = 0;
            foreach (RawSensor s in raws)
            {
                if (!IsCpu(s) || s.HwId != cpuHw || s.Type != "Clock") continue;
                Match cm = ReCoreClock.Match(s.Name ?? "");
                if (cm.Success) clockCores = Math.Max(clockCores, int.Parse(cm.Groups[1].Value, CultureInfo.InvariantCulture));
            }
            int coreCap = int.MaxValue; // "never emit a core id >= cores"
            if (cfg.LogicalToCore != null) coreCap = Topology.CoreCount(cfg.LogicalToCore);
            else if (clockCores > 0) coreCap = clockCores;
            pend.CoreCap = coreCap;

            List<KeyValuePair<int, RawSensor>> logicalLoads = new List<KeyValuePair<int, RawSensor>>();   // "CPU Core #k": k-1 = OS logical processor
            SortedDictionary<int, List<KeyValuePair<int, RawSensor>>> threadLoads = new SortedDictionary<int, List<KeyValuePair<int, RawSensor>>>(); // "CPU Core #c Thread #t": c-1 = core, t = thread number
            SortedDictionary<int, RawSensor> effs = new SortedDictionary<int, RawSensor>();   // LHM "Core #n (Effective)" (the AVERAGE of the core's threads)

            foreach (RawSensor s in raws)
            {
                if (!IsCpu(s) || s.HwId != cpuHw) continue;
                string n = s.Name ?? "";
                Match m;

                switch (s.Type)
                {
                    case "Temperature":
                        if (n.StartsWith("Core (Tctl", StringComparison.OrdinalIgnoreCase))
                            acc.Add("cpu.tctl", "CPU Tctl", "cpu", "C", R3(s.Value), -1, s);
                        else if ((m = ReCcd.Match(n)).Success)
                        {
                            int k = int.Parse(m.Groups[1].Value, CultureInfo.InvariantCulture) - 1;
                            if (k >= 0) acc.Add("cpu.ccd" + k + ".temp", "CCD" + k, "cpu", "C", R3(s.Value), -1, s);
                        }
                        break;

                    case "Power":
                        if (n.Equals("Package", StringComparison.OrdinalIgnoreCase))
                            acc.Add("cpu.package_power", "CPU package power", "cpu", "W", R3(s.Value), -1, s);
                        else if ((m = ReCorePower.Match(n)).Success)
                        {
                            // "Core #k (SMU)": same numbering and core cap as the per-core VID (LHM counts from 1, our ids from 0).
                            int c = int.Parse(m.Groups[1].Value, CultureInfo.InvariantCulture) - 1;
                            if (c >= 0 && c < coreCap) acc.Add("cpu.core." + c + ".power", "Core " + c + " power", "cores", "W", R3(s.Value), c, s);
                        }
                        break;

                    case "Load":
                        if (n.Equals("CPU Total", StringComparison.OrdinalIgnoreCase))
                            acc.Add("cpu.usage", "CPU usage", "cpu", "%", R3(s.Value), -1, s);
                        else if ((m = ReCpuLoadN.Match(n)).Success)
                            logicalLoads.Add(new KeyValuePair<int, RawSensor>(int.Parse(m.Groups[1].Value, CultureInfo.InvariantCulture) - 1, s));
                        else if ((m = ReThreadLoad.Match(n)).Success)
                        {
                            int c = int.Parse(m.Groups[1].Value, CultureInfo.InvariantCulture) - 1;
                            int t = int.Parse(m.Groups[2].Value, CultureInfo.InvariantCulture);
                            List<KeyValuePair<int, RawSensor>> l;
                            if (!threadLoads.TryGetValue(c, out l)) { l = new List<KeyValuePair<int, RawSensor>>(); threadLoads[c] = l; }
                            l.Add(new KeyValuePair<int, RawSensor>(t, s));
                        }
                        break;

                    case "Clock":
                        if ((m = ReCoreEff.Match(n)).Success)
                        {
                            int c = int.Parse(m.Groups[1].Value, CultureInfo.InvariantCulture) - 1;
                            if (c >= 0 && c < coreCap && !effs.ContainsKey(c)) effs[c] = s;
                        }
                        else if ((m = ReCoreClock.Match(n)).Success)
                        {
                            int c = int.Parse(m.Groups[1].Value, CultureInfo.InvariantCulture) - 1;
                            if (c >= 0 && c < coreCap) acc.Add("cpu.core." + c + ".clock", "Core " + c + " clock", "cores", "MHz", R3(s.Value), c, s);
                        }
                        break;

                    case "Voltage":
                        if ((m = ReCoreVid.Match(n)).Success)
                        {
                            int c = int.Parse(m.Groups[1].Value, CultureInfo.InvariantCulture) - 1;
                            if (c >= 0 && c < coreCap && !pend.Vids.ContainsKey(c)) pend.Vids[c] = s;   // decided in FinishVid, once cpu.vcore is known
                        }
                        else if (n.StartsWith("Core", StringComparison.OrdinalIgnoreCase) && n.IndexOf("SVI", StringComparison.OrdinalIgnoreCase) >= 0)
                            acc.Add("cpu.vcore", "Vcore (SVI)", "volt", "V", R3(s.Value), -1, s);          // not seen on the 9950X (LHM gives only a Super I/O Vcore there)
                        else if (n.StartsWith("SoC", StringComparison.OrdinalIgnoreCase))
                            acc.Add("cpu.vsoc", "VDDCR_SOC", "volt", "V", R3(s.Value), -1, s);             // not seen on the 9950X
                        else if (n.IndexOf("MISC", StringComparison.OrdinalIgnoreCase) >= 0)
                            acc.Add("cpu.vmisc", "VDD_MISC", "volt", "V", R3(s.Value), -1, s);             // not seen on the 9950X
                        break;
                }
            }

            // Per-core usage = the busiest of the core's logical processors (contract), usage_min = the LEAST busy one. LibreHardwareMonitor
            // names its load sensors "CPU Core #1".."CPU Core #N" for the N *logical* processors in OS order, so the core of each one comes from
            // the OS topology (GetLogicalProcessorInformationEx), never from an assumed 2n / 2n+1 layout.
            // coreThreads[core] = the core's thread loads in thread order (first = the lowest logical processor = HWiNFO's "T0").
            SortedDictionary<int, SortedDictionary<int, double>> coreThreads = new SortedDictionary<int, SortedDictionary<int, double>>();
            Dictionary<int, List<RawSensor>> coreSources = new Dictionary<int, List<RawSensor>>();
            if (logicalLoads.Count > 0)
            {
                bool mapped = false;
                if (cfg.LogicalToCore != null && logicalLoads.Count == Topology.LogicalCount(cfg.LogicalToCore))
                {
                    mapped = true;
                    foreach (KeyValuePair<int, RawSensor> kv in logicalLoads)
                    {
                        int lp = kv.Key;
                        int core = (lp >= 0 && lp < cfg.LogicalToCore.Length) ? cfg.LogicalToCore[lp] : -1;
                        if (core < 0 || core >= coreCap) continue;
                        AddUsage(coreThreads, coreSources, core, lp, kv.Value);
                    }
                }
                else if (cfg.LogicalToCore == null && clockCores > 0 && logicalLoads.Count == clockCores)
                {
                    // No OS topology, but there are exactly as many load sensors as per-core clocks: these are per-core already (no SMT).
                    mapped = true;
                    foreach (KeyValuePair<int, RawSensor> kv in logicalLoads)
                        if (kv.Key >= 0 && kv.Key < coreCap) AddUsage(coreThreads, coreSources, kv.Key, kv.Key, kv.Value);
                }
                // else: cannot tell which logical processor belongs to which core -> no per-core usage, rather than a guess.
                if (!mapped && !cfg.WarnedUsage) { cfg.WarnedUsage = true; Program.Log("per-core usage skipped: " + logicalLoads.Count + " CPU load sensors cannot be assigned to cores (no matching OS topology)"); }
            }
            foreach (KeyValuePair<int, List<KeyValuePair<int, RawSensor>>> kv in threadLoads)
            {
                if (kv.Key < 0 || kv.Key >= coreCap) continue;
                foreach (KeyValuePair<int, RawSensor> t in kv.Value) AddUsage(coreThreads, coreSources, kv.Key, t.Key, t.Value);
            }
            foreach (KeyValuePair<int, SortedDictionary<int, double>> kv in coreThreads)
            {
                double hi = double.MinValue, lo = double.MaxValue;
                foreach (KeyValuePair<int, double> t in kv.Value) { if (t.Value > hi) hi = t.Value; if (t.Value < lo) lo = t.Value; }
                string id = "cpu.core." + kv.Key + ".usage";
                List<RawSensor> srcs = coreSources[kv.Key];
                acc.Add(id, "Core " + kv.Key + " usage", "cores", "%", R3(hi), kv.Key, srcs[0]);
                foreach (RawSensor t in srcs) if (t.MappedTo == null) t.MappedTo = id;
                // the less busy thread (equal to usage on a core with a single thread): a core is only a fair sample of clock stretching when both threads are busy
                acc.Add("cpu.core." + kv.Key + ".usage_min", "Core " + kv.Key + " usage (less busy thread)", "cores", "%", R3(lo), kv.Key, null);
            }

            // Effective clock per core: HWiNFO's busier thread when its shared memory is there, else LHM's (which averages the two threads).
            int effTop = coreCap == int.MaxValue ? MaxHwinfoCores : Math.Min(coreCap, MaxHwinfoCores);
            for (int c = 0; c < effTop; c++)
            {
                string id = "cpu.core." + c + ".eff_clock";
                if (acc.Has(id)) continue;   // claimed by a user override or the board profile: theirs
                double hv;
                SortedDictionary<int, double> th;
                coreThreads.TryGetValue(c, out th);
                if (cfg.Hwinfo != null && BusierThreadEff(cfg.Hwinfo, c, th, out hv))
                {
                    MappedReading r = acc.Add(id, "Core " + c + " effective", "cores", "MHz", R3(hv), c, null);
                    if (r != null) r.Origin = "hwinfo";
                }
                else
                {
                    RawSensor raw;
                    if (!effs.TryGetValue(c, out raw)) continue;
                    MappedReading r = acc.Add(id, "Core " + c + " effective", "cores", "MHz", R3(raw.Value), c, raw);
                    if (r != null) r.Origin = "lhm";
                }
            }
            return pend;
        }

        private const int MaxHwinfoCores = 256;

        /// <summary>
        /// HWiNFO's effective clock of the core's busier thread. "Busier" = higher usage, from HWiNFO's own "Core N T0/T1 Usage" when it has
        /// both, else from the LHM per-thread loads (<paramref name="lhmThreads"/>, in thread order); with no usage at all the higher of the
        /// two clocks. A core with one thread (no SMT) has only T0.
        /// </summary>
        private static bool BusierThreadEff(HwinfoTable hw, int core, SortedDictionary<int, double> lhmThreads, out double mhz)
        {
            mhz = 0;
            double e0, e1;
            bool h0 = hw.ThreadEffClock(core, 0, out e0);
            bool h1 = hw.ThreadEffClock(core, 1, out e1);
            if (!h0 && !h1) return false;
            if (!h1) { mhz = e0; return true; }
            if (!h0) { mhz = e1; return true; }

            double u0 = 0, u1 = 0;
            bool haveUsage = hw.ThreadUsage(core, 0, out u0) && hw.ThreadUsage(core, 1, out u1);
            if (!haveUsage && lhmThreads != null && lhmThreads.Count >= 2)
            {
                int i = 0;
                foreach (KeyValuePair<int, double> kv in lhmThreads) { if (i == 0) u0 = kv.Value; else if (i == 1) u1 = kv.Value; i++; }
                haveUsage = true;
            }
            if (haveUsage && u0 != u1) mhz = u1 > u0 ? e1 : e0;
            else mhz = Math.Max(e0, e1);   // no usage, or a tie: the thread that actually ran shows the higher effective clock
            return true;
        }

        /// <summary>
        /// Per-core VID and cpu.vid (the highest of them). From HWiNFO when its shared memory has them (source "hwinfo"). Otherwise from
        /// LibreHardwareMonitor, but only when that can be trusted: LHM's per-core VID is wrong on Zen 5 (0.22-0.33 V where HWiNFO shows
        /// 1.28-1.30 V), so on Zen 5, or whenever a per-core VID is below 0.5 V while cpu.vcore is above 0.9 V, they are omitted. Absent, never 0.
        /// </summary>
        private static void FinishVid(CpuPending pend, MapConfig cfg, Acc acc)
        {
            if (cfg.Hwinfo != null)
            {
                SortedDictionary<int, double> hv = new SortedDictionary<int, double>();
                int top = pend.CoreCap == int.MaxValue ? MaxHwinfoCores : Math.Min(pend.CoreCap, MaxHwinfoCores);
                for (int c = 0; c < top; c++)
                {
                    double v;
                    if (cfg.Hwinfo.CoreVid(c, out v)) hv[c] = v;
                }
                if (hv.Count > 0)
                {
                    double best = double.MinValue;
                    foreach (KeyValuePair<int, double> kv in hv)
                    {
                        MappedReading r = acc.Add("cpu.core." + kv.Key + ".vid", "Core " + kv.Key + " VID", "cores", "V", R3(kv.Value), kv.Key, null);
                        if (r != null) r.Origin = "hwinfo";
                        if (kv.Value > best) best = kv.Value;
                    }
                    MappedReading pk = acc.Add("cpu.vid", "VID", "volt", "V", R3(best), -1, null);
                    if (pk != null) pk.Origin = "hwinfo";
                    return;
                }
            }
            if (pend.Vids.Count == 0) return;

            double vcore = double.NaN;
            foreach (MappedReading m in acc.Out) if (m.Id == "cpu.vcore") { vcore = m.Value; break; }
            bool low = false;
            foreach (KeyValuePair<int, RawSensor> kv in pend.Vids) if (kv.Value.Value < 0.5) low = true;
            if (cfg.IsZen5 || (low && vcore > 0.9))
            {
                if (!cfg.WarnedVid)
                {
                    cfg.WarnedVid = true;
                    Program.Log("per-core VID omitted: LibreHardwareMonitor's per-core VID is wrong on Zen 5 (" + (cfg.IsZen5 ? "this CPU is Zen 5" : "it is below 0.5 V while Vcore is above 0.9 V") + "); start HWiNFO with Shared Memory Support on for it");
                }
                return;
            }

            // Per-core VID, and cpu.vid = the highest of them (contract).
            RawSensor bestVid = null;
            foreach (KeyValuePair<int, RawSensor> kv in pend.Vids)
            {
                MappedReading r = acc.Add("cpu.core." + kv.Key + ".vid", "Core " + kv.Key + " VID", "cores", "V", R3(kv.Value.Value), kv.Key, kv.Value);
                if (r != null) r.Origin = "lhm";
                if (bestVid == null || kv.Value.Value > bestVid.Value) bestVid = kv.Value;
            }
            if (bestVid != null)
            {
                MappedReading pk = acc.Add("cpu.vid", "VID", "volt", "V", R3(bestVid.Value), -1, null); // source stays mapped to its own per-core id
                if (pk != null) pk.Origin = "lhm";
            }
        }

        private static void AddUsage(SortedDictionary<int, SortedDictionary<int, double>> threads, Dictionary<int, List<RawSensor>> sources, int core, int order, RawSensor s)
        {
            SortedDictionary<int, double> d;
            if (!threads.TryGetValue(core, out d)) { d = new SortedDictionary<int, double>(); threads[core] = d; }
            d[order] = s.Value;
            List<RawSensor> l;
            if (!sources.TryGetValue(core, out l)) { l = new List<RawSensor>(); sources[core] = l; }
            l.Add(s);
        }

        // ---------------------------------------------------------------- memory
        private static bool IsVirtualMemory(RawSensor s)
        {
            return string.Equals(s.HwName, "Virtual Memory", StringComparison.OrdinalIgnoreCase) || s.HwId == "/vram";
        }

        private static void MapMemory(IList<RawSensor> raws, MapConfig cfg, Acc acc)
        {
            // RAM used / total come from LHM's "Total Memory" device (/ram), NOT from "Virtual Memory" (/vram: commit charge, which also has
            // sensors called "Memory Used" / "Memory Available").
            RawSensor used = null, avail = null;
            foreach (RawSensor s in raws)
            {
                if (s.HwKind != "Memory" || s.Type != "Data" || IsVirtualMemory(s)) continue;
                if (s.Name == "Memory Used" && used == null) used = s;
                else if (s.Name == "Memory Available" && avail == null) avail = s;
            }
            if (used != null && avail != null)
            {
                acc.Add("mem.ram.used", "RAM used", "mem", "bytes", Math.Round(used.Value * GiB), -1, used);
                acc.Add("mem.ram.total", "RAM total", "mem", "bytes", Math.Round((used.Value + avail.Value) * GiB), -1, avail);
            }

            // DIMM temperature sensors are named "DIMM #<index>" (index = SPD bus position, 0-based). Slot name from the board profile,
            // default A1,A2,B1,B2. A module whose index has no slot name is not reported.
            string[] slots = cfg.DimmSlots ?? DefaultDimmSlots;
            foreach (RawSensor s in raws)
            {
                if (s.HwKind != "Memory" || s.Type != "Temperature") continue;
                Match m = ReDimm.Match(s.Name ?? "");
                if (!m.Success) continue;
                int idx = int.Parse(m.Groups[1].Value, CultureInfo.InvariantCulture);
                if (idx < 0 || idx >= slots.Length) continue;
                acc.Add("mem.dimm." + slots[idx] + ".temp", "DIMM " + slots[idx], "mem", "C", R3(s.Value), -1, s);
            }
        }

        // ---------------------------------------------------------------- memory, from HWiNFO (Memory tab)

        // "DDR5 DIMM [#1]: Kingston KF556C40-32 (P0 CHANNEL A/DIMM 1)": the index is the SPD position, the same one LHM's "DIMM #1" uses,
        // so the board profile's dimm_slots table names it (owner's board: #1 -> A2, #3 -> B2).
        private static readonly Regex ReHwDimm = new Regex(@"^DDR\d\s+DIMM\s*\[#(\d+)\]", RegexOptions.IgnoreCase);

        private static void MapHwinfoMemory(MapConfig cfg, Acc acc)
        {
            HwinfoTable hw = cfg.Hwinfo;
            if (hw == null) return;
            string[] slots = cfg.DimmSlots ?? DefaultDimmSlots;
            foreach (HwinfoReading r in hw.Readings)
            {
                if (double.IsNaN(r.Value) || double.IsInfinity(r.Value)) continue;
                string sen = r.Sensor ?? "", lab = r.Label ?? "", unit = r.Unit ?? "";
                string id = null, label = null, u = null, group = "mem";
                double v = r.Value;
                if (string.Equals(sen, "Memory Timings", StringComparison.OrdinalIgnoreCase))
                {
                    if (lab == "Memory Clock" && r.Type == HwinfoTable.TypeClock && unit == "MHz") { id = "mem.mclk"; label = "Memory clock"; u = "MHz"; }
                    else if (r.Type == HwinfoTable.TypeOther && unit == "T")
                    {
                        string t = null;
                        switch (lab)
                        {
                            case "Tcas": t = "cl"; break;
                            case "Trcd": t = "trcd"; break;
                            case "Trp": t = "trp"; break;
                            case "Tras": t = "tras"; break;
                            case "Trc": t = "trc"; break;
                            case "Trfc": t = "trfc"; break;
                            case "Command Rate": t = "cr"; break;
                        }
                        if (t != null && v > 0) { id = "mem.timing." + t; label = lab; u = "clk"; }
                    }
                }
                else if (HwinfoTable.IsFirstCpu(sen))
                {
                    if (lab == "Memory Controller Clock (UCLK)" && r.Type == HwinfoTable.TypeClock && unit == "MHz") { id = "mem.uclk"; label = "UCLK"; u = "MHz"; }
                    else if (lab == "Infinity Fabric Clock (FCLK)" && r.Type == HwinfoTable.TypeClock && unit == "MHz") { id = "mem.fclk"; label = "FCLK"; u = "MHz"; }
                    else if ((lab == "DRAM Read Bandwidth" || lab == "DRAM Write Bandwidth") && (unit == "GB/s" || unit == "MB/s"))
                    {
                        id = lab.IndexOf("Read", StringComparison.Ordinal) >= 0 ? "mem.bw.read" : "mem.bw.write";
                        label = lab; u = "GB/s";
                        if (unit == "MB/s") v = v / 1000.0;
                    }
                    else if (r.Type == HwinfoTable.TypeVolt && unit == "V" && lab.StartsWith("CPU VDDCR_SOC Voltage", StringComparison.OrdinalIgnoreCase)) { id = "cpu.vsoc"; label = "VDDCR_SOC"; u = "V"; group = "volt"; }
                    else if (r.Type == HwinfoTable.TypeVolt && unit == "V" && lab.StartsWith("CPU VDD_MISC Voltage", StringComparison.OrdinalIgnoreCase)) { id = "cpu.vmisc"; label = "VDD_MISC"; u = "V"; group = "volt"; }
                }
                if (id == null && r.Type == HwinfoTable.TypeVolt && unit == "V" && lab.StartsWith("CPU VDDIO", StringComparison.OrdinalIgnoreCase))
                {
                    id = "cpu.vddio"; label = "CPU VDDIO"; u = "V"; group = "volt";
                }
                if (id == null)
                {
                    Match m = ReHwDimm.Match(sen);
                    if (m.Success)
                    {
                        int idx = int.Parse(m.Groups[1].Value, CultureInfo.InvariantCulture);
                        if (idx < 0 || idx >= slots.Length) continue;
                        string p = "mem.dimm." + slots[idx] + ".", d = "DIMM " + slots[idx] + " ";
                        if (r.Type == HwinfoTable.TypeVolt && unit == "V")
                        {
                            if (lab == "VDD (SWA) Voltage") { id = p + "vdd"; label = d + "VDD"; u = "V"; }
                            else if (lab == "VDDQ (SWB) Voltage") { id = p + "vddq"; label = d + "VDDQ"; u = "V"; }
                            else if (lab == "VPP (SWC) Voltage") { id = p + "vpp"; label = d + "VPP"; u = "V"; }
                        }
                        else if (r.Type == HwinfoTable.TypePower && unit == "W" && lab == "Total Power") { id = p + "power"; label = d + "power"; u = "W"; }
                        else if (r.Type == HwinfoTable.TypeTemp && lab == "SPD Hub Temperature") { id = p + "temp"; label = "DIMM " + slots[idx]; u = "C"; }   // only where LHM gave none
                        else if (r.Type == HwinfoTable.TypeOther)
                        {
                            string f = lab == "PMIC High Temperature" ? "pmic_hot" : lab == "PMIC Over Voltage" ? "pmic_ov" : lab == "PMIC Under Voltage" ? "pmic_uv" : null;
                            if (f != null) { id = p + f; label = d + lab; u = "flag"; v = v != 0 ? 1 : 0; }
                        }
                    }
                }
                if (id == null) continue;
                MappedReading mr = acc.Add(id, label, group, u, R3(v), -1, null);
                if (mr != null) mr.Origin = "hwinfo";
            }
        }

        // ---------------------------------------------------------------- GPUs
        private static void MapGpus(IList<RawSensor> raws, Acc acc)
        {
            List<string> ids = new List<string>();
            Dictionary<string, RawSensor> first = new Dictionary<string, RawSensor>();
            foreach (RawSensor s in raws)
            {
                if (!IsGpu(s) || first.ContainsKey(s.HwId)) continue;
                first[s.HwId] = s;
                ids.Add(s.HwId);
            }
            // gpu.0 = first discrete GPU. Integrated graphics (e.g. the Ryzen iGPU) go last.
            List<string> ordered = new List<string>();
            foreach (string id in ids) if (!IsIntegratedGpu(first[id])) ordered.Add(id);
            foreach (string id in ids) if (IsIntegratedGpu(first[id])) ordered.Add(id);

            for (int gi = 0; gi < ordered.Count; gi++)
            {
                string hw = ordered[gi];
                string p = "gpu." + gi + ".";
                RawSensor temp = null, hot = null, usage = null, vUsed = null, vTotal = null;
                RawSensor pwrPackage = null, pwrPower = null, pwrAny = null;
                RawSensor coreClock = null, memClock = null, vcore = null, memJunction = null, memTempAmd = null;
                SortedDictionary<int, RawSensor> fans = new SortedDictionary<int, RawSensor>();   // k (1-based, as the contract) -> "GPU Fan k"

                foreach (RawSensor s in raws)
                {
                    if (!IsGpu(s) || s.HwId != hw) continue;
                    string n = s.Name ?? "";
                    switch (s.Type)
                    {
                        case "Temperature":
                            if (n.Equals("GPU Core", StringComparison.OrdinalIgnoreCase) && temp == null) temp = s;
                            else if (n.Equals("GPU Hot Spot", StringComparison.OrdinalIgnoreCase) && hot == null) hot = s;
                            else if (n.Equals("GPU Memory Junction", StringComparison.OrdinalIgnoreCase) && memJunction == null) memJunction = s;   // NVIDIA
                            else if (s.HwKind == "GpuAmd" && n.Equals("GPU Memory", StringComparison.OrdinalIgnoreCase) && memTempAmd == null) memTempAmd = s; // AMD names it plainly (LHM 0.9.6 AmdGpu)
                            break;
                        case "Clock":
                            if (n.Equals("GPU Core", StringComparison.OrdinalIgnoreCase) && coreClock == null) coreClock = s;
                            else if (n.Equals("GPU Memory", StringComparison.OrdinalIgnoreCase) && memClock == null) memClock = s;
                            break;
                        case "Voltage": // NVIDIA: "GPU Core Voltage"; AMD (and Intel): "GPU Core". Other GPU voltages (GPU SoC, GPU Memory) are not vcore.
                            if ((n.Equals("GPU Core Voltage", StringComparison.OrdinalIgnoreCase) || n.Equals("GPU Core", StringComparison.OrdinalIgnoreCase)) && vcore == null) vcore = s;
                            break;
                        case "Fan": // NVIDIA: "GPU Fan 1", "GPU Fan 2"; AMD: a single "GPU Fan" (= fan 1). Duty (type Control) is not part of the contract.
                            {
                                Match fm = ReGpuFan.Match(n);
                                if (fm.Success)
                                {
                                    int k = fm.Groups[1].Success ? int.Parse(fm.Groups[1].Value, CultureInfo.InvariantCulture) : 1;
                                    if (k >= 1 && !fans.ContainsKey(k)) fans[k] = s;
                                }
                            }
                            break;
                        case "Power":
                            if (n.Equals("GPU Package", StringComparison.OrdinalIgnoreCase)) { if (pwrPackage == null) pwrPackage = s; }
                            else if (n.Equals("GPU Power", StringComparison.OrdinalIgnoreCase)) { if (pwrPower == null) pwrPower = s; }
                            else if (pwrAny == null) pwrAny = s;
                            break;
                        case "Load":
                            if (n.Equals("GPU Core", StringComparison.OrdinalIgnoreCase) && usage == null) usage = s;
                            break;
                        case "SmallData": // LHM reports GPU memory in MB (2^20 bytes)
                            if (n.Equals("GPU Memory Used", StringComparison.OrdinalIgnoreCase) && vUsed == null) vUsed = s;
                            else if (n.Equals("GPU Memory Total", StringComparison.OrdinalIgnoreCase) && vTotal == null) vTotal = s;
                            break;
                    }
                }

                if (temp != null) acc.Add(p + "temp", "GPU", "gpu", "C", R3(temp.Value), -1, temp);
                if (hot != null) acc.Add(p + "hotspot", "GPU hotspot", "gpu", "C", R3(hot.Value), -1, hot);
                RawSensor pw = pwrPackage ?? pwrPower ?? pwrAny;
                if (pw != null) acc.Add(p + "power", "GPU power", "gpu", "W", R3(pw.Value), -1, pw);
                if (usage != null) acc.Add(p + "usage", "GPU usage", "gpu", "%", R3(usage.Value), -1, usage);
                if (vUsed != null) acc.Add(p + "vram.used", "VRAM used", "gpu", "bytes", Math.Round(vUsed.Value * MiB), -1, vUsed);
                if (vTotal != null) acc.Add(p + "vram.total", "VRAM total", "gpu", "bytes", Math.Round(vTotal.Value * MiB), -1, vTotal);

                // 0.2 detail sensors
                if (coreClock != null) acc.Add(p + "core_clock", "GPU core clock", "gpu", "MHz", R3(coreClock.Value), -1, coreClock);
                if (memClock != null) acc.Add(p + "mem_clock", "GPU memory clock", "gpu", "MHz", R3(memClock.Value), -1, memClock);
                if (vcore != null) acc.Add(p + "vcore", "GPU core voltage", "gpu", "V", R3(vcore.Value), -1, vcore);
                RawSensor mt = memJunction ?? memTempAmd;
                if (mt != null) acc.Add(p + "mem_temp", "GPU memory temperature", "gpu", "C", R3(mt.Value), -1, mt);
                foreach (KeyValuePair<int, RawSensor> kv in fans)   // a fan at 0 rpm is a real reading (zero-rpm mode), unlike an empty board header
                    acc.Add(p + "fan." + kv.Key + ".rpm", "GPU fan " + kv.Key, "gpu", "rpm", Math.Round(kv.Value.Value), -1, kv.Value);
            }
        }

        // ---------------------------------------------------------------- board (Super I/O, EC)

        /// <summary>
        /// Fan key from the sensor name. generic = the key comes from a bare "Fan #n" (we do not know what is plugged into header n);
        /// named keys come from words in the name ("CPU Fan", "Water Pump", "Chassis Fan 2").
        /// </summary>
        private static string FanKey(string name, out string label, out bool generic)
        {
            label = null; generic = false;
            if (Regex.IsMatch(name, @"pump|aio|water", RegexOptions.IgnoreCase)) { label = "Pump"; return "pump"; }
            if (Regex.IsMatch(name, @"cpu.*opt|opt.*cpu|\bopt\b", RegexOptions.IgnoreCase)) { label = "CPU opt fan"; return "cpuopt"; }
            if (Regex.IsMatch(name, @"cpu", RegexOptions.IgnoreCase)) { label = "CPU fan"; return "cpu"; }
            Match m = Regex.Match(name, @"(chassis|sys|system|case)\D*(\d+)?", RegexOptions.IgnoreCase);
            if (m.Success)
            {
                string n = m.Groups[2].Success ? m.Groups[2].Value : "1";
                label = "Sys fan " + n;
                return "sys" + n;
            }
            m = Regex.Match(name, @"^Fan\s*#?(\d+)$", RegexOptions.IgnoreCase);
            if (m.Success)
            {
                label = "Fan header " + m.Groups[1].Value;
                generic = true;
                return "fan" + m.Groups[1].Value;
            }
            return null;
        }

        private static void MapBoard(IList<RawSensor> raws, MapConfig cfg, Acc acc)
        {
            // Pass 1: remember which unlabelled fan headers have ever spun. A header nobody plugged a fan into reads 0 rpm forever;
            // showing it would be noise, so a generic "Fan #n" is reported only once it has read above 0 (and then stays reported,
            // because a fan that stops is something the user must see). Named fans are always reported, 0 rpm included.
            foreach (RawSensor s in raws)
            {
                if (!IsBoard(s) || s.Type != "Fan" || s.Value <= 0) continue;
                string label; bool generic;
                string key = FanKey(s.Name ?? "", out label, out generic);
                if (key != null && generic) cfg.LatchedFans.Add(key);
            }

            RawSensor boardVcore = null;
            RawSensor vddio = null;
            foreach (RawSensor s in raws)
            {
                if (!IsBoard(s)) continue;
                string n = s.Name ?? "";
                switch (s.Type)
                {
                    case "Temperature":
                        if (Regex.IsMatch(n, @"VRM|MOS", RegexOptions.IgnoreCase))
                            acc.Add("board.vrm.temp", "VRM", "board", "C", R3(s.Value), -1, s);
                        else if (Regex.IsMatch(n, @"chipset|PCH", RegexOptions.IgnoreCase))
                            acc.Add("board.chipset.temp", "Chipset", "board", "C", R3(s.Value), -1, s);
                        break;

                    case "Fan":
                    case "Control": // Control = duty cycle %, read only (we never touch ISensor.Control)
                        {
                            string label; bool generic;
                            string key = FanKey(n, out label, out generic);
                            if (key == null) break;
                            if (generic && !cfg.LatchedFans.Contains(key)) break;
                            if (s.Type == "Fan") acc.Add("fan." + key + ".rpm", label, "fans", "rpm", Math.Round(s.Value), -1, s);
                            else acc.Add("fan." + key + ".duty", label + " duty", "fans", "%", R3(s.Value), -1, s);
                        }
                        break;

                    case "Voltage":
                        if (boardVcore == null && Regex.IsMatch(n, @"^(CPU )?Vcore$", RegexOptions.IgnoreCase)) boardVcore = s; // fallback only
                        else if (vddio == null && Regex.IsMatch(n, @"VDDIO|VDD_IO|VDDQ|DRAM", RegexOptions.IgnoreCase)) vddio = s;
                        break;
                }
            }
            if (vddio != null) acc.Add("cpu.vddio", "VDDIO", "volt", "V", R3(vddio.Value), -1, vddio);
            if (boardVcore != null && !acc.Has("cpu.vcore"))
                acc.Add("cpu.vcore", "Vcore (Super I/O)", "volt", "V", R3(boardVcore.Value), -1, boardVcore);
        }

        // ---------------------------------------------------------------- drives
        private static int TrailingNumber(string s)
        {
            Match m = Regex.Match(s ?? "", @"(\d+)$");
            return m.Success ? int.Parse(m.Groups[1].Value, CultureInfo.InvariantCulture) : int.MaxValue;
        }

        private static void MapStorage(IList<RawSensor> raws, Acc acc)
        {
            List<string> ids = new List<string>();
            Dictionary<string, RawSensor> best = new Dictionary<string, RawSensor>();
            Dictionary<string, int> rank = new Dictionary<string, int>();
            foreach (RawSensor s in raws)
            {
                if (s.HwKind != "Storage" || s.Type != "Temperature") continue;
                string n = s.Name ?? "";
                int r = n.Equals("Temperature", StringComparison.OrdinalIgnoreCase) ? 0
                      : n.Equals("Composite Temperature", StringComparison.OrdinalIgnoreCase) ? 1 : 2;
                int cur;
                if (!rank.TryGetValue(s.HwId, out cur)) { ids.Add(s.HwId); rank[s.HwId] = r; best[s.HwId] = s; }
                else if (r < cur) { rank[s.HwId] = r; best[s.HwId] = s; }
            }
            // Stable numbering: by the number at the end of the LHM device id (/nvme/0, /nvme/1 ...), not by enumeration order.
            ids.Sort(delegate(string a, string b)
            {
                int c = TrailingNumber(a).CompareTo(TrailingNumber(b));
                return c != 0 ? c : string.CompareOrdinal(a, b);
            });
            Dictionary<string, int> nameCount = new Dictionary<string, int>();
            foreach (string id in ids) { string nm = best[id].HwName ?? ""; int c; nameCount.TryGetValue(nm, out c); nameCount[nm] = c + 1; }

            // 0.2: lifetime host reads / writes (SMART). LHM type Data = GiB (2^30 bytes); the NVMe path computes
            // DataUnitsRead * 512000 / 2^30 and truncates to a whole number, so the bytes are exact to +-1 GiB. See SENSOR-MAP.md.
            Dictionary<string, RawSensor> dataRead = new Dictionary<string, RawSensor>();
            Dictionary<string, RawSensor> dataWritten = new Dictionary<string, RawSensor>();
            foreach (RawSensor s in raws)
            {
                if (s.HwKind != "Storage" || s.Type != "Data") continue;
                if (string.Equals(s.Name, "Data Read", StringComparison.OrdinalIgnoreCase) && !dataRead.ContainsKey(s.HwId)) dataRead[s.HwId] = s;
                else if (string.Equals(s.Name, "Data Written", StringComparison.OrdinalIgnoreCase) && !dataWritten.ContainsKey(s.HwId)) dataWritten[s.HwId] = s;
            }

            for (int i = 0; i < ids.Count; i++)
            {
                RawSensor t = best[ids[i]];
                string label = string.IsNullOrEmpty(t.HwName) ? "Drive " + i : t.HwName;
                if (nameCount[t.HwName ?? ""] > 1) label += " #" + i;   // two identical models: tell them apart
                acc.Add("drive." + i + ".temp", label, "drives", "C", R3(t.Value), -1, t);
                RawSensor rd, wr;
                if (dataRead.TryGetValue(ids[i], out rd)) acc.Add("drive." + i + ".read_total", label + " total read", "drives", "bytes", Math.Round(rd.Value * GiB), -1, rd);
                if (dataWritten.TryGetValue(ids[i], out wr)) acc.Add("drive." + i + ".write_total", label + " total written", "drives", "bytes", Math.Round(wr.Value * GiB), -1, wr);
            }
        }
    }
}
