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
            emit(Json.Write(new JObj().Add("raw", raws.Count).Add("readings", readings)));
            return 0;
        }
    }
}
