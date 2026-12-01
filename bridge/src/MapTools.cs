// Hardware-free helper commands used by test.ps1 and by people calibrating the sensor map.
//   --map-dump <file>   run a saved "--dump-sensors" file (UTF-8, one JSON object per line) through the mapper
//   --show-topology     print the OS's logical-processor -> physical-core table (a plain OS query)
using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;

namespace CurveBench.Bridge
{
    internal static class MapTools
    {
        public static int ShowTopology(Action<string> emit)
        {
            Program.Quiet = true; // result on stdout only
            int[] map = Topology.Read(Program.Log);
            if (map == null) return 1;
            emit(Topology.Describe(map));
            return 0;
        }

        public static List<RawSensor> LoadDump(string path)
        {
            List<RawSensor> raws = new List<RawSensor>();
            foreach (string line in File.ReadAllLines(path, new System.Text.UTF8Encoding(false)))
            {
                string t = line.Trim((char)0xFEFF, ' ', '\t', '\r');
                if (t.Length == 0) continue;
                object j = Json.Parse(t);
                object v = Json.Get(j, "value");
                if (v == null) continue;
                RawSensor r = new RawSensor();
                r.HwKind = Json.Get(j, "hw_kind") as string;
                r.HwName = Json.Get(j, "hw_name") as string;
                r.HwId = Json.Get(j, "hw_id") as string;
                r.Name = Json.Get(j, "name") as string;
                r.Type = Json.Get(j, "type") as string;
                r.Id = Json.Get(j, "id") as string;
                object idx = Json.Get(j, "index");
                r.Index = idx == null ? 0 : Convert.ToInt32(idx, CultureInfo.InvariantCulture);
                r.Value = Convert.ToDouble(v, CultureInfo.InvariantCulture);
                raws.Add(r);
            }
            return raws;
        }

        public static int MapDump(Options o, Action<string> emit)
        {
            Program.Quiet = true; // result on stdout only
            List<RawSensor> raws = LoadDump(o.MapDump);
            MapConfig cfg = new MapConfig();
            cfg.LogicalToCore = Topology.FromSpec(o.TopologySpec);
            cfg.CpuFamily = o.CpuFamily;
            HwinfoShm live = null;
            if (o.HwinfoLive)
            {
                live = new HwinfoShm();
                cfg.Hwinfo = live.Read();
                Program.Log(cfg.Hwinfo != null ? "HWiNFO: real shared memory read (" + cfg.Hwinfo.Readings.Count + " readings)" : "HWiNFO: not available (" + live.LastProblem + ")");
            }

            if (!string.IsNullOrEmpty(o.OverridesPath) && File.Exists(o.OverridesPath))
                cfg.UserRules = SensorMapper.ParseOverrides(File.ReadAllText(o.OverridesPath), Program.Log);

            BoardProfile p = BoardProfiles.Select(o.BoardsDir, o.BoardVendor, o.BoardModel, Program.Log);
            if (p != null)
            {
                cfg.ProfileRules = p.Rules;
                cfg.DimmSlots = p.DimmSlots;
                Program.Log("board profile: " + p.Name + " (" + p.Rules.Count + " rule(s))");
            }
            else Program.Log("board profile: none");

            List<MappedReading> mapped = SensorMapper.Map(raws, cfg);
            List<object> readings = new List<object>();
            foreach (MappedReading m in mapped) readings.Add(m.ToJson());
            if (live != null) live.Dispose();
            emit(Json.Write(new JObj().Add("raw", raws.Count).Add("readings", readings)));
            return 0;
        }

        /// <summary>
        /// --hwinfo-probe: what the bridge finds in HWiNFO's shared memory. A plain read-only open of the map, like --show-topology it needs no
        /// driver and no elevation. One JSON line: the map's header, the sensors, and the per-core values the mapper takes from it.
        /// </summary>
        public static int HwinfoProbe(Action<string> emit)
        {
            Program.Quiet = true;
            HwinfoShm shm = new HwinfoShm();
            try
            {
                HwinfoTable t = shm.Read();
                JObj o = new JObj();
                if (t == null)
                {
                    o.Add("available", false).Add("problem", shm.LastProblem).Add("status", shm.Report());
                    emit(Json.Write(o));
                    return 1;
                }
                o.Add("available", true).Add("version", (long)t.Version).Add("revision", (long)t.Revision).Add("poll_time", t.PollTime);
                o.Add("age_s", HwinfoTable.NowUnix() - t.PollTime).Add("sensors", t.Sensors).Add("readings", t.Readings.Count);
                o.Add("status", shm.Report());   // what the `status` command would say about the same map
                List<object> cores = new List<object>();
                for (int c = 0; c < 256; c++)
                {
                    double vid, e0, e1, u0, u1;
                    bool hv = t.CoreVid(c, out vid);
                    bool h0 = t.ThreadEffClock(c, 0, out e0);
                    bool h1 = t.ThreadEffClock(c, 1, out e1);
                    bool hu0 = t.ThreadUsage(c, 0, out u0);
                    bool hu1 = t.ThreadUsage(c, 1, out u1);
                    if (!hv && !h0 && !h1) continue;
                    JObj row = new JObj();
                    row.Add("core", c);
                    if (hv) row.Add("vid", vid);
                    if (h0) row.Add("t0_eff_clock", e0);
                    if (h1) row.Add("t1_eff_clock", e1);
                    if (hu0) row.Add("t0_usage", u0);
                    if (hu1) row.Add("t1_usage", u1);
                    cores.Add(row);
                }
                o.Add("cores", cores);
                emit(Json.Write(o));
                return 0;
            }
            finally { shm.Dispose(); }
        }
    }
}
