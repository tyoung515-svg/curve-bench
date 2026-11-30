// Self test for SensorMapper, Topology and BoardProfiles, runnable without hardware: cb-bridge.exe --selftest-map
// The canned sensor lists imitate what LibreHardwareMonitorLib 0.9.6 reports on the 9950X / ROG STRIX X870-F
// (names, types and ordering taken from the real --dump-sensors output of 2026-12-01; values invented).
// test.ps1 additionally runs the real dump itself through the mapper (--map-dump, bridge/tests/data/).
using System;
using System.Collections.Generic;
using System.IO;
using System.Text.RegularExpressions;

namespace CurveBench.Bridge
{
    internal static class MapSelfTest
    {
        private static int _fail;
        private static Action<string> _emit;

        private static RawSensor S(string hwKind, string hwName, string hwId, string type, string name, double value)
        {
            RawSensor r = new RawSensor();
            r.HwKind = hwKind; r.HwName = hwName; r.HwId = hwId; r.Type = type; r.Name = name; r.Value = value;
            r.Id = hwId + "/" + type.ToLowerInvariant() + "/" + name;
            return r;
        }

        private static void Check(bool ok, string what)
        {
            if (!ok) { _fail++; _emit("FAIL " + what); } else { _emit("ok   " + what); }
        }

        private static MappedReading Find(List<MappedReading> l, string id)
        {
            foreach (MappedReading m in l) if (m.Id == id) return m;
            return null;
        }

        private static void Expect(List<MappedReading> l, string id, string unit, double value)
        {
            MappedReading m = Find(l, id);
            Check(m != null && m.Unit == unit && Math.Abs(m.Value - value) < 0.0005, id + " = " + value + " " + unit + (m == null ? " (missing)" : " (got " + m.Value + " " + m.Unit + ")"));
        }

        private static bool NoneWithPrefix(List<MappedReading> l, string prefix)
        {
            foreach (MappedReading m in l) if (m.Id.StartsWith(prefix, StringComparison.Ordinal)) return false;
            return true;
        }

        // ---- the profile used by the tests (same shape as bridge/boards/*.json)
        private const string ProfileJson =
            "{\"version\":1,\"name\":\"test board\",\"match\":{\"manufacturer\":\"ASUSTeK\",\"models\":[\"ROG STRIX X870-F GAMING WIFI\"]},\"dimm_slots\":[\"A1\",\"A2\",\"B1\",\"B2\"],\"sensors\":[" +
            "{\"hw_kind\":\"SuperIO\",\"hw_name\":\"Nuvoton NCT6701D\",\"type\":\"Fan\",\"name\":\"Fan #2\",\"id\":\"fan.cpu.rpm\",\"label\":\"CPU fan\"}," +
            "{\"hw_kind\":\"SuperIO\",\"hw_name\":\"Nuvoton NCT6701D\",\"type\":\"Control\",\"name\":\"Fan #2\",\"id\":\"fan.cpu.duty\",\"label\":\"CPU fan duty\"}," +
            "{\"hw_kind\":\"SuperIO\",\"hw_name\":\"Nuvoton NCT6701D\",\"type\":\"Fan\",\"name\":\"Fan #7\",\"id\":\"fan.pump.rpm\",\"label\":\"AIO pump\"}," +
            "{\"hw_kind\":\"SuperIO\",\"hw_name\":\"Nuvoton NCT6701D\",\"type\":\"Temperature\",\"name\":\"Temperature #2\",\"id\":\"board.mb.temp\",\"label\":\"Motherboard\"}," +
            "{\"hw_kind\":\"SuperIO\",\"hw_name\":\"Other Chip\",\"type\":\"Fan\",\"name\":\"Fan #1\",\"id\":\"fan.sys1.rpm\"}," +
            "{\"type\":\"Fan\",\"id\":\"fan.broken.rpm\"}," +
            "{\"type\":\"Fan\",\"name\":\"Fan #9\",\"id\":\"mem.ram.used\"}]}";

