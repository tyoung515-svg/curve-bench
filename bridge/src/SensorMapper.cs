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

        public JObj ToJson()
        {
            JObj o = new JObj();
            o.Add("id", Id).Add("label", Label).Add("group", Group).Add("unit", Unit).Add("value", Value);
            if (Core >= 0) o.Add("core", Core);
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

        private sealed class Acc
        {
            public readonly List<MappedReading> Out = new List<MappedReading>();
            public readonly HashSet<string> Seen = new HashSet<string>();

            public bool Has(string id) { return Seen.Contains(id); }

            public void Add(string id, string label, string group, string unit, double value, int core, RawSensor src)
            {
                if (double.IsNaN(value) || double.IsInfinity(value)) return; // never emit NaN / "unknown as 0"
                if (!Seen.Add(id)) return;                                   // first match wins
                MappedReading r = new MappedReading();
                r.Id = id; r.Label = label; r.Group = group; r.Unit = unit;
                r.Value = value; r.Core = core; r.Source = src;
                Out.Add(r);
                if (src != null) src.MappedTo = id;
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

        // Ids a rule may target: scalar readings whose LHM value needs no unit conversion.
        private static readonly Regex ReRuleId = new Regex(
            @"^(cpu\.(tctl|package_power|usage|vcore|vid|vsoc|vmisc|vddio)|cpu\.ccd\d+\.temp|cpu\.core\.\d+\.(usage|clock|eff_clock|vid)|mem\.dimm\.[A-Z]\d\.temp|gpu\.\d+\.(temp|hotspot|power|usage)|board\.(vrm|chipset|mb)\.temp|fan\.[a-z0-9_]+\.(rpm|duty)|drive\.\d+\.temp)$");
        private static readonly Regex ReCoreId = new Regex(@"^cpu\.core\.(\d+)\.");

        public static bool RuleIdAllowed(string id) { return id != null && ReRuleId.IsMatch(id); }

        private static string UnitFor(string id)
        {
            if (id.EndsWith(".rpm", StringComparison.Ordinal)) return "rpm";
            if (id.EndsWith(".temp", StringComparison.Ordinal) || id.EndsWith(".hotspot", StringComparison.Ordinal) || id == "cpu.tctl") return "C";
            if (id.EndsWith("power", StringComparison.Ordinal)) return "W";
            if (id.EndsWith(".usage", StringComparison.Ordinal) || id == "cpu.usage" || id.EndsWith(".duty", StringComparison.Ordinal)) return "%";
            if (id.EndsWith("clock", StringComparison.Ordinal)) return "MHz";
            if (id.EndsWith(".vid", StringComparison.Ordinal) || id.StartsWith("cpu.v", StringComparison.Ordinal)) return "V";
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

            MapCpu(rest, cfg, acc);
            MapMemory(rest, cfg, acc);
            MapGpus(rest, acc);
            MapBoard(rest, cfg, acc);
            MapStorage(rest, acc);
            return acc.Out;
        }

        // ---------------------------------------------------------------- CPU
        private static void MapCpu(IList<RawSensor> raws, MapConfig cfg, Acc acc)
        {
            string cpuHw = null;
            foreach (RawSensor s in raws) { if (IsCpu(s)) { cpuHw = s.HwId; break; } } // first CPU package only
            if (cpuHw == null) return;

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

            List<KeyValuePair<int, RawSensor>> logicalLoads = new List<KeyValuePair<int, RawSensor>>();   // "CPU Core #k": k-1 = OS logical processor
            SortedDictionary<int, List<RawSensor>> threadLoads = new SortedDictionary<int, List<RawSensor>>(); // "CPU Core #c Thread #t": c-1 = core
            SortedDictionary<int, RawSensor> vids = new SortedDictionary<int, RawSensor>();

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
                        break;

                    case "Load":
                        if (n.Equals("CPU Total", StringComparison.OrdinalIgnoreCase))
                            acc.Add("cpu.usage", "CPU usage", "cpu", "%", R3(s.Value), -1, s);
                        else if ((m = ReCpuLoadN.Match(n)).Success)
                            logicalLoads.Add(new KeyValuePair<int, RawSensor>(int.Parse(m.Groups[1].Value, CultureInfo.InvariantCulture) - 1, s));
                        else if ((m = ReThreadLoad.Match(n)).Success)
                        {
                            int c = int.Parse(m.Groups[1].Value, CultureInfo.InvariantCulture) - 1;
                            List<RawSensor> l;
                            if (!threadLoads.TryGetValue(c, out l)) { l = new List<RawSensor>(); threadLoads[c] = l; }
                            l.Add(s);
                        }
                        break;

                    case "Clock":
                        if ((m = ReCoreEff.Match(n)).Success)
                        {
                            int c = int.Parse(m.Groups[1].Value, CultureInfo.InvariantCulture) - 1;
                            if (c >= 0 && c < coreCap) acc.Add("cpu.core." + c + ".eff_clock", "Core " + c + " effective", "cores", "MHz", R3(s.Value), c, s);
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
                            if (c >= 0 && c < coreCap && !vids.ContainsKey(c)) vids[c] = s;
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

            // Per-core VID, and cpu.vid = the highest of them (contract).
            RawSensor bestVid = null;
            foreach (KeyValuePair<int, RawSensor> kv in vids)
            {
                acc.Add("cpu.core." + kv.Key + ".vid", "Core " + kv.Key + " VID", "cores", "V", R3(kv.Value.Value), kv.Key, kv.Value);
                if (bestVid == null || kv.Value.Value > bestVid.Value) bestVid = kv.Value;
            }
            if (bestVid != null) acc.Add("cpu.vid", "VID", "volt", "V", R3(bestVid.Value), -1, null); // source stays mapped to its own per-core id

            // Per-core usage = the busiest of the core's logical processors (contract). LibreHardwareMonitor names its load sensors
            // "CPU Core #1".."CPU Core #N" for the N *logical* processors in OS order, so the core of each one comes from the OS
            // topology (GetLogicalProcessorInformationEx), never from an assumed 2n / 2n+1 layout.
            SortedDictionary<int, double> coreUsage = new SortedDictionary<int, double>();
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
                        AddUsage(coreUsage, coreSources, core, kv.Value);
                    }
                }
                else if (cfg.LogicalToCore == null && clockCores > 0 && logicalLoads.Count == clockCores)
                {
                    // No OS topology, but there are exactly as many load sensors as per-core clocks: these are per-core already (no SMT).
                    mapped = true;
                    foreach (KeyValuePair<int, RawSensor> kv in logicalLoads)
                        if (kv.Key >= 0 && kv.Key < coreCap) AddUsage(coreUsage, coreSources, kv.Key, kv.Value);
                }
                // else: cannot tell which logical processor belongs to which core -> no per-core usage, rather than a guess.
                if (!mapped && !cfg.WarnedUsage) { cfg.WarnedUsage = true; Program.Log("per-core usage skipped: " + logicalLoads.Count + " CPU load sensors cannot be assigned to cores (no matching OS topology)"); }
            }
            foreach (KeyValuePair<int, List<RawSensor>> kv in threadLoads)
            {
                if (kv.Key < 0 || kv.Key >= coreCap) continue;
                foreach (RawSensor t in kv.Value) AddUsage(coreUsage, coreSources, kv.Key, t);
            }
            foreach (KeyValuePair<int, double> kv in coreUsage)
            {
                string id = "cpu.core." + kv.Key + ".usage";
                List<RawSensor> srcs = coreSources[kv.Key];
                acc.Add(id, "Core " + kv.Key + " usage", "cores", "%", R3(kv.Value), kv.Key, srcs[0]);
                foreach (RawSensor t in srcs) if (t.MappedTo == null) t.MappedTo = id;
            }
        }

        private static void AddUsage(SortedDictionary<int, double> usage, Dictionary<int, List<RawSensor>> sources, int core, RawSensor s)
        {
            double cur;
            if (!usage.TryGetValue(core, out cur) || s.Value > cur) usage[core] = s.Value;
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

                foreach (RawSensor s in raws)
                {
                    if (!IsGpu(s) || s.HwId != hw) continue;
                    string n = s.Name ?? "";
                    switch (s.Type)
                    {
                        case "Temperature":
                            if (n.Equals("GPU Core", StringComparison.OrdinalIgnoreCase) && temp == null) temp = s;
                            else if (n.Equals("GPU Hot Spot", StringComparison.OrdinalIgnoreCase) && hot == null) hot = s;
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
            for (int i = 0; i < ids.Count; i++)
            {
                RawSensor t = best[ids[i]];
                string label = string.IsNullOrEmpty(t.HwName) ? "Drive " + i : t.HwName;
                if (nameCount[t.HwName ?? ""] > 1) label += " #" + i;   // two identical models: tell them apart
                acc.Add("drive." + i + ".temp", label, "drives", "C", R3(t.Value), -1, t);
            }
        }
    }
}
