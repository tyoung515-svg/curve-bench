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


        // ---- a fake HWiNFO shared-memory image (same layout the real map has, see HwinfoSource.cs); no HWiNFO needed
        private const int HwSensOff = 48, HwSensSize = 392, HwReadSize = 460;

        private sealed class HwRow
        {
            public int Sensor; public int Type; public string Label; public string Unit; public double Value;
            public HwRow(int sensor, int type, string label, string unit, double value) { Sensor = sensor; Type = type; Label = label; Unit = unit; Value = value; }
        }

        private static void PutStr(byte[] img, int off, string s)
        {
            byte[] b = System.Text.Encoding.ASCII.GetBytes(s);
            Array.Copy(b, 0, img, off, b.Length);
        }

        private static byte[] HwImage(long poll, string[] sensors, List<HwRow> rows)
        {
            int readOff = HwSensOff + HwSensSize * sensors.Length;
            byte[] img = new byte[readOff + HwReadSize * rows.Count + 16];   // a little slack after the last element, like a real page-rounded view
            BitConverter.GetBytes(0x53695748u).CopyTo(img, 0);
            BitConverter.GetBytes(2u).CopyTo(img, 4);
            BitConverter.GetBytes(1u).CopyTo(img, 8);
            BitConverter.GetBytes(poll).CopyTo(img, 12);
            BitConverter.GetBytes((uint)HwSensOff).CopyTo(img, 20);
            BitConverter.GetBytes((uint)HwSensSize).CopyTo(img, 24);
            BitConverter.GetBytes((uint)sensors.Length).CopyTo(img, 28);
            BitConverter.GetBytes((uint)readOff).CopyTo(img, 32);
            BitConverter.GetBytes((uint)HwReadSize).CopyTo(img, 36);
            BitConverter.GetBytes((uint)rows.Count).CopyTo(img, 40);
            for (int i = 0; i < sensors.Length; i++)
            {
                int o = HwSensOff + i * HwSensSize;
                PutStr(img, o + 8, sensors[i]);
                PutStr(img, o + 136, sensors[i]);
            }
            for (int i = 0; i < rows.Count; i++)
            {
                int o = readOff + i * HwReadSize;
                BitConverter.GetBytes((uint)rows[i].Type).CopyTo(img, o);
                BitConverter.GetBytes((uint)rows[i].Sensor).CopyTo(img, o + 4);
                BitConverter.GetBytes((uint)(100 + i)).CopyTo(img, o + 8);
                PutStr(img, o + 12, rows[i].Label);
                PutStr(img, o + 140, rows[i].Label);
                PutStr(img, o + 268, rows[i].Unit);
                BitConverter.GetBytes(rows[i].Value).CopyTo(img, o + 284);
            }
            return img;
        }

        private const string HwCpu = "CPU [#0]: AMD Ryzen 9 9950X";

        /// <summary>The rows a 4-core SMT CPU shows in HWiNFO: VID, per-thread effective clock and usage. effT0/effT1/useT0/useT1 are per core.</summary>
        private static List<HwRow> HwCpuRows(double[] vid, double[] effT0, double[] effT1, double[] useT0, double[] useT1)
        {
            List<HwRow> r = new List<HwRow>();
            if (vid.Length > 0) r.Add(new HwRow(0, 2, "Core 0 VID", "V", 5.0));     // another sensor with a label of the same shape: the CPU's own must win
            for (int c = 0; c < vid.Length; c++) if (!double.IsNaN(vid[c])) r.Add(new HwRow(1, 2, "Core " + c + " VID", "V", vid[c]));
            for (int c = 0; c < effT0.Length; c++)
            {
                if (!double.IsNaN(effT0[c])) r.Add(new HwRow(1, 6, "Core " + c + " T0 Effective Clock", "MHz", effT0[c]));
                if (!double.IsNaN(effT1[c])) r.Add(new HwRow(1, 6, "Core " + c + " T1 Effective Clock", "MHz", effT1[c]));
            }
            for (int c = 0; c < useT0.Length; c++)
            {
                if (!double.IsNaN(useT0[c])) r.Add(new HwRow(1, 7, "Core " + c + " T0 Usage", "%", useT0[c]));
                if (!double.IsNaN(useT1[c])) r.Add(new HwRow(1, 7, "Core " + c + " T1 Usage", "%", useT1[c]));
            }
            return r;
        }

        private static double[] A(params double[] v) { return v; }
        private const double NaNv = double.NaN;

        private static HwinfoTable HwTable(List<HwRow> rows)
        {
            string problem;
            HwinfoTable t = HwinfoTable.Parse(HwImage(HwinfoTable.NowUnix(), new string[] { "System: ASUS", HwCpu }, rows), HwinfoTable.NowUnix(), out problem);
            if (t == null) throw new InvalidOperationException("fake HWiNFO image rejected: " + problem);
            return t;
        }

        private static string Origin(List<MappedReading> l, string id) { MappedReading m = Find(l, id); return m == null ? "(missing)" : (m.Origin ?? "(none)"); }

        /// <summary>A small 4-core CPU the way LHM 0.9.6 lists a Zen 5 part: bogus per-core VIDs, effective clock = average of two threads.</summary>
        private static List<RawSensor> Zen5Lhm(bool withBoardVcore)
        {
            List<RawSensor> l = new List<RawSensor>();
            const string cpu = "/amdcpu/0", name = "AMD Ryzen 9 9950X";
            // 8 logical processors on 4 cores (split:4: core c = LP c and LP c + 4). Core 0: only LP0 busy (one thread). Core 1: both busy. Core 2: idle. Core 3: LP3 40, LP7 10.
            double[] lp = new double[] { 99, 98, 2, 40, 3, 97, 1, 10 };
            for (int i = 0; i < 8; i++) l.Add(S("Cpu", name, cpu, "Load", "CPU Core #" + (i + 1), lp[i]));
            for (int c = 1; c <= 4; c++)
            {
                l.Add(S("Cpu", name, cpu, "Clock", "Core #" + c, 5700));
                l.Add(S("Cpu", name, cpu, "Clock", "Core #" + c + " (Effective)", c == 1 ? 3000 : 1000 + c));   // core 0: the average of 5790 and 216
                l.Add(S("Cpu", name, cpu, "Voltage", "Core #" + c + " VID", 0.22 + 0.03 * c));                     // the bogus 0.22-0.33 V
            }
            if (withBoardVcore) l.Add(S("SuperIO", "Nuvoton NCT6701D", "/lpc/nct6701d/0", "Voltage", "Vcore", 1.112));
            return l;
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
            for (int c = 1; c <= 4; c++)
            {
                raw.Add(S("Cpu", cpuName, cpu, "Clock", "Core #" + c, 5000 + c));
                raw.Add(S("Cpu", cpuName, cpu, "Clock", "Core #" + c + " (Effective)", 1000 + c));
                raw.Add(S("Cpu", cpuName, cpu, "Voltage", "Core #" + c + " VID", 0.30 + 0.01 * c));
                raw.Add(S("Cpu", cpuName, cpu, "Power", "Core #" + c + " (SMU)", 2.0 + 0.5 * c));   // 0.2: cpu.core.<c-1>.power
            }
            raw.Add(S("Cpu", cpuName, cpu, "Clock", "Core #6", 4000));                      // a core the OS does not have: must never be emitted
            raw.Add(S("Cpu", cpuName, cpu, "Voltage", "Core #6 VID", 1.4));                 // same
            raw.Add(S("Cpu", cpuName, cpu, "Power", "Core #6 (SMU)", 9.9));                 // same, for the SMU power
            raw.Add(S("Cpu", cpuName, cpu, "Power", "Core #7 (SMU) Extra", 1.0));           // not the "Core #k (SMU)" name: dropped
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
            raw.Add(S("GpuAmd", "AMD Radeon(TM) Graphics", "/gpu-amd/0", "Clock", "GPU SoC", 1200));        // not core / memory clock
            raw.Add(S("GpuAmd", "AMD Radeon(TM) Graphics", "/gpu-amd/0", "Clock", "GPU Core", 600));
            raw.Add(S("GpuAmd", "AMD Radeon(TM) Graphics", "/gpu-amd/0", "Clock", "GPU Memory", 2800));
            raw.Add(S("GpuAmd", "AMD Radeon(TM) Graphics", "/gpu-amd/0", "Voltage", "GPU SoC", 1.19));      // not vcore
            raw.Add(S("GpuAmd", "AMD Radeon(TM) Graphics", "/gpu-amd/0", "Voltage", "GPU Core", 1.14));     // AMD names its core voltage plainly
            raw.Add(S("GpuNvidia", "NVIDIA GeForce RTX 4070 Ti SUPER", "/gpu-nvidia/0", "Temperature", "GPU Core", 42.0));
            raw.Add(S("GpuNvidia", "NVIDIA GeForce RTX 4070 Ti SUPER", "/gpu-nvidia/0", "Temperature", "GPU Hot Spot", 53.0));
            raw.Add(S("GpuNvidia", "NVIDIA GeForce RTX 4070 Ti SUPER", "/gpu-nvidia/0", "Power", "GPU Package", 31.0));
            raw.Add(S("GpuNvidia", "NVIDIA GeForce RTX 4070 Ti SUPER", "/gpu-nvidia/0", "Load", "GPU Core", 6.0));
            raw.Add(S("GpuNvidia", "NVIDIA GeForce RTX 4070 Ti SUPER", "/gpu-nvidia/0", "SmallData", "GPU Memory Used", 3174.0));
            raw.Add(S("GpuNvidia", "NVIDIA GeForce RTX 4070 Ti SUPER", "/gpu-nvidia/0", "SmallData", "GPU Memory Total", 16384.0));
            raw.Add(S("GpuNvidia", "NVIDIA GeForce RTX 4070 Ti SUPER", "/gpu-nvidia/0", "Temperature", "GPU Memory Junction", 46.0));
            raw.Add(S("GpuNvidia", "NVIDIA GeForce RTX 4070 Ti SUPER", "/gpu-nvidia/0", "Clock", "GPU Core", 2610));
            raw.Add(S("GpuNvidia", "NVIDIA GeForce RTX 4070 Ti SUPER", "/gpu-nvidia/0", "Clock", "GPU Memory", 10501));
            raw.Add(S("GpuNvidia", "NVIDIA GeForce RTX 4070 Ti SUPER", "/gpu-nvidia/0", "Voltage", "GPU Core Voltage", 0.87));
            raw.Add(S("GpuNvidia", "NVIDIA GeForce RTX 4070 Ti SUPER", "/gpu-nvidia/0", "Fan", "GPU Fan 2", 1180.4));
            raw.Add(S("GpuNvidia", "NVIDIA GeForce RTX 4070 Ti SUPER", "/gpu-nvidia/0", "Fan", "GPU Fan 1", 1200));
            raw.Add(S("GpuNvidia", "NVIDIA GeForce RTX 4070 Ti SUPER", "/gpu-nvidia/0", "Control", "GPU Fan 1", 40));  // duty: not in the contract, dropped

            // drives: LHM enumerates nvme/1 before nvme/0 and both have the same model name
            raw.Add(S("Storage", "WD_BLACK SN850X 2000GB", "/nvme/1", "Temperature", "Composite Temperature", 40.0));
            raw.Add(S("Storage", "WD_BLACK SN850X 2000GB", "/nvme/1", "Temperature", "Warning Temperature", 89.0));
            raw.Add(S("Storage", "WD_BLACK SN850X 2000GB", "/nvme/1", "Data", "Data Read", 118356));      // LHM Data = GiB (2^30 bytes)
            raw.Add(S("Storage", "WD_BLACK SN850X 2000GB", "/nvme/1", "Data", "Data Written", 51364));
            raw.Add(S("Storage", "WD_BLACK SN850X 2000GB", "/nvme/1", "Data", "Free Space", 421.74));     // other Data sensors are not the totals
            raw.Add(S("Storage", "WD_BLACK SN850X 2000GB", "/nvme/0", "Temperature", "Composite Temperature", 46.0));
            raw.Add(S("Storage", "WD_BLACK SN850X 2000GB", "/nvme/0", "Data", "Data Read", 47300));
            raw.Add(S("Storage", "WD_BLACK SN850X 2000GB", "/nvme/0", "Data", "Data Written", 17226));
            raw.Add(S("Storage", "Mystery USB Disk", "/atadisk/7", "Data", "Data Read", 5));              // no temperature sensor: no drive index, no totals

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

            // ================================================================ 0.2 detail sensors
            // per-core SMU power: LHM "Core #k (SMU)" -> cpu.core.<k-1>.power, same core cap as the VID
            Expect(m, "cpu.core.0.power", "W", 2.5);
            Expect(m, "cpu.core.3.power", "W", 4.0);
            Check(Find(m, "cpu.core.0.power").Group == "cores" && Find(m, "cpu.core.0.power").Core == 0 && Find(m, "cpu.core.3.power").Core == 3, "cpu.core.<n>.power has group cores and a core field (n = LHM number - 1)");
            Check(Find(m, "cpu.core.5.power") == null && Find(m, "cpu.core.6.power") == null && m.FindAll(delegate(MappedReading r) { return r.Id.EndsWith(".power") && r.Id.StartsWith("cpu.core."); }).Count == 4,
                  "no cpu.core.<n>.power for a core the OS does not have (Core #6), nor for a name that is not exactly 'Core #k (SMU)'");
            Check(Find(m, "cpu.package_power").Value == 61.0, "'Core #k (SMU)' does not disturb cpu.package_power");
            List<MappedReading> mNoTopo = SensorMapper.Map(raw, null);   // no OS table: the cap is the number of per-core clocks (Core #6 exists there)
            Expect(mNoTopo, "cpu.core.5.power", "W", 9.9);
            Check(Find(mNoTopo, "cpu.core.6.power") == null, "without an OS table the per-core power cap is the number of per-core clock sensors");

            // GPU: discrete NVIDIA = gpu.0, the Ryzen iGPU = gpu.1 (ordering unchanged)
            Expect(m, "gpu.0.core_clock", "MHz", 2610);
            Expect(m, "gpu.0.mem_clock", "MHz", 10501);
            Expect(m, "gpu.0.vcore", "V", 0.87);
            Expect(m, "gpu.0.mem_temp", "C", 46.0);
            Expect(m, "gpu.0.fan.1.rpm", "rpm", 1200);
            Expect(m, "gpu.0.fan.2.rpm", "rpm", 1180);     // 1180.4 rounded to whole rpm
            Check(m.FindAll(delegate(MappedReading r) { return r.Id.StartsWith("gpu.0.fan."); }).Count == 2 && Find(m, "gpu.0.fan.1.rpm").Group == "gpu", "GPU fans: 'GPU Fan 1' and 'GPU Fan 2' (type Fan) only, the Control (duty) sensor is not reported");
            Expect(m, "gpu.1.core_clock", "MHz", 600);
            Expect(m, "gpu.1.mem_clock", "MHz", 2800);
            Expect(m, "gpu.1.vcore", "V", 1.14);           // AMD: Voltage "GPU Core" (not "GPU SoC")
            Check(Find(m, "gpu.1.mem_temp") == null && NoneWithPrefix(m, "gpu.1.fan."), "the iGPU has no memory temperature and no fans: simply absent");
            Check(Find(m, "gpu.0.core_clock").Group == "gpu" && Find(m, "gpu.0.vcore").Core == -1, "new gpu ids: group gpu, no core field");

            // an AMD discrete card: one unnumbered "GPU Fan" is fan 1, and Temperature "GPU Memory" is its memory temperature
            List<RawSensor> amdD = new List<RawSensor>();
            const string rx = "AMD Radeon RX 7900 XTX";
            amdD.Add(S("GpuAmd", rx, "/gpu-amd/0", "Temperature", "GPU Core", 50.0));
            amdD.Add(S("GpuAmd", rx, "/gpu-amd/0", "Temperature", "GPU Memory", 62.0));
            amdD.Add(S("GpuAmd", rx, "/gpu-amd/0", "Voltage", "GPU Memory", 1.35));             // memory voltage, not vcore
            amdD.Add(S("GpuAmd", rx, "/gpu-amd/0", "Voltage", "GPU Core", 0.95));
            amdD.Add(S("GpuAmd", rx, "/gpu-amd/0", "Fan", "GPU Fan", 1500));
            amdD.Add(S("GpuAmd", rx, "/gpu-amd/0", "Clock", "GPU Memory", 2500));
            List<MappedReading> mAmd = SensorMapper.Map(amdD, null);
            Expect(mAmd, "gpu.0.mem_temp", "C", 62.0);
            Expect(mAmd, "gpu.0.vcore", "V", 0.95);
            Expect(mAmd, "gpu.0.fan.1.rpm", "rpm", 1500);
            Expect(mAmd, "gpu.0.mem_clock", "MHz", 2500);
            Check(Find(mAmd, "gpu.0.core_clock") == null && Find(mAmd, "gpu.0.fan.2.rpm") == null, "a GPU sensor that does not exist yields no reading (no zero for unknown)");
            Check(Find(mAmd, "gpu.0.vcore").Integrated == false && Find(mAmd, "gpu.0.vcore").Device == rx, "a discrete AMD card is not integrated and carries its own name");

            // drives: lifetime totals, GiB -> bytes, attached to the same drive.<i> as the temperature
            Expect(m, "drive.0.read_total", "bytes", 47300.0 * 1073741824.0);
            Expect(m, "drive.0.write_total", "bytes", 17226.0 * 1073741824.0);
            Expect(m, "drive.1.read_total", "bytes", 118356.0 * 1073741824.0);
            Expect(m, "drive.1.write_total", "bytes", 51364.0 * 1073741824.0);
            Check(Find(m, "drive.0.read_total").Group == "drives" && m.FindAll(delegate(MappedReading r) { return r.Id.StartsWith("drive."); }).Count == 6,
                  "drives: temp + read_total + write_total for each of the 2 drives; 'Free Space' and a device without a temperature sensor add nothing");

            // device and integrated
            const string dgpu = "NVIDIA GeForce RTX 4070 Ti SUPER", igpu = "AMD Radeon(TM) Graphics", ssd = "WD_BLACK SN850X 2000GB";
            Check(Find(m, "cpu.tctl").Device == cpuName && Find(m, "cpu.core.2.clock").Device == cpuName && Find(m, "cpu.core.1.usage").Device == cpuName && Find(m, "cpu.core.0.power").Device == cpuName && Find(m, "cpu.ccd0.temp").Device == cpuName && Find(m, "cpu.package_power").Device == cpuName,
                  "device = the LHM hardware name on cpu.* readings");
            Check(Find(m, "cpu.vid").Device == cpuName, "cpu.vid (derived from the per-core VIDs) carries the CPU name too");
            Check(Find(m, "gpu.0.temp").Device == dgpu && Find(m, "gpu.0.vram.total").Device == dgpu && Find(m, "gpu.0.fan.1.rpm").Device == dgpu && Find(m, "gpu.0.vcore").Device == dgpu, "device = the discrete GPU's name on gpu.0.*");
            Check(Find(m, "gpu.1.usage").Device == igpu && Find(m, "gpu.1.vcore").Device == igpu && Find(m, "gpu.1.core_clock").Device == igpu, "device = the iGPU's name on gpu.1.*");
            Check(Find(m, "drive.0.temp").Device == ssd && Find(m, "drive.0.read_total").Device == ssd && Find(m, "drive.1.write_total").Device == ssd, "device = the drive model on drive.*");
            Check(Find(m, "mem.ram.used").Device == null && Find(m, "mem.dimm.A2.temp").Device == null, "no device on mem.* readings (not in the 0.2 contract)");
            int integratedCount = 0, discreteWithFlag = 0;
            foreach (MappedReading r in m)
            {
                if (r.Id.StartsWith("gpu.1.", StringComparison.Ordinal) && r.Integrated) integratedCount++;
                if (!r.Id.StartsWith("gpu.1.", StringComparison.Ordinal) && r.Integrated) discreteWithFlag++;
            }
            Check(integratedCount == m.FindAll(delegate(MappedReading r) { return r.Id.StartsWith("gpu.1."); }).Count && integratedCount == 4 && discreteWithFlag == 0,
                  "every gpu.1.* reading (the iGPU) has integrated = true, nothing else does (gpu.0.*, cpu.*, drive.*, mem.*)");
            Check(Find(m, "gpu.0.temp").Integrated == false && Find(m, "gpu.0.vram.used").Integrated == false && Find(m, "gpu.1.usage").Integrated == true, "discrete GPU readings do not carry integrated");

            // the wire: device / integrated are in the JSON when set and absent otherwise
            string jDiscrete = Json.Write(Find(m, "gpu.0.core_clock").ToJson());
            string jIgpu = Json.Write(Find(m, "gpu.1.core_clock").ToJson());
            string jCpu = Json.Write(Find(m, "cpu.core.1.power").ToJson());
            string jMem = Json.Write(Find(m, "mem.ram.used").ToJson());
            Check(jDiscrete.Contains("\"device\":\"NVIDIA GeForce RTX 4070 Ti SUPER\"") && !jDiscrete.Contains("integrated"), "JSON: discrete GPU reading has device and no integrated key: " + jDiscrete);
            Check(jIgpu.Contains("\"device\":\"AMD Radeon(TM) Graphics\"") && jIgpu.Contains("\"integrated\":true"), "JSON: iGPU reading has device and \"integrated\":true: " + jIgpu);
            Check(jCpu.Contains("\"device\":\"AMD Ryzen 9 9950X\"") && jCpu.Contains("\"core\":1") && jCpu.Contains("\"unit\":\"W\"") && !jCpu.Contains("integrated"), "JSON: cpu.core.1.power: " + jCpu);
            Check(!jMem.Contains("device") && !jMem.Contains("integrated"), "JSON: a reading without device / integrated has neither key: " + jMem);
            List<RawSensor> quoted = new List<RawSensor>();
            quoted.Add(S("Storage", "Odd \"Name\" \\ 1TB™", "/nvme/0", "Temperature", "Temperature", 30.0));
            string jq = Json.Write(SensorMapper.Map(quoted, null)[0].ToJson());
            Check(Json.Get(Json.Parse(jq), "device") as string == "Odd \"Name\" \\ 1TB™", "JSON: a device name with quotes, a backslash and a non-ASCII character round-trips");

            // overrides / board-profile rules may name the new scalar ids; ids that need a unit conversion stay refused
            Check(SensorMapper.RuleIdAllowed("cpu.core.3.power") && SensorMapper.RuleIdAllowed("gpu.0.core_clock") && SensorMapper.RuleIdAllowed("gpu.1.mem_clock") && SensorMapper.RuleIdAllowed("gpu.0.vcore") && SensorMapper.RuleIdAllowed("gpu.0.mem_temp") && SensorMapper.RuleIdAllowed("gpu.0.fan.2.rpm"),
                  "rule id allow-list accepts cpu.core.<n>.power, gpu.<i>.core_clock / mem_clock / vcore / mem_temp / fan.<k>.rpm");
            Check(!SensorMapper.RuleIdAllowed("drive.0.read_total") && !SensorMapper.RuleIdAllowed("drive.0.write_total") && !SensorMapper.RuleIdAllowed("gpu.0.vram.used") && !SensorMapper.RuleIdAllowed("disk.0.read_rate") && !SensorMapper.RuleIdAllowed("gpu.0.fan.rpm") && !SensorMapper.RuleIdAllowed("gpu.0.core_clocks"),
                  "rule id allow-list refuses the byte totals (they need a unit conversion), disk.<n>.* (benchd's) and malformed ids");
            List<OverrideRule> ruleGpu = SensorMapper.ParseOverrides("{\"sensors\":[{\"lhm_id\":\"/gpu-nvidia/0/clock/4\",\"id\":\"gpu.0.mem_clock\",\"label\":\"VRAM clock\"},{\"lhm_id\":\"/gpu-nvidia/0/fan/1\",\"id\":\"gpu.0.fan.1.rpm\"},{\"lhm_id\":\"/gpu-nvidia/0/temperature/3\",\"id\":\"gpu.0.mem_temp\"}]}", quiet);
            Check(ruleGpu.Count == 3, "overrides: the new gpu ids are accepted");
            List<RawSensor> ovRaw = new List<RawSensor>();
            RawSensor ovClock = S("GpuNvidia", dgpu, "/gpu-nvidia/0", "Clock", "GPU Memory", 9001); ovClock.Id = "/gpu-nvidia/0/clock/4"; ovRaw.Add(ovClock);
            RawSensor ovCore = S("GpuNvidia", dgpu, "/gpu-nvidia/0", "Clock", "GPU Core", 2000); ovCore.Id = "/gpu-nvidia/0/clock/0"; ovRaw.Add(ovCore);
            MapConfig ovCfg = new MapConfig(); ovCfg.UserRules = ruleGpu;
            List<MappedReading> mOv = SensorMapper.Map(ovRaw, ovCfg);
            Check(Find(mOv, "gpu.0.mem_clock") != null && Find(mOv, "gpu.0.mem_clock").Label == "VRAM clock" && Find(mOv, "gpu.0.mem_clock").Device == dgpu && Find(mOv, "gpu.0.mem_clock").Unit == "MHz",
                  "an override-claimed gpu.* reading also carries device and its unit comes from the id");
            Expect(mOv, "gpu.0.core_clock", "MHz", 2000);


            // ================================================================ the measurement fix: usage_min, source, HWiNFO, Zen 5 VID
            // usage_min = the LESS busy thread of the core (the main case above: LP0 10 / LP4 80 -> usage 80, usage_min 10)
            Expect(m, "cpu.core.0.usage_min", "%", 10);
            Expect(m, "cpu.core.1.usage_min", "%", 5);
            Expect(m, "cpu.core.2.usage_min", "%", 25);
            Expect(m, "cpu.core.3.usage_min", "%", 35);
            Check(Find(m, "cpu.core.0.usage_min").Group == "cores" && Find(m, "cpu.core.0.usage_min").Core == 0 && Find(m, "cpu.core.0.usage_min").Device == cpuName, "cpu.core.<n>.usage_min has group cores, a core field and the CPU's device name");
            Check(Find(m, "cpu.core.4.usage_min") == null && Find(mw, "cpu.core.0.usage_min") == null && Find(mn, "cpu.core.0.usage_min") == null, "no usage_min for a core the OS does not have, nor where per-core usage itself cannot be assigned");
            Expect(SensorMapper.Map(noSmt, null), "cpu.core.2.usage_min", "%", 30);   // a core with one thread: usage_min = usage
            Expect(SensorMapper.Map(thr, null), "cpu.core.0.usage_min", "%", 10);     // per-thread sensors: the less busy one
            Check(SensorMapper.RuleIdAllowed("cpu.core.3.usage_min"), "rule id allow-list accepts cpu.core.<n>.usage_min");

            // without HWiNFO the main case still has LHM's VIDs here (0.31-0.34 V, but no cpu.vcore and no family to say they are wrong):
            // only the sensors LHM gave, and every one says so
            Check(Origin(m, "cpu.core.0.vid") == "lhm" && Origin(m, "cpu.vid") == "lhm" && Origin(m, "cpu.core.0.eff_clock") == "lhm" && Origin(m, "cpu.core.3.eff_clock") == "lhm", "LHM-sourced eff_clock / vid / cpu.vid carry source lhm");
            Check(Origin(m, "cpu.core.0.clock") == "(none)" && Origin(m, "cpu.core.0.usage") == "(none)" && Origin(m, "cpu.tctl") == "(none)", "readings whose meaning does not depend on the source carry no source");

            // ---- Zen 5 without HWiNFO: bogus VIDs are omitted, eff_clock stays LHM's
            List<RawSensor> z = Zen5Lhm(true);
            MapConfig zc = new MapConfig(); zc.LogicalToCore = Topology.FromSpec("split:4");
            List<MappedReading> mz = SensorMapper.Map(z, zc);
            Check(Find(mz, "cpu.vcore") != null && NoneWithPrefix(mz, "cpu.vid") && Find(mz, "cpu.core.0.vid") == null && Find(mz, "cpu.core.3.vid") == null,
                  "LHM per-core VID below 0.5 V while cpu.vcore is above 0.9 V: per-core VID and cpu.vid are omitted (not 0, not the bogus value)");
            Expect(mz, "cpu.core.0.eff_clock", "MHz", 3000);
            Check(Origin(mz, "cpu.core.0.eff_clock") == "lhm", "without HWiNFO the effective clock stays LHM's, source lhm");
            Expect(mz, "cpu.core.0.usage", "%", 99);        // LP0 = 99, LP4 = 3
            Expect(mz, "cpu.core.0.usage_min", "%", 3);     // so this core has ONE busy thread: its LHM effective clock is half of the busy thread's
            Expect(mz, "cpu.core.1.usage_min", "%", 97);    // LP1 = 98, LP5 = 97: both threads busy, a fair sample
            MapConfig zf = new MapConfig(); zf.LogicalToCore = Topology.FromSpec("split:4"); zf.CpuFamily = 26;
            List<MappedReading> mzf = SensorMapper.Map(Zen5Lhm(false), zf);
            Check(NoneWithPrefix(mzf, "cpu.vid") && Find(mzf, "cpu.core.0.vid") == null && Find(mzf, "cpu.vcore") == null, "CPU family 1Ah (26): VIDs omitted even when no Vcore is known");
            MapConfig zg = new MapConfig(); zg.LogicalToCore = Topology.FromSpec("split:4"); zg.CpuCodename = "GraniteRidge";
            Check(NoneWithPrefix(SensorMapper.Map(Zen5Lhm(false), zg), "cpu.vid"), "ZenStates codename GraniteRidge: VIDs omitted");
            MapConfig zn = new MapConfig(); zn.LogicalToCore = Topology.FromSpec("split:4");
            List<MappedReading> mzn = SensorMapper.Map(Zen5Lhm(false), zn);   // unknown family, no Vcore: nothing says LHM is wrong, so it is not second-guessed
            Check(Find(mzn, "cpu.core.0.vid") != null && Origin(mzn, "cpu.core.0.vid") == "lhm" && Find(mzn, "cpu.vid") != null, "an unknown CPU with no Vcore sensor keeps LHM's VIDs (source lhm)");
            // a healthy CPU: VIDs near Vcore are kept
            List<RawSensor> ok = Zen5Lhm(true);
            foreach (RawSensor r in ok) if (r.Name != null && r.Name.EndsWith(" VID")) r.Value = 1.2;
            MapConfig okc = new MapConfig(); okc.LogicalToCore = Topology.FromSpec("split:4");
            List<MappedReading> mok = SensorMapper.Map(ok, okc);
            Expect(mok, "cpu.core.2.vid", "V", 1.2);
            Expect(mok, "cpu.vid", "V", 1.2);
            Check(Origin(mok, "cpu.vid") == "lhm", "plausible LHM VIDs (>= 0.5 V) are kept with source lhm");
            // a user override that claims a VID is theirs, whatever the family
            List<OverrideRule> vidRule = SensorMapper.ParseOverrides("{\"sensors\":[{\"lhm_id\":\"/amdcpu/0/voltage/Core #2 VID\",\"id\":\"cpu.core.1.vid\"}]}", quiet);
            MapConfig vr = new MapConfig(); vr.LogicalToCore = Topology.FromSpec("split:4"); vr.UserRules = vidRule; vr.CpuFamily = 26;
            List<MappedReading> mvr = SensorMapper.Map(Zen5Lhm(true), vr);
            Check(Find(mvr, "cpu.core.1.vid") != null && Origin(mvr, "cpu.core.1.vid") == "(none)" && Find(mvr, "cpu.core.0.vid") == null, "an override-claimed VID is kept as the user asked (no source tag), the rest stay omitted on Zen 5");

            // ---- the HWiNFO map parser, on a hand-built image of the real layout
            long now = HwinfoTable.NowUnix();
            List<HwRow> rows = HwCpuRows(A(1.285, 1.28, 1.275, 1.29), A(5790, 400, 300, 5000), A(216, 5650, 250, NaNv), A(95, 3, 4, 70), A(2, 96, 5, NaNv));
            string[] sens = new string[] { "System: ASUS", HwCpu };
            string prob;
            HwinfoTable ht = HwinfoTable.Parse(HwImage(now, sens, rows), now, out prob);
            double hv, he, hu;
            Check(ht != null && prob == null && ht.Sensors.Count == 2 && ht.Sensors[1] == HwCpu && ht.Readings.Count == rows.Count && ht.Version == 2 && ht.Revision == 1, "HWiNFO map: header, sensors and every reading parse from the real layout");
            Check(ht != null && ht.CoreVid(0, out hv) && Math.Abs(hv - 1.285) < 1e-9 && ht.CoreVid(3, out hv) && Math.Abs(hv - 1.29) < 1e-9, "HWiNFO map: Core N VID (the CPU sensor's reading wins over another sensor's 'Core 0 VID')");
            Check(ht != null && ht.ThreadEffClock(0, 0, out he) && he == 5790 && ht.ThreadEffClock(0, 1, out he) && he == 216 && !ht.ThreadEffClock(3, 1, out he) && ht.ThreadUsage(1, 1, out hu) && hu == 96, "HWiNFO map: per-thread effective clock and usage, a missing thread is absent");
            Check(ht != null && !ht.CoreVid(9, out hv) && !ht.ThreadEffClock(9, 0, out he), "HWiNFO map: a core it does not list is absent");
            string p2;
            Check(HwinfoTable.Parse(HwImage(now - 120, sens, rows), now, out p2) == null && p2 != null && p2.IndexOf("stale", StringComparison.Ordinal) >= 0, "HWiNFO map: a poll time older than 30 s is stale -> not used");
            Check(HwinfoTable.Parse(HwImage(now - 5, sens, rows), now, out p2) != null, "HWiNFO map: 5 s old is fine");
            byte[] closed = HwImage(now, sens, rows); BitConverter.GetBytes(0xDEADDEADu).CopyTo(closed, 0);
            Check(HwinfoTable.Parse(closed, now, out p2) == null && p2 != null, "HWiNFO map: wrong signature (closed by HWiNFO) -> not used");
            byte[] cut = HwImage(now, sens, rows); Array.Resize(ref cut, 300);
            Check(HwinfoTable.Parse(cut, now, out p2) == null && HwinfoTable.Parse(new byte[10], now, out p2) == null && HwinfoTable.Parse(null, now, out p2) == null, "HWiNFO map: a truncated or empty image -> not used, no exception");
            byte[] weird = HwImage(now, sens, rows); BitConverter.GetBytes(10u).CopyTo(weird, 36);
            Check(HwinfoTable.Parse(weird, now, out p2) == null, "HWiNFO map: an element size too small for the fields we read -> not used");
            // ---- the `status` command's view of the same map: header only, ok / stale / (off is "no mapping", decided by the caller)
            {
                byte[] img = HwImage(now, sens, rows);
                byte[] head = new byte[44]; Array.Copy(img, head, 44);
                HwinfoStatus st = HwinfoTable.Classify(head, now);
                Check(st.State == "ok" && st.Reason == null && st.PollAgeSeconds == 0, "status: a live map (polled now) is ok, no reason, age 0");
                Check(HwinfoTable.Classify(head, now + 5).State == "ok" && HwinfoTable.Classify(head, now + 5).PollAgeSeconds == 5, "status: polled 5 s ago is ok and says so");
                Check(HwinfoTable.Classify(head, now + HwinfoTable.MaxAgeSeconds).State == "ok" && HwinfoTable.Classify(head, now + HwinfoTable.MaxAgeSeconds + 1).State == "stale", "status: the limit is 30 s (30 ok, 31 stale), the same as Parse");
                HwinfoStatus old = HwinfoTable.Classify(head, now + 3600);
                Check(old.State == "stale" && old.PollAgeSeconds == 3600 && old.Reason != null && old.Reason.IndexOf("3600", StringComparison.Ordinal) >= 0, "status: a poll one hour old is stale, with its age and a reason");
                byte[] deadHead = (byte[])head.Clone(); BitConverter.GetBytes(HwinfoTable.DeadSignature).CopyTo(deadHead, 0);
                HwinfoStatus dead = HwinfoTable.Classify(deadHead, now);
                Check(dead.State == "stale" && dead.Reason != null && dead.Reason.IndexOf("inactive", StringComparison.Ordinal) >= 0, "status: the DEAD signature is a mapping HWiNFO marked inactive -> stale");
                byte[] oddHead = (byte[])head.Clone(); BitConverter.GetBytes(0x12345678u).CopyTo(oddHead, 0);
                Check(HwinfoTable.Classify(oddHead, now).State == "stale", "status: another signature -> stale, not ok");
                byte[] sizeHead = (byte[])head.Clone(); BitConverter.GetBytes(10u).CopyTo(sizeHead, 36);
                Check(HwinfoTable.Classify(sizeHead, now).State == "stale", "status: element sizes the parser would reject are stale too (lamp and parser agree)");
                Check(HwinfoTable.Classify(null, now).State == "stale" && HwinfoTable.Classify(new byte[10], now).State == "stale", "status: a null or tiny header -> stale, no exception");
                HwinfoStatus future = HwinfoTable.Classify(head, now - 100);
                Check(future.State == "ok" && future.PollAgeSeconds == 0, "status: a poll time in the future (clock skew) is not an error and never a negative age");
                // Parse and Classify agree on every age around the limit
                bool agree = true;
                foreach (int a in new int[] { 0, 1, 29, 30, 31, 600 })
                {
                    string pp;
                    bool parseOk = HwinfoTable.Parse(img, now + a, out pp) != null;
                    if (parseOk != (HwinfoTable.Classify(head, now + a).State == "ok")) agree = false;
                }
                Check(agree, "status: Classify and Parse agree (ok / not ok) at every age around the 30 s limit");

                // the JSON the bridge sends
                string jOk = Json.Write(HwinfoShm.BuildReport(st, null, true));
                Check(jOk == "{\"state\":\"ok\",\"poll_age_s\":0,\"running\":null,\"was_ok\":true,\"reason\":null}", "status JSON: ok has poll_age_s, running null (not looked up), was_ok true, reason null: " + jOk);
                HwinfoStatus none = new HwinfoStatus(); none.Reason = "there is no HWiNFO shared memory";
                string jOff = Json.Write(HwinfoShm.BuildReport(none, true, true));
                Check(jOff.Contains("\"state\":\"off\"") && jOff.Contains("\"poll_age_s\":null") && jOff.Contains("\"running\":true") && jOff.Contains("\"was_ok\":true") && jOff.Contains("\"reason\":\"there is no"), "status JSON: off + HWiNFO running + was seen sharing (stopped sharing): " + jOff);
                Check(Json.Write(HwinfoShm.BuildReport(none, null, false)).Contains("\"running\":null"), "status JSON: a process lookup that failed is null, not false");
                Check(Json.Write(HwinfoShm.DisabledReport()).Contains("--no-hwinfo") && Json.Write(HwinfoShm.DisabledReport()).Contains("\"state\":\"off\""), "status JSON: --no-hwinfo says off and why");
                // the Peek on this machine never throws whatever HWiNFO is doing (read only; the state itself depends on the machine)
                HwinfoShm shm = new HwinfoShm();
                try { HwinfoStatus live = shm.Peek(); Check(live != null && (live.State == "ok" || live.State == "stale" || live.State == "off"), "status: Peek() on this machine answers ok, stale or off without throwing (" + live.State + ")"); }
                finally { shm.Dispose(); }
            }
            Check(RealBackend.FamilyFromIdentifier("AMD64 Family 26 Model 68 Stepping 0, AuthenticAMD") == 26 && RealBackend.FamilyFromIdentifier("Intel64 Family 6 Model 183 Stepping 1, GenuineIntel") == 6 && RealBackend.FamilyFromIdentifier("") == 0 && RealBackend.FamilyFromIdentifier(null) == 0 && RealBackend.FamilyFromIdentifier("x86") == 0, "PROCESSOR_IDENTIFIER -> CPU family (26 = Zen 5)");

            // ---- Zen 5 with HWiNFO: VID from HWiNFO, effective clock of the busier thread
            // core 0: T0 busy (95 %, 5790 MHz) / T1 idle (2 %, 216 MHz)  -> 5790       (LHM said 3000, the average)
            // core 1: T0 idle (3 %, 400 MHz) / T1 busy (96 %, 5650 MHz)  -> 5650       (the busier thread is T1)
            // core 2: both nearly idle (4 / 5 %)                          -> T1's 250   (busier by 1 point)
            // core 3: only T0 listed (70 %, 5000 MHz)                     -> 5000
            MapConfig hc = new MapConfig(); hc.LogicalToCore = Topology.FromSpec("split:4"); hc.Hwinfo = ht;
            List<MappedReading> mh = SensorMapper.Map(Zen5Lhm(true), hc);
            Expect(mh, "cpu.core.0.eff_clock", "MHz", 5790);
            Expect(mh, "cpu.core.1.eff_clock", "MHz", 5650);
            Expect(mh, "cpu.core.2.eff_clock", "MHz", 250);
            Expect(mh, "cpu.core.3.eff_clock", "MHz", 5000);
            Check(Origin(mh, "cpu.core.0.eff_clock") == "hwinfo" && Origin(mh, "cpu.core.3.eff_clock") == "hwinfo" && Find(mh, "cpu.core.0.eff_clock").Core == 0 && Find(mh, "cpu.core.0.eff_clock").Group == "cores" && Find(mh, "cpu.core.0.eff_clock").Device == cpuName,
                  "HWiNFO effective clock: source hwinfo, group cores, core field, CPU device name");
            Expect(mh, "cpu.core.0.vid", "V", 1.285);
            Expect(mh, "cpu.core.2.vid", "V", 1.275);
            Expect(mh, "cpu.vid", "V", 1.29);               // the highest of the per-core VIDs
            Check(Origin(mh, "cpu.core.0.vid") == "hwinfo" && Origin(mh, "cpu.vid") == "hwinfo" && Find(mh, "cpu.core.0.vid").Group == "cores" && Find(mh, "cpu.core.0.vid").Core == 0 && Find(mh, "cpu.vid").Core == -1, "HWiNFO VID: source hwinfo on every per-core VID and on cpu.vid");
            Expect(mh, "cpu.core.0.usage_min", "%", 3);     // usage_min is still LHM's (the less busy thread); HWiNFO only supplies clock and VID
            Check(Find(mh, "cpu.vcore") != null && Origin(mh, "cpu.vcore") == "(none)", "cpu.vcore is untouched by HWiNFO");
            int effCount = 0, vidCount2 = 0; foreach (MappedReading r in mh) { if (r.Id.EndsWith(".eff_clock")) effCount++; if (r.Id.EndsWith(".vid") && r.Id != "cpu.vid") vidCount2++; }
            Check(effCount == 4 && vidCount2 == 4, "one eff_clock and one VID per core, no duplicates");
            string jh = Json.Write(Find(mh, "cpu.core.0.eff_clock").ToJson());
            Check(jh.Contains("\"source\":\"hwinfo\"") && jh.Contains("\"core\":0"), "JSON: \"source\":\"hwinfo\" on the reading: " + jh);
            string jl = Json.Write(Find(mz, "cpu.core.0.eff_clock").ToJson());
            Check(jl.Contains("\"source\":\"lhm\"") && !Json.Write(Find(mz, "cpu.core.0.clock").ToJson()).Contains("source"), "JSON: \"source\":\"lhm\" on an LHM effective clock, no key on the plain clock: " + jl);

            // HWiNFO usage missing for a core: the busier thread comes from LHM's per-thread loads instead (core 2: LP2 = 2, LP6 = 1 -> T0)
            List<HwRow> noUse = HwCpuRows(A(1.285, 1.28, 1.275, 1.29), A(5790, 400, 300, 5000), A(216, 5650, 250, NaNv), new double[0], new double[0]);
            MapConfig hn = new MapConfig(); hn.LogicalToCore = Topology.FromSpec("split:4"); hn.Hwinfo = HwTable(noUse);
            List<MappedReading> mhn = SensorMapper.Map(Zen5Lhm(true), hn);
            Expect(mhn, "cpu.core.0.eff_clock", "MHz", 5790);   // LP0 = 99 > LP4 = 3 -> T0
            Expect(mhn, "cpu.core.1.eff_clock", "MHz", 400);    // LP1 = 98 > LP5 = 97 -> T0 (a real tie-ish: the LHM loads decide)
            Expect(mhn, "cpu.core.2.eff_clock", "MHz", 300);    // LP2 = 2 > LP6 = 1 -> T0
            // no usage anywhere (no LHM loads either): the higher of the two clocks
            List<RawSensor> noLoads = Zen5Lhm(true); noLoads.RemoveAll(delegate(RawSensor r) { return r.Type == "Load"; });
            Expect(SensorMapper.Map(noLoads, hn), "cpu.core.0.eff_clock", "MHz", 5790);
            Expect(SensorMapper.Map(noLoads, hn), "cpu.core.1.eff_clock", "MHz", 5650);

            // a core HWiNFO has no effective clock for falls back to LHM's, with source lhm; cores it does not know get no VID from it
            List<HwRow> partial = HwCpuRows(A(1.285, 1.28), A(5790), A(216), A(95), A(2));
            MapConfig hp = new MapConfig(); hp.LogicalToCore = Topology.FromSpec("split:4"); hp.Hwinfo = HwTable(partial);
            List<MappedReading> mhp = SensorMapper.Map(Zen5Lhm(true), hp);
            Expect(mhp, "cpu.core.0.eff_clock", "MHz", 5790);
            Check(Origin(mhp, "cpu.core.0.eff_clock") == "hwinfo" && Origin(mhp, "cpu.core.1.eff_clock") == "lhm" && Origin(mhp, "cpu.core.3.eff_clock") == "lhm", "cores missing from HWiNFO fall back to LHM's effective clock, each tagged with its own source");
            Check(Find(mhp, "cpu.core.0.vid") != null && Find(mhp, "cpu.core.1.vid") != null && Find(mhp, "cpu.core.2.vid") == null && Find(mhp, "cpu.core.3.vid") == null, "per-core VID only for the cores HWiNFO lists (never the bogus LHM value for the others)");

            // HWiNFO there but with no VID rows: LHM rule applies (omitted on Zen 5); eff clock still from HWiNFO
            List<HwRow> noVid = HwCpuRows(new double[0], A(5790, 400, 300, 5000), A(216, 5650, 250, NaNv), A(95, 3, 4, 70), A(2, 96, 5, NaNv));
            MapConfig hv0 = new MapConfig(); hv0.LogicalToCore = Topology.FromSpec("split:4"); hv0.Hwinfo = HwTable(noVid);
            List<MappedReading> mv0 = SensorMapper.Map(Zen5Lhm(true), hv0);
            Check(NoneWithPrefix(mv0, "cpu.vid") && Find(mv0, "cpu.core.0.vid") == null && Origin(mv0, "cpu.core.0.eff_clock") == "hwinfo", "HWiNFO without VID rows: VIDs stay omitted on Zen 5, the effective clock still comes from HWiNFO");
            // a VID of 0 or a wrong unit/type in the map is not a VID
            List<HwRow> badVid = new List<HwRow>();
            badVid.Add(new HwRow(1, 2, "Core 0 VID", "V", 0.0));
            badVid.Add(new HwRow(1, 1, "Core 1 VID", "V", 1.2));    // a temperature row with that label
            badVid.Add(new HwRow(1, 2, "Core 2 VID", "mV", 1275));
            MapConfig hb = new MapConfig(); hb.LogicalToCore = Topology.FromSpec("split:4"); hb.Hwinfo = HwTable(badVid);
            Check(NoneWithPrefix(SensorMapper.Map(Zen5Lhm(true), hb), "cpu.vid"), "HWiNFO VID rows of 0, of another type or in another unit are not used as VIDs");

            // no HWiNFO / stale map = Hwinfo null: identical to the LHM-only result
            MapConfig hnone = new MapConfig(); hnone.LogicalToCore = Topology.FromSpec("split:4"); hnone.Hwinfo = null;
            List<MappedReading> mnone = SensorMapper.Map(Zen5Lhm(true), hnone);
            Check(mnone.Count == mz.Count && Origin(mnone, "cpu.core.0.eff_clock") == "lhm", "no HWiNFO map -> exactly the LHM-only readings");

            // a user override that claims an effective clock beats HWiNFO
            List<OverrideRule> effRule = SensorMapper.ParseOverrides("{\"sensors\":[{\"lhm_id\":\"/amdcpu/0/clock/Core #1 (Effective)\",\"id\":\"cpu.core.0.eff_clock\"}]}", quiet);
            MapConfig hr = new MapConfig(); hr.LogicalToCore = Topology.FromSpec("split:4"); hr.Hwinfo = ht; hr.UserRules = effRule;
            List<MappedReading> mhr = SensorMapper.Map(Zen5Lhm(true), hr);
            Expect(mhr, "cpu.core.0.eff_clock", "MHz", 3000);
            Check(Origin(mhr, "cpu.core.0.eff_clock") == "(none)" && Origin(mhr, "cpu.core.1.eff_clock") == "hwinfo", "an override-claimed effective clock is the user's (no source tag); other cores still use HWiNFO");

            // no per-core usage topology at all: eff clock still comes from HWiNFO's own usage (never guessed), and HWiNFO works without OS table
            MapConfig ht0 = new MapConfig(); ht0.Hwinfo = ht;
            List<MappedReading> mt0 = SensorMapper.Map(Zen5Lhm(true), ht0);
            Expect(mt0, "cpu.core.1.eff_clock", "MHz", 5650);
            Check(Find(mt0, "cpu.core.0.usage") == null && Find(mt0, "cpu.core.0.usage_min") == null, "without an OS table there is still no per-core usage / usage_min (no guess)");

            // a non-SMT CPU in HWiNFO: only T0 rows
            List<HwRow> flat = new List<HwRow>();
            flat.Add(new HwRow(1, 6, "Core 0 T0 Effective Clock", "MHz", 4321));
            flat.Add(new HwRow(1, 2, "Core 0 VID", "V", 1.1));
            List<RawSensor> one = new List<RawSensor>();
            one.Add(S("Cpu", cpuName, cpu, "Clock", "Core #1", 4400)); one.Add(S("Cpu", cpuName, cpu, "Clock", "Core #1 (Effective)", 4000)); one.Add(S("Cpu", cpuName, cpu, "Load", "CPU Core #1", 50));
            MapConfig hf = new MapConfig(); hf.Hwinfo = HwTable(flat);
            List<MappedReading> mf = SensorMapper.Map(one, hf);
            Expect(mf, "cpu.core.0.eff_clock", "MHz", 4321); Expect(mf, "cpu.core.0.usage_min", "%", 50); Expect(mf, "cpu.core.0.vid", "V", 1.1);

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
            List<RawSensor> bWithCpu = BoardSensors(0, 887.5, 0, 3020.1);
            bWithCpu.Add(S("Cpu", cpuName, cpu, "Temperature", "Core (Tctl/Tdie)", 50.0));
            MappedReading vcWithCpu = Find(SensorMapper.Map(bWithCpu, new MapConfig()), "cpu.vcore");
            Check(Find(mb, "cpu.vcore").Device == null && vcWithCpu != null && vcWithCpu.Device == cpuName && Find(mb, "fan.fan2.rpm").Device == null,
                  "device on a cpu.* reading that LHM takes from the Super I/O (cpu.vcore fallback) is the CPU's name, or absent when there is no CPU; fans have no device");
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
            Regex idRe = new Regex(@"^(cpu\.(tctl|package_power|usage|vcore|vid|vsoc|vmisc|vddio)|cpu\.ccd\d+\.temp|cpu\.core\.\d+\.(usage|usage_min|clock|eff_clock|vid|power)|mem\.dimm\.[A-Z]\d\.temp|mem\.ram\.(used|total)|gpu\.\d+\.(temp|hotspot|power|usage|vram\.used|vram\.total|core_clock|mem_clock|vcore|mem_temp)|gpu\.\d+\.fan\.\d+\.rpm|board\.(vrm|chipset|mb)\.temp|fan\.[a-z0-9_]+\.(rpm|duty)|drive\.\d+\.(temp|read_total|write_total))$");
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
            bool unitsOk = true, deviceOk = true, noDisk = true;
            foreach (MappedReading r in m)
            {
                string want = Regex.IsMatch(r.Id, @"\.rpm$") ? "rpm"
                    : Regex.IsMatch(r.Id, @"(\.temp|\.mem_temp|\.hotspot)$|^cpu\.tctl$") ? "C"
                    : Regex.IsMatch(r.Id, @"\.power$|^cpu\.package_power$") ? "W"
                    : Regex.IsMatch(r.Id, @"\.(usage|usage_min|duty)$") ? "%"
                    : Regex.IsMatch(r.Id, @"clock$") ? "MHz"
                    : Regex.IsMatch(r.Id, @"\.(vid|vcore|vdd|vddq|vpp)$|^cpu\.v") ? "V"
                    : Regex.IsMatch(r.Id, @"^mem\.timing\.") ? "clk"
                    : Regex.IsMatch(r.Id, @"\.pmic_(hot|ov|uv)$") ? "flag"
                    : Regex.IsMatch(r.Id, @"^mem\.bw\.") ? "GB/s"
                    : Regex.IsMatch(r.Id, @"^mem\.(mclk|uclk|fclk)$") ? "MHz"
                    : Regex.IsMatch(r.Id, @"^mem\.ram\.|\.vram\.|_total$") ? "bytes" : null;
                if (want != r.Unit) { unitsOk = false; _emit("  unit mismatch: " + r.Id + " is " + r.Unit + ", table says " + want); }
                bool namedKind = r.Id.StartsWith("cpu.", StringComparison.Ordinal) || r.Id.StartsWith("gpu.", StringComparison.Ordinal) || r.Id.StartsWith("drive.", StringComparison.Ordinal);
                if (namedKind != !string.IsNullOrEmpty(r.Device)) { deviceOk = false; _emit("  device wrong on: " + r.Id + " (" + r.Device + ")"); }
                if (r.Integrated && !r.Id.StartsWith("gpu.", StringComparison.Ordinal)) deviceOk = false;
                if (r.Id.StartsWith("disk.", StringComparison.Ordinal)) noDisk = false;
            }
            Check(unitsOk, "every emitted unit follows the CONTRACTS.md id table (incl. W, MHz, V, C, rpm and bytes of the 0.2 ids)");
            Check(deviceOk, "device is set on exactly the cpu.* / gpu.* / drive.* readings; integrated only ever on gpu.*");
            Check(noDisk, "no disk.<n>.* readings: those are benchd's (Windows counters)");
            Check(coresOk, "no cpu.core.<n>.* with n >= number of cores");
            Check(Find(m, "cpu.tctl").Core == -1 && Find(m, "cpu.core.1.clock").Core == 1 && Find(m, "cpu.core.1.usage").Core == 1, "core field only on cpu.core.* readings");
            bool dropVisible = true;
            foreach (RawSensor r in raw) if ((r.Name == "Bus Speed" || r.Name == "CPU Core Max") && r.MappedTo != null) dropVisible = false;
            Check(dropVisible, "unmapped raw sensors keep MappedTo == null");

            // ---- Memory tab: HWiNFO's memory readings, labels exactly as HWiNFO 8.x shows them on the owner's 9950X / X870-F (layout of 2026-11-30)
            {
                string[] memSens = new string[] { "CPU [#0]: AMD Ryzen 9 9950X: Enhanced", "Memory Timings", "ASUS ROG STRIX X870-F GAMING WIFI (Nuvoton NCT6701D)",
                    "DDR5 DIMM [#1]: Kingston KF556C40-32 (P0 CHANNEL A/DIMM 1)", "DDR5 DIMM [#3]: Kingston KF556C40-32 (P0 CHANNEL B/DIMM 1)" };
                List<HwRow> mr = new List<HwRow>();
                mr.Add(new HwRow(1, 6, "Memory Clock", "MHz", 2800.2));
                mr.Add(new HwRow(1, 8, "Memory Clock Ratio", "x", 28));
                mr.Add(new HwRow(1, 8, "Tcas", "T", 40)); mr.Add(new HwRow(1, 8, "Trcd", "T", 40)); mr.Add(new HwRow(1, 8, "Trp", "T", 40));
                mr.Add(new HwRow(1, 8, "Tras", "T", 80)); mr.Add(new HwRow(1, 8, "Trc", "T", 135)); mr.Add(new HwRow(1, 8, "Trfc", "T", 824));
                mr.Add(new HwRow(1, 8, "Command Rate", "T", 1));
                mr.Add(new HwRow(0, 2, "CPU VDDCR_SOC Voltage (SVI3 TFN)", "V", 1.19));
                mr.Add(new HwRow(0, 2, "CPU VDD_MISC Voltage (SVI3 TFN)", "V", 1.1));
                mr.Add(new HwRow(0, 6, "Infinity Fabric Clock (FCLK)", "MHz", 2000.0));
                mr.Add(new HwRow(0, 6, "Memory Controller Clock (UCLK)", "MHz", 2800.0));
                mr.Add(new HwRow(0, 8, "DRAM Read Bandwidth", "GB/s", 1.95));
                mr.Add(new HwRow(0, 8, "DRAM Write Bandwidth", "GB/s", 0.38));
                mr.Add(new HwRow(2, 2, "VMISC", "V", 1.104));
                mr.Add(new HwRow(2, 2, "CPU VDDIO / MC", "V", 1.264));
                for (int d = 0; d < 2; d++)
                {
                    int si = 3 + d;
                    mr.Add(new HwRow(si, 1, "SPD Hub Temperature", "C", 38.5 + d));
                    mr.Add(new HwRow(si, 2, "VDD (SWA) Voltage", "V", 1.26));
                    mr.Add(new HwRow(si, 2, "VDDQ (SWB) Voltage", "V", 1.255));
                    mr.Add(new HwRow(si, 2, "VPP (SWC) Voltage", "V", 1.82));
                    mr.Add(new HwRow(si, 2, "1.8V VOUT Voltage", "V", 1.8));
                    mr.Add(new HwRow(si, 5, "Total Power", "W", 1.9));
                    mr.Add(new HwRow(si, 8, "PMIC High Temperature", "Yes/No", 0));
                    mr.Add(new HwRow(si, 8, "PMIC Over Voltage", "Yes/No", d == 1 ? 1 : 0));
                    mr.Add(new HwRow(si, 8, "PMIC Under Voltage", "Yes/No", 0));
                }
                string memProb;
                long mnow = HwinfoTable.NowUnix();
                HwinfoTable mt = HwinfoTable.Parse(HwImage(mnow, memSens, mr), mnow, out memProb);
                Check(mt != null, "Memory tab: the HWiNFO image with memory sensors parses" + (memProb == null ? "" : " (" + memProb + ")"));
                MapConfig mc2 = new MapConfig(); mc2.LogicalToCore = Topology.FromSpec("split:4"); mc2.Hwinfo = mt;
                List<RawSensor> lhm = Zen5Lhm(true);
                lhm.RemoveAll(delegate(RawSensor x) { return x.HwKind == "Memory" && x.Type == "Temperature"; });   // LHM reads no DIMM temperature here
                List<MappedReading> mm = SensorMapper.Map(lhm, mc2);
                Expect(mm, "mem.mclk", "MHz", 2800.2);
                Expect(mm, "mem.uclk", "MHz", 2800); Expect(mm, "mem.fclk", "MHz", 2000);
                Expect(mm, "mem.timing.cl", "clk", 40); Expect(mm, "mem.timing.trcd", "clk", 40); Expect(mm, "mem.timing.trp", "clk", 40);
                Expect(mm, "mem.timing.tras", "clk", 80); Expect(mm, "mem.timing.trc", "clk", 135); Expect(mm, "mem.timing.trfc", "clk", 824);
                Expect(mm, "mem.timing.cr", "clk", 1);
                Expect(mm, "cpu.vsoc", "V", 1.19); Expect(mm, "cpu.vmisc", "V", 1.1); Expect(mm, "cpu.vddio", "V", 1.264);
                Check(Origin(mm, "cpu.vsoc") == "hwinfo" && Find(mm, "cpu.vsoc").Group == "volt", "cpu.vsoc from HWiNFO: group volt, source hwinfo (the board's VMISC is not used for cpu.vmisc)");
                Expect(mm, "mem.bw.read", "GB/s", 1.95); Expect(mm, "mem.bw.write", "GB/s", 0.38);
                Expect(mm, "mem.dimm.A2.vdd", "V", 1.26); Expect(mm, "mem.dimm.A2.vddq", "V", 1.255); Expect(mm, "mem.dimm.A2.vpp", "V", 1.82);
                Expect(mm, "mem.dimm.B2.vdd", "V", 1.26); Expect(mm, "mem.dimm.B2.power", "W", 1.9);
                Expect(mm, "mem.dimm.A2.temp", "C", 38.5); Expect(mm, "mem.dimm.B2.temp", "C", 39.5);
                Expect(mm, "mem.dimm.A2.pmic_hot", "flag", 0); Expect(mm, "mem.dimm.B2.pmic_ov", "flag", 1); Expect(mm, "mem.dimm.B2.pmic_uv", "flag", 0);
                Check(Find(mm, "mem.timing.trefi") == null && Find(mm, "mem.dimm.A2.vin") == null && NoneWithPrefix(mm, "mem.dimm.A1") && NoneWithPrefix(mm, "mem.dimm.B1"),
                    "Memory tab: nothing HWiNFO does not show (tREFI, subtimings) is made up; [#1]/[#3] are slots A2/B2, A1/B1 stay empty");
                // with LHM's own DIMM temperature, LHM's reading stays (first match wins)
                MapConfig mc3 = new MapConfig(); mc3.LogicalToCore = Topology.FromSpec("split:4"); mc3.Hwinfo = mt;
                List<RawSensor> l3 = Zen5Lhm(true);
                l3.Add(S("Memory", "Kingston - KF556C40-32 (#1)", "/memory/dimm/1", "Temperature", "DIMM #1", 41.25));
                List<MappedReading> m3 = SensorMapper.Map(l3, mc3);
                Expect(m3, "mem.dimm.A2.temp", "C", 41.25);
                Check(Origin(m3, "mem.dimm.A2.temp") != "hwinfo" && Origin(m3, "mem.dimm.B2.temp") == "hwinfo", "Memory tab: an LHM DIMM temperature wins over HWiNFO's SPD hub reading; HWiNFO fills the slot LHM lacks");
                // no HWiNFO: none of the memory ids
                List<MappedReading> m4 = SensorMapper.Map(Zen5Lhm(true), null);
                Check(NoneWithPrefix(m4, "mem.timing.") && NoneWithPrefix(m4, "mem.bw.") && Find(m4, "mem.mclk") == null && Find(m4, "mem.dimm.A2.vdd") == null,
                    "Memory tab: without HWiNFO there are no timing, clock, bandwidth or PMIC readings (never a 0)");
            }

            _emit(_fail == 0 ? "selftest-map: PASS (" + m.Count + " readings mapped from " + raw.Count + " raw sensors in the main case)" : "selftest-map: FAIL (" + _fail + " check(s) failed)");
            return _fail == 0 ? 0 : 1;
        }
    }
}
