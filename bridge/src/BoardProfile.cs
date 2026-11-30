// Board profiles: data files (boards/*.json next to cb-bridge.exe) that tell the sensor mapper what a board's
// generically named Super I/O sensors really are ("Fan #2" is the CPU fan, "Temperature #2" the motherboard sensor ...).
// A profile is chosen by the board model that Windows reports (SMBIOS, via the registry); adding a board means adding a file.
//
// File format (see bridge/boards/asus-rog-strix-x870-f.json):
//   { "version": 1,
//     "name": "...",
//     "match": { "manufacturer": "ASUSTeK", "models": ["ROG STRIX X870-F GAMING WIFI"] },   // models: exact (case-insensitive); manufacturer: contains
//     "dimm_slots": ["A1","A2","B1","B2"],                                                  // optional: LHM DIMM index -> slot name
//     "sensors": [ { "hw_kind":"SuperIO", "hw_name":"Nuvoton NCT6701D", "type":"Fan", "name":"Fan #2", "id":"fan.cpu.rpm", "label":"CPU fan" } ],
//     "notes": [ "free text, ignored by the loader" ] }
using System;
using System.Collections.Generic;
using System.IO;
using Microsoft.Win32;

namespace CurveBench.Bridge
{
    internal sealed class BoardProfile
    {
        public string Name;
        public string Path;
        public List<OverrideRule> Rules = new List<OverrideRule>();
        public string[] DimmSlots;   // null = use the default
    }

    internal static class BoardProfiles
    {
        private const string BiosKey = @"HKEY_LOCAL_MACHINE\HARDWARE\DESCRIPTION\System\BIOS";

        /// <summary>Board manufacturer and model as Windows (SMBIOS) reports them; null when unavailable.</summary>
        public static void ReadBoard(out string manufacturer, out string model)
        {
            manufacturer = null; model = null;
            try
            {
                manufacturer = Registry.GetValue(BiosKey, "BaseBoardManufacturer", null) as string;
                model = Registry.GetValue(BiosKey, "BaseBoardProduct", null) as string;
            }
            catch (Exception) { }
        }

        private static string Norm(string s) { return (s ?? "").Trim().ToUpperInvariant(); }

        /// <summary>First profile in dir (sorted by file name) whose "match" fits the board; null if none. Bad files are logged and skipped.</summary>
        public static BoardProfile Select(string dir, string manufacturer, string model, Action<string> log)
        {
            if (string.IsNullOrEmpty(dir) || !Directory.Exists(dir) || string.IsNullOrEmpty(model)) return null;
            string[] files = Directory.GetFiles(dir, "*.json");
            Array.Sort(files, StringComparer.OrdinalIgnoreCase);
            foreach (string f in files)
            {
                try
                {
                    object root = Json.Parse(File.ReadAllText(f));
                    object match = Json.Get(root, "match");
                    object[] models = Json.AsArray(Json.Get(match, "models"));
                    if (models == null) { log("board profile " + f + ": no match.models, skipped"); continue; }

                    bool modelOk = false;
                    foreach (object m in models) if (Norm(m as string) == Norm(model)) modelOk = true;
                    if (!modelOk) continue;

                    string maker = Json.Get(match, "manufacturer") as string;
                    if (!string.IsNullOrEmpty(maker) && Norm(manufacturer).IndexOf(Norm(maker), StringComparison.Ordinal) < 0) continue;

                    BoardProfile p = new BoardProfile();
                    p.Path = f;
                    p.Name = Json.Get(root, "name") as string ?? System.IO.Path.GetFileNameWithoutExtension(f);
                    p.Rules = SensorMapper.ParseRules(Json.AsArray(Json.Get(root, "sensors")), "board profile " + System.IO.Path.GetFileName(f), log);
                    object[] slots = Json.AsArray(Json.Get(root, "dimm_slots"));
                    if (slots != null)
                    {
                        List<string> l = new List<string>();
                        foreach (object s in slots) l.Add(s as string ?? "");
                        p.DimmSlots = l.ToArray();
                    }
                    return p;
                }
                catch (Exception ex) { log("board profile " + f + ": cannot read: " + ex.Message); }
            }
            return null;
        }
    }
}