        private static List<RawSensor> BoardSensors(double fan1, double fan2, double fan3, double fan7)
        {
            const string hw = "Nuvoton NCT6701D", id = "/lpc/nct6701d/0";
            List<RawSensor> l = new List<RawSensor>();
            l.Add(S("SuperIO", hw, id, "Control", "Fan #1", 71.0));
            l.Add(S("SuperIO", hw, id, "Control", "Fan #2", 41.2));
            l.Add(S("SuperIO", hw, id, "Control", "Fan #3", 71.0));
            l.Add(S("SuperIO", hw, id, "Control", "Fan #7", 100.0));
            l.Add(S("SuperIO", hw, id, "Voltage", "Vcore", 1.112));
            l.Add(S("SuperIO", hw, id, "Voltage", "Voltage #7", 1.064));
            l.Add(S("SuperIO", hw, id, "Temperature", "Temperature #1", 41.0));
            l.Add(S("SuperIO", hw, id, "Temperature", "Temperature #2", 32.0));
            l.Add(S("SuperIO", hw, id, "Fan", "Fan #1", fan1));
            l.Add(S("SuperIO", hw, id, "Fan", "Fan #2", fan2));
            l.Add(S("SuperIO", hw, id, "Fan", "Fan #3", fan3));
            l.Add(S("SuperIO", hw, id, "Fan", "Fan #7", fan7));
            return l;
        }

        /// <summary>Hand-built SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX records, x64 layout, one processor group.</summary>
        private static byte[] Records(params ulong[] coreMasks)
        {
            List<byte> b = new List<byte>();
            foreach (ulong mask in coreMasks)
            {
                if (mask == 0)
                {   // a record of another relationship (RelationCache = 2) that must be skipped by its Size
                    b.AddRange(BitConverter.GetBytes(2)); b.AddRange(BitConverter.GetBytes(24u)); b.AddRange(new byte[16]);
                    continue;
                }
                byte[] rec = new byte[48];
                BitConverter.GetBytes(0).CopyTo(rec, 0);              // RelationProcessorCore
                BitConverter.GetBytes(48u).CopyTo(rec, 4);            // Size
                rec[8] = 1;                                           // Flags: LTP_PC_SMT
                BitConverter.GetBytes((ushort)1).CopyTo(rec, 30);     // GroupCount
                BitConverter.GetBytes(mask).CopyTo(rec, 32);          // GroupMask[0].Mask
                BitConverter.GetBytes((ushort)0).CopyTo(rec, 40);     // GroupMask[0].Group
                b.AddRange(rec);
            }
            return b.ToArray();
        }

        private static bool SameMap(int[] a, int[] b)
        {
            if (a == null || b == null || a.Length != b.Length) return false;
            for (int i = 0; i < a.Length; i++) if (a[i] != b[i]) return false;
            return true;
        }

        public static int Run(Action<string> emit)
        {
            _emit = emit;
            _fail = 0;
            Program.Quiet = true;
            Action<string> quiet = delegate(string l) { };

            // ================================================================ OS topology parser
            byte[] pairs = Records(0x3, 0x0, 0xC, 0x30, 0xC0);   // cores = LP{0,1} {2,3} {4,5} {6,7}, with a foreign record in between
            int[] mp = Topology.ParseProcessorCores(pairs, pairs.Length);
            Check(SameMap(mp, new int[] { 0, 0, 1, 1, 2, 2, 3, 3 }), "topology: 4 SMT cores with adjacent threads parse to 0,0,1,1,2,2,3,3");
            // cores are listed out of order and pair LP i with i+4 (NOT 2n/2n+1): LP0+LP4, LP1+LP5, LP2+LP6, LP3+LP7
            byte[] split = Records(0x44, 0x11, 0x88, 0x22);
            int[] ms = Topology.ParseProcessorCores(split, split.Length);
            Check(SameMap(ms, new int[] { 0, 1, 2, 3, 0, 1, 2, 3 }), "topology: cores listed out of order, threads paired i / i+4, parse to 0,1,2,3,0,1,2,3 (no 2n/2n+1 assumption)");
            Check(Topology.CoreCount(ms) == 4 && Topology.LogicalCount(ms) == 8, "topology: 4 cores, 8 logical processors");
            Check(Topology.ParseProcessorCores(new byte[0], 0) == null && Topology.ParseProcessorCores(pairs, 12) == null, "topology: empty or truncated buffer -> null, no exception");
            Check(SameMap(Topology.FromSpec("pairs:2"), new int[] { 0, 0, 1, 1 }) && SameMap(Topology.FromSpec("split:2"), new int[] { 0, 1, 0, 1 }) && Topology.FromSpec("none") == null, "topology: synthetic specs pairs/split/none");

            // ================================================================ canned system
            List<RawSensor> raw = new List<RawSensor>();
            const string cpu = "/amdcpu/0";
            const string cpuName = "AMD Ryzen 9 9950X";
            // 8 logical processors on 4 cores (OS table: split:4 -> core i = LP i and LP i+4); loads are per LOGICAL processor
            double[] lp = new double[] { 10, 20, 30, 40, 80, 5, 25, 35 };
            for (int i = 0; i < 8; i++) raw.Add(S("Cpu", cpuName, cpu, "Load", "CPU Core #" + (i + 1), lp[i]));
            raw.Add(S("Cpu", cpuName, cpu, "Load", "CPU Total", 14.0));
            raw.Add(S("Cpu", cpuName, cpu, "Load", "CPU Core Max", 80.0));                 // dropped
            raw.Add(S("Cpu", cpuName, cpu, "Temperature", "Core (Tctl/Tdie)", 52.4));
            raw.Add(S("Cpu", cpuName, cpu, "Temperature", "CCD1 (Tdie)", 53.8));
            raw.Add(S("Cpu", cpuName, cpu, "Temperature", "CCD2 (Tdie)", 50.3));
            raw.Add(S("Cpu", cpuName, cpu, "Temperature", "CCDs Max (Tdie)", 53.8));       // dropped
            raw.Add(S("Cpu", cpuName, cpu, "Power", "Package", 61.0));
            raw.Add(S("Cpu", cpuName, cpu, "Power", "Core #1 (SMU)", 4.5));                // dropped
            for (int c = 1; c <= 4; c++)
            {
                raw.Add(S("Cpu", cpuName, cpu, "Clock", "Core #" + c, 5000 + c));
                raw.Add(S("Cpu", cpuName, cpu, "Clock", "Core #" + c + " (Effective)", 1000 + c));
                raw.Add(S("Cpu", cpuName, cpu, "Voltage", "Core #" + c + " VID", 0.30 + 0.01 * c));
            }
            raw.Add(S("Cpu", cpuName, cpu, "Clock", "Core #6", 4000));                      // a core the OS does not have: must never be emitted
            raw.Add(S("Cpu", cpuName, cpu, "Voltage", "Core #6 VID", 1.4));                 // same
            raw.Add(S("Cpu", cpuName, cpu, "Clock", "Bus Speed", 100));                    // dropped
            raw.Add(S("Cpu", cpuName, cpu, "Clock", "Core #3", double.NaN));               // NaN: dropped (Core #3 clock has a good value above)

            // memory: Virtual Memory is listed FIRST, like LHM does, and must be ignored
            raw.Add(S("Memory", "Virtual Memory", "/vram", "Data", "Memory Used", 40.0));
            raw.Add(S("Memory", "Virtual Memory", "/vram", "Data", "Memory Available", 27.0));
            raw.Add(S("Memory", "Total Memory", "/ram", "Data", "Memory Used", 17.8));
            raw.Add(S("Memory", "Total Memory", "/ram", "Data", "Memory Available", 45.2));
            raw.Add(S("Memory", "Kingston - KF556C40-32 (#3)", "/memory/dimm/3", "Temperature", "DIMM #3", 39.25));
            raw.Add(S("Memory", "Kingston - KF556C40-32 (#3)", "/memory/dimm/3", "Temperature", "Thermal Sensor High Limit", 55));
            raw.Add(S("Memory", "Kingston - KF556C40-32 (#1)", "/memory/dimm/1", "Temperature", "Temperature Sensor Resolution", 0.25));
            raw.Add(S("Memory", "Kingston - KF556C40-32 (#1)", "/memory/dimm/1", "Temperature", "DIMM #1", 41.25));
            raw.Add(S("Memory", "Kingston - KF556C40-32 (#5)", "/memory/dimm/5", "Temperature", "DIMM #5", 44.0));   // no slot for index 5

            // GPUs: integrated listed first, discrete second
            raw.Add(S("GpuAmd", "AMD Radeon(TM) Graphics", "/gpu-amd/0", "Temperature", "GPU VR SoC", 52.0));
            raw.Add(S("GpuAmd", "AMD Radeon(TM) Graphics", "/gpu-amd/0", "Load", "GPU Core", 1.0));
            raw.Add(S("GpuNvidia", "NVIDIA GeForce RTX 4070 Ti SUPER", "/gpu-nvidia/0", "Temperature", "GPU Core", 42.0));
            raw.Add(S("GpuNvidia", "NVIDIA GeForce RTX 4070 Ti SUPER", "/gpu-nvidia/0", "Temperature", "GPU Hot Spot", 53.0));
            raw.Add(S("GpuNvidia", "NVIDIA GeForce RTX 4070 Ti SUPER", "/gpu-nvidia/0", "Power", "GPU Package", 31.0));
            raw.Add(S("GpuNvidia", "NVIDIA GeForce RTX 4070 Ti SUPER", "/gpu-nvidia/0", "Load", "GPU Core", 6.0));
            raw.Add(S("GpuNvidia", "NVIDIA GeForce RTX 4070 Ti SUPER", "/gpu-nvidia/0", "SmallData", "GPU Memory Used", 3174.0));
            raw.Add(S("GpuNvidia", "NVIDIA GeForce RTX 4070 Ti SUPER", "/gpu-nvidia/0", "SmallData", "GPU Memory Total", 16384.0));
            raw.Add(S("GpuNvidia", "NVIDIA GeForce RTX 4070 Ti SUPER", "/gpu-nvidia/0", "Fan", "GPU Fan 1", 1200)); // dropped

            // drives: LHM enumerates nvme/1 before nvme/0 and both have the same model name
            raw.Add(S("Storage", "WD_BLACK SN850X 2000GB", "/nvme/1", "Temperature", "Composite Temperature", 40.0));
            raw.Add(S("Storage", "WD_BLACK SN850X 2000GB", "/nvme/1", "Temperature", "Warning Temperature", 89.0));
            raw.Add(S("Storage", "WD_BLACK SN850X 2000GB", "/nvme/0", "Temperature", "Composite Temperature", 46.0));

            // values that must never reach the output as numbers
            raw.Add(S("Cpu", cpuName, cpu, "Temperature", "CCD3 (Tdie)", double.PositiveInfinity));

            // ================================================================ per-core usage from the OS topology
            MapConfig cfg = new MapConfig();
            cfg.LogicalToCore = Topology.FromSpec("split:4");
            List<MappedReading> m = SensorMapper.Map(raw, cfg);

            Expect(m, "cpu.core.0.usage", "%", 80);   // LP0 = 10, LP4 = 80 -> busier thread
            Expect(m, "cpu.core.1.usage", "%", 20);   // LP1 = 20, LP5 = 5
            Expect(m, "cpu.core.2.usage", "%", 30);   // LP2 = 30, LP6 = 25
            Expect(m, "cpu.core.3.usage", "%", 40);   // LP3 = 40, LP7 = 35
            Check(Find(m, "cpu.core.4.usage") == null && Find(m, "cpu.core.7.usage") == null, "no per-core usage for ids >= number of cores (8 logical processors did not become 8 cores)");
            Check(Find(m, "cpu.core.5.clock") == null && Find(m, "cpu.core.5.vid") == null, "no clock / VID for a core the OS does not have (Core #6)");
            Expect(m, "cpu.usage", "%", 14.0);
            Expect(m, "cpu.tctl", "C", 52.4);
            Expect(m, "cpu.ccd0.temp", "C", 53.8);
            Expect(m, "cpu.ccd1.temp", "C", 50.3);
            Check(Find(m, "cpu.ccd2.temp") == null, "infinite CCD temperature is dropped");
            Expect(m, "cpu.package_power", "W", 61.0);
            Expect(m, "cpu.core.0.clock", "MHz", 5001);
            Expect(m, "cpu.core.3.clock", "MHz", 5004);
            Expect(m, "cpu.core.0.eff_clock", "MHz", 1001);
            Expect(m, "cpu.core.0.vid", "V", 0.31);
            Expect(m, "cpu.core.3.vid", "V", 0.34);
            Expect(m, "cpu.vid", "V", 0.34);              // max of the per-core VIDs (contract)
            Check(Find(m, "cpu.core.0.vid").Group == "cores" && Find(m, "cpu.core.0.vid").Core == 0, "cpu.core.<n>.vid has group cores and a core field");
            int vidCount = 0; foreach (MappedReading r in m) if (r.Id == "cpu.vid") vidCount++;
            Check(vidCount == 1, "cpu.vid is emitted once (the 16 per-core VIDs no longer collide)");

            // not enough information about the logical processors -> no per-core usage, never a guess
            MapConfig wrong = new MapConfig();
            wrong.LogicalToCore = Topology.FromSpec("split:3");   // OS says 6 logical processors but LHM has 8 load sensors
            List<MappedReading> mw = SensorMapper.Map(raw, wrong);
            Check(NoneWithPrefix(mw, "cpu.core.") == false && Find(mw, "cpu.core.0.usage") == null, "load sensor count differs from the OS logical processor count -> no per-core usage");
            List<MappedReading> mn = SensorMapper.Map(raw, null);
            Check(Find(mn, "cpu.core.0.usage") == null, "no OS topology and 8 load sensors vs 4 clocks -> no per-core usage (no 2n/2n+1 guess)");
            List<RawSensor> noSmt = new List<RawSensor>();
            for (int c = 1; c <= 4; c++) { noSmt.Add(S("Cpu", cpuName, cpu, "Clock", "Core #" + c, 5000 + c)); noSmt.Add(S("Cpu", cpuName, cpu, "Load", "CPU Core #" + c, 10.0 * c)); }
            Expect(SensorMapper.Map(noSmt, null), "cpu.core.2.usage", "%", 30);   // no SMT: as many load sensors as core clocks
            List<RawSensor> thr = new List<RawSensor>();
            thr.Add(S("Cpu", cpuName, cpu, "Load", "CPU Core #1 Thread #1", 10)); thr.Add(S("Cpu", cpuName, cpu, "Load", "CPU Core #1 Thread #2", 30));
            Expect(SensorMapper.Map(thr, null), "cpu.core.0.usage", "%", 30);     // per-thread sensors of a core: the busier one

            // ================================================================ memory, DIMMs, GPUs, drives
            Expect(m, "mem.ram.used", "bytes", Math.Round(17.8 * 1073741824.0));
            Expect(m, "mem.ram.total", "bytes", Math.Round(63.0 * 1073741824.0));   // Total Memory only; Virtual Memory (40 + 27) ignored
            Expect(m, "mem.dimm.A2.temp", "C", 41.25);    // LHM DIMM #1 -> A2
            Expect(m, "mem.dimm.B2.temp", "C", 39.25);    // LHM DIMM #3 -> B2
            Check(NoneWithPrefix(m, "mem.dimm.A1") && NoneWithPrefix(m, "mem.dimm.B1") && m.FindAll(delegate(MappedReading r) { return r.Id.StartsWith("mem.dimm."); }).Count == 2,
                  "only DIMM #n temperature sensors count (not 'Thermal Sensor High Limit'), and index 5 has no slot");
            MapConfig custom = new MapConfig(); custom.DimmSlots = new string[] { "A1", "B1", "A2", "B2", "C1", "C2" }; custom.LogicalToCore = cfg.LogicalToCore;
            List<MappedReading> mc = SensorMapper.Map(raw, custom);
            Check(Find(mc, "mem.dimm.B1.temp") != null && Find(mc, "mem.dimm.B2.temp") != null && Find(mc, "mem.dimm.C2.temp") != null && Find(mc, "mem.dimm.A2.temp") == null, "board profile dimm_slots changes the DIMM index -> slot table (DIMM #1, #3, #5 -> B1, B2, C2)");

            Expect(m, "gpu.0.temp", "C", 42.0);           // discrete GPU is gpu.0 although the iGPU was listed first
            Expect(m, "gpu.0.hotspot", "C", 53.0);
            Expect(m, "gpu.0.power", "W", 31.0);
            Expect(m, "gpu.0.usage", "%", 6.0);
            Expect(m, "gpu.0.vram.used", "bytes", 3174.0 * 1048576.0);
            Expect(m, "gpu.0.vram.total", "bytes", 17179869184.0);
            Expect(m, "gpu.1.usage", "%", 1.0);           // iGPU after it

            Expect(m, "drive.0.temp", "C", 46.0);         // /nvme/0 is drive.0 although LHM listed /nvme/1 first
            Expect(m, "drive.1.temp", "C", 40.0);
            Check(Find(m, "drive.0.temp").Label == "WD_BLACK SN850X 2000GB #0" && Find(m, "drive.1.temp").Label == "WD_BLACK SN850X 2000GB #1", "two drives with the same model name get distinguishable labels");

            // ================================================================ board: generic rules, latch, profile, overrides
            List<RawSensor> b0 = BoardSensors(0, 887.5, 0, 3020.1);
            MapConfig plain = new MapConfig();
            List<MappedReading> mb = SensorMapper.Map(b0, plain);
            Check(Find(mb, "fan.fan1.rpm") == null && Find(mb, "fan.fan3.rpm") == null && Find(mb, "fan.fan1.duty") == null && Find(mb, "fan.fan3.duty") == null, "unlabelled fan headers reading 0 rpm (and their duty) are not reported");
            Expect(mb, "fan.fan2.rpm", "rpm", 888);       // generic Fan #2 spins: reported under its header number
            Expect(mb, "fan.fan2.duty", "%", 41.2);
            Expect(mb, "fan.fan7.rpm", "rpm", 3020);
            Check(Find(mb, "fan.fan2.rpm").Label == "Fan header 2", "generic fan label names the header, not a guess at the function");
            Expect(mb, "cpu.vcore", "V", 1.112);          // Super I/O Vcore fallback
            Check(Find(mb, "cpu.vsoc") == null && Find(mb, "cpu.vmisc") == null && Find(mb, "cpu.vddio") == null, "Voltage #n sensors are never guessed into vsoc/vmisc/vddio");
            Check(Find(mb, "board.mb.temp") == null && Find(mb, "board.vrm.temp") == null, "without a board profile 'Temperature #2' stays unmapped");
            List<RawSensor> b1 = BoardSensors(650, 887.5, 0, 3020.1);
            SensorMapper.Map(b1, plain);
            List<MappedReading> mb2 = SensorMapper.Map(BoardSensors(0, 887.5, 0, 3020.1), plain);
            Expect(mb2, "fan.fan1.rpm", "rpm", 0);        // once latched, a header that now reads 0 stays visible (a stopped fan is news)
            Check(Find(mb2, "fan.fan3.rpm") == null, "headers that never spun stay hidden");

            List<string> plog = new List<string>();
            List<OverrideRule> prof = SensorMapper.ParseRules(Json.AsArray(Json.Get(Json.Parse(ProfileJson), "sensors")), "test profile", delegate(string l) { plog.Add(l); });
            Check(prof.Count == 5 && plog.Count == 2, "profile rules: 5 valid, 2 skipped with a log line (no name; id outside the table / needing unit conversion)");
            MapConfig withProfile = new MapConfig(); withProfile.ProfileRules = prof;
            List<MappedReading> mp2 = SensorMapper.Map(BoardSensors(0, 887.5, 0, 3020.1), withProfile);
            Expect(mp2, "fan.cpu.rpm", "rpm", 888);
            Expect(mp2, "fan.cpu.duty", "%", 41.2);
            Expect(mp2, "fan.pump.rpm", "rpm", 3020);
            Expect(mp2, "board.mb.temp", "C", 32.0);
            Check(Find(mp2, "board.mb.temp").Label == "Motherboard" && Find(mp2, "board.mb.temp").Group == "board" && Find(mp2, "fan.cpu.rpm").Group == "fans", "profile label and group applied");
            Check(Find(mp2, "fan.fan2.rpm") == null && Find(mp2, "fan.fan7.rpm") == null && Find(mp2, "fan.fan2.duty") == null, "a sensor claimed by the profile is not also reported under its generic id");
            Check(Find(mp2, "fan.fan1.rpm") == null && Find(mp2, "board.vrm.temp") == null && Find(mp2, "board.chipset.temp") == null, "profile does not invent VRM / chipset temperatures");
            Check(Find(mp2, "fan.sys1.rpm") == null, "a profile rule for a different chip (hw_name mismatch) does not apply");

            // user overrides beat the profile
            List<OverrideRule> user = SensorMapper.ParseOverrides("{\"sensors\":[{\"lhm_id\":\"/lpc/nct6701d/0/temperature/Temperature #2\",\"id\":\"board.vrm.temp\",\"label\":\"VRM (override)\"}]}", quiet);
            MapConfig both = new MapConfig(); both.ProfileRules = prof; both.UserRules = user;
            List<MappedReading> mu = SensorMapper.Map(BoardSensors(0, 887.5, 0, 3020.1), both);
            Check(Find(mu, "board.vrm.temp") != null && Find(mu, "board.vrm.temp").Label == "VRM (override)" && Find(mu, "board.mb.temp") == null, "user override claims the sensor before the profile does");

            List<string> ovLog = new List<string>();
            List<OverrideRule> rules = SensorMapper.ParseOverrides("{\"version\":1,\"sensors\":[" +
                "{\"lhm_id\":\"/a\",\"id\":\"board.vrm.temp\"},{\"lhm_id\":\"/b\",\"id\":\"not.in.table\"},{\"lhm_id\":\"/c\",\"id\":\"mem.ram.used\"},{\"lhm_id\":\"/d\",\"id\":\"cpu.core.3.vid\"}]}",
                delegate(string l) { ovLog.Add(l); });
            Check(rules.Count == 2 && ovLog.Count == 2, "overrides: valid ids kept (incl. cpu.core.<n>.vid, board.mb.temp is in the table), ids outside the table / needing unit conversion skipped with a log line");
            Check(SensorMapper.ParseOverrides("{ not json", quiet).Count == 0, "overrides: unparseable file is ignored, not fatal");

            // ================================================================ board profile selection
            string tmp = Path.Combine(Path.GetTempPath(), "cb-bridge-selftest-" + Guid.NewGuid().ToString("N"));
            Directory.CreateDirectory(tmp);
            try
            {
                File.WriteAllText(Path.Combine(tmp, "a-other.json"), "{\"name\":\"other\",\"match\":{\"models\":[\"SOME OTHER BOARD\"]},\"sensors\":[]}");
                File.WriteAllText(Path.Combine(tmp, "b-broken.json"), "{ nope");
                File.WriteAllText(Path.Combine(tmp, "c-test.json"), ProfileJson);
                BoardProfile hit = BoardProfiles.Select(tmp, "ASUSTeK COMPUTER INC.", "rog strix x870-f gaming wifi ", quiet);
                Check(hit != null && hit.Name == "test board" && hit.Rules.Count == 5 && hit.DimmSlots != null && hit.DimmSlots.Length == 4, "board profile chosen by model (case-insensitive, trimmed), broken and non-matching files skipped");
                Check(BoardProfiles.Select(tmp, "ASUSTeK COMPUTER INC.", "ROG STRIX X870E-E GAMING WIFI", quiet) == null, "no profile for a different model");
                Check(BoardProfiles.Select(tmp, "Gigabyte", "ROG STRIX X870-F GAMING WIFI", quiet) == null, "manufacturer must also fit when the profile names one");
                Check(BoardProfiles.Select(Path.Combine(tmp, "missing"), "x", "y", quiet) == null && BoardProfiles.Select(tmp, null, null, quiet) == null, "missing folder / unknown board -> no profile, no exception");
            }
            finally { try { Directory.Delete(tmp, true); } catch (Exception) { } }

            // ================================================================ global invariants over everything mapped above
            Regex idRe = new Regex(@"^(cpu\.(tctl|package_power|usage|vcore|vid|vsoc|vmisc|vddio)|cpu\.ccd\d+\.temp|cpu\.core\.\d+\.(usage|clock|eff_clock|vid)|mem\.dimm\.[A-Z]\d\.temp|mem\.ram\.(used|total)|gpu\.\d+\.(temp|hotspot|power|usage|vram\.used|vram\.total)|board\.(vrm|chipset|mb)\.temp|fan\.[a-z0-9_]+\.(rpm|duty)|drive\.\d+\.temp)$");
            HashSet<string> seen = new HashSet<string>();
            bool allMatch = true, unique = true, finite = true, coresOk = true;
            foreach (MappedReading r in m)
            {
                if (!idRe.IsMatch(r.Id)) { allMatch = false; _emit("  id not in table: " + r.Id); }
                if (!seen.Add(r.Id)) unique = false;
                if (double.IsNaN(r.Value) || double.IsInfinity(r.Value)) finite = false;
                Match cm = Regex.Match(r.Id, @"^cpu\.core\.(\d+)\.");
                if (cm.Success && int.Parse(cm.Groups[1].Value) >= 4) coresOk = false;
            }
            Check(allMatch, "every emitted id matches the CONTRACTS.md sensor id table");
            Check(unique, "ids are unique");
            Check(finite, "no NaN or Infinity in output");
            Check(coresOk, "no cpu.core.<n>.* with n >= number of cores");
            Check(Find(m, "cpu.tctl").Core == -1 && Find(m, "cpu.core.1.clock").Core == 1 && Find(m, "cpu.core.1.usage").Core == 1, "core field only on cpu.core.* readings");
            bool dropVisible = true;
            foreach (RawSensor r in raw) if ((r.Name == "Bus Speed" || r.Name == "CPU Core Max") && r.MappedTo != null) dropVisible = false;
            Check(dropVisible, "unmapped raw sensors keep MappedTo == null");

            _emit(_fail == 0 ? "selftest-map: PASS (" + m.Count + " readings mapped from " + raw.Count + " raw sensors in the main case)" : "selftest-map: FAIL (" + _fail + " check(s) failed)");
            return _fail == 0 ? 0 : 1;
        }
    }
}
