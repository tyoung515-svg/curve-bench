// cb-bridge: the Curve Bench Windows hardware bridge. READ ONLY.
// Protocol: docs/CONTRACTS.md, section "Transport: benchd <-> cb-bridge". One JSON object per line on
// stdin (requests) and stdout (responses). stderr is a log. There is no write command.
using System;
using System.Collections.Generic;
using System.IO;
using System.Text;
using System.Threading;

namespace CurveBench.Bridge
{
    internal sealed class Options
    {
        public bool Fake;
        public string FixturesDir;
        public bool PmLimits;       // experimental: PPT/TDC/EDC/THM limits from the PM table header (layout unverified on Zen 5)
        public bool DumpSensors;    // real mode: print every raw LHM sensor with its mapping, then exit
        public string OverridesPath; // sensor-overrides.json (default: next to the exe, if present)
        public string BoardsDir;     // board profile folder (default: boards next to the exe)
        public string MapDump;       // test tool: map a saved --dump-sensors file with the mapper and print the readings
        public string BoardVendor;   // test tool: pretend this board manufacturer (with --map-dump)
        public string BoardModel;    // test tool: pretend this board model (with --map-dump)
        public string TopologySpec;  // test tool: synthetic logical->core table (with --map-dump), e.g. pairs:16
        public bool ShowTopology;    // print the OS logical-processor -> core table and exit
        public bool NoHwinfo;        // never read HWiNFO's shared memory (LibreHardwareMonitor only)
        public bool HwinfoProbe;     // print what HWiNFO's shared memory offers (read only, no elevation, no driver) and exit
        public bool HwinfoLive;      // test tool: --map-dump also reads the REAL HWiNFO shared memory
        public int CpuFamily;        // test tool: pretend this CPU family (26 = Zen 5) with --map-dump
        public bool SelfTestMap;    // run the sensor-mapper self test and exit
        public bool SelfTestLoad;   // load the vendored libraries (no hardware access) and check what the real backend relies on
        public bool Version;
        public bool Help;
    }

    internal static class Program
    {
        public const string Version = "0.3.0-preview";

        private static TextWriter _out;

        private static int Main(string[] args)
        {
            Options o = new Options();
            for (int i = 0; i < args.Length; i++)
            {
                switch (args[i])
                {
                    case "--fake": o.Fake = true; break;
                    case "--fixtures":
                        if (i + 1 >= args.Length) return Usage("--fixtures needs a directory");
                        o.FixturesDir = args[++i];
                        break;
                    case "--pm-limits": o.PmLimits = true; break;
                    case "--dump-sensors": o.DumpSensors = true; break;
                    case "--overrides":
                        if (i + 1 >= args.Length) return Usage("--overrides needs a file");
                        o.OverridesPath = args[++i];
                        break;
                    case "--selftest-map": o.SelfTestMap = true; break;
                    case "--selftest-load": o.SelfTestLoad = true; break;
                    case "--show-topology": o.ShowTopology = true; break;
                    case "--no-hwinfo": o.NoHwinfo = true; break;
                    case "--hwinfo-probe": o.HwinfoProbe = true; break;
                    case "--hwinfo-live": o.HwinfoLive = true; break;
                    case "--cpu-family":
                        {
                            int fam;
                            if (i + 1 >= args.Length || !int.TryParse(args[i + 1], out fam)) return Usage("--cpu-family needs a number (26 = Zen 5)");
                            o.CpuFamily = fam; i++;
                        }
                        break;
                    case "--boards":
                        if (i + 1 >= args.Length) return Usage("--boards needs a directory");
                        o.BoardsDir = args[++i];
                        break;
                    case "--map-dump":
                        if (i + 1 >= args.Length) return Usage("--map-dump needs a file");
                        o.MapDump = args[++i];
                        break;
                    case "--board-vendor":
                        if (i + 1 >= args.Length) return Usage("--board-vendor needs a value");
                        o.BoardVendor = args[++i];
                        break;
                    case "--board-model":
                        if (i + 1 >= args.Length) return Usage("--board-model needs a value");
                        o.BoardModel = args[++i];
                        break;
                    case "--topology":
                        if (i + 1 >= args.Length) return Usage("--topology needs a spec");
                        o.TopologySpec = args[++i];
                        break;
                    case "--version": o.Version = true; break;
                    case "--help": case "-h": case "-?": o.Help = true; break;
                    default: return Usage("unknown argument: " + args[i]);
                }
            }

            // stdout is the protocol channel. Anything a library prints with Console.Out goes to stderr instead.
            _out = new StreamWriter(Console.OpenStandardOutput(), new UTF8Encoding(false));
            ((StreamWriter)_out).AutoFlush = false;
            _out.NewLine = "\n";
            Console.SetOut(Console.Error);

            if (o.Help) { PrintHelp(); return 0; }
            if (o.Version) { WriteRaw("cb-bridge " + Version); return 0; }
            if (o.SelfTestMap) return MapSelfTest.Run(delegate(string line) { WriteRaw(line); });
            if (o.SelfTestLoad) return LoadSelfTest.Run(delegate(string line) { WriteRaw(line); });
            if (o.ShowTopology) return MapTools.ShowTopology(delegate(string line) { WriteRaw(line); });
            if (o.HwinfoProbe) return MapTools.HwinfoProbe(delegate(string line) { WriteRaw(line); });
            if (o.MapDump != null) return MapTools.MapDump(o, delegate(string line) { WriteRaw(line); });

            IBackend backend = null;
            try
            {
                if (o.Fake)
                {
                    string dir = FakeBackend.FindFixtures(o.FixturesDir);
                    if (dir == null) { Log("--fake: fixtures/json not found; pass --fixtures <dir> or set CB_FIXTURES_JSON"); return 3; }
                    Log("fake mode, fixtures " + dir);
                    backend = new FakeBackend(dir);
                }
                else
                {
                    if (o.DumpSensors) return RealBackend.DumpSensors(o, delegate(string line) { WriteRaw(line); });
                    backend = new RealBackend(o);
                }
            }
            catch (Exception ex)
            {
                Log("startup failed: " + ex);
                return 1;
            }

            int rc;
            try
            {
                rc = Loop(backend);
            }
            finally
            {
                // A driver or library that hangs while closing must not leave a zombie bridge behind:
                // benchd waits for the exit before it restarts us.
                Thread watchdog = new Thread(delegate()
                {
                    Thread.Sleep(10000);
                    Log("shutdown took longer than 10 s, forcing exit");
                    Environment.Exit(1);
                });
                watchdog.IsBackground = true;
                watchdog.Start();
                try { backend.Dispose(); } catch (Exception ex) { Log("dispose: " + ex.Message); }
            }

            // Do not wait for any foreground thread a library may have started.
            Environment.Exit(rc);
            return rc;
        }

        private static int Loop(IBackend backend)
        {
            StreamReader input = new StreamReader(Console.OpenStandardInput(), new UTF8Encoding(false));
            string line;
            while ((line = input.ReadLine()) != null)
            {
                line = line.Trim((char)0xFEFF, ' ', '\t', '\r', '\n');
                if (line.Length == 0) continue;
                bool quit;
                string response = Handle(line, backend, out quit);
                WriteRaw(response);
                if (quit) return 0;
            }
            Log("stdin closed, exiting");
            return 0;
        }

        /// <summary>Handle one request line; never throws.</summary>
        internal static string Handle(string line, IBackend backend, out bool quit)
        {
            quit = false;
            object id = null;
            try
            {
                object req;
                try { req = Json.Parse(line); }
                catch (Exception ex) { return Error(null, "bad request: " + ex.Message, null); }

                Dictionary<string, object> d = req as Dictionary<string, object>;
                if (d == null) return Error(null, "bad request: not a JSON object", null);
                if (d.ContainsKey("id")) id = d["id"];

                object cmdObj;
                string cmd = d.TryGetValue("cmd", out cmdObj) ? cmdObj as string : null;

                object result;
                switch (cmd)
                {
                    case "hello": result = backend.Hello(); break;
                    case "probe": result = backend.Probe(); break;
                    case "sensors": result = backend.Sensors(); break;
                    case "co_read": result = backend.CoRead(); break;
                    case "pbo_read": result = backend.PboRead(); break;
                    case "shaper_read": result = backend.ShaperRead(); break;
                    case "status": result = backend.Status(); break;
                    case "quit":
                        quit = true;
                        result = new JObj().Add("ok", true);
                        break;
                    default:
                        // Allowlist: anything else (including every possible write name) is refused.
                        return Error(id, "refused", null);
                }
                return Json.Write(new JObj().Add("id", id).Add("ok", true).Add("result", result));
            }
            catch (BridgeException be)
            {
                return Error(id, be.Message, be.Status);
            }
            catch (Exception ex)
            {
                Log("command failed: " + ex);
                return Error(id, ex.GetType().Name + ": " + ex.Message, null);
            }
        }

        private static string Error(object id, string message, string status)
        {
            JObj o = new JObj().Add("id", id).Add("ok", false).Add("error", message);
            if (status != null) o.Add("status", status);
            return Json.Write(o);
        }

        private static void WriteRaw(string line)
        {
            _out.Write(line);
            _out.Write('\n');
            _out.Flush();
        }

        /// <summary>Set by the self tests so that the code under test does not write to stderr.</summary>
        internal static bool Quiet;

        internal static void Log(string message)
        {
            if (Quiet) return;
            Console.Error.WriteLine("[cb-bridge] " + message);
        }

        private static int Usage(string problem)
        {
            Console.Error.WriteLine("cb-bridge: " + problem);
            Console.Error.WriteLine("try: cb-bridge.exe --help");
            return 2;
        }

        private static void PrintHelp()
        {
            WriteRaw("cb-bridge " + Version + " - Curve Bench Windows hardware bridge (read only)");
            WriteRaw("Protocol: one JSON request per line on stdin, one JSON response per line on stdout; log on stderr.");
            WriteRaw("Commands: hello probe sensors co_read pbo_read shaper_read status quit (anything else is refused)");
            WriteRaw("");
            WriteRaw("  --fake                answer from fixtures/json, no hardware, no driver");
            WriteRaw("  --fixtures <dir>      fixtures/json directory for --fake (default: search upward, or CB_FIXTURES_JSON)");
            WriteRaw("  --pm-limits           EXPERIMENTAL: fill ppt_w/tdc_a/edc_a/tctl_max_c in pbo_read from the PM table header");
            WriteRaw("  --dump-sensors        real mode: print every raw LibreHardwareMonitor sensor and its mapping, then exit");
            WriteRaw("  --overrides <file>    sensor-overrides.json: map specific LHM sensors to our ids (default: next to the exe)");
            WriteRaw("  --selftest-map        run the sensor-mapper self test (no hardware) and exit");
            WriteRaw("  --boards <dir>        board profile folder (default: boards next to the exe)");
            WriteRaw("  --show-topology       print the OS logical-processor -> physical-core table and exit (OS query only)");
            WriteRaw("  --map-dump <file>     test tool: run a saved --dump-sensors file (UTF-8 JSON lines) through the mapper; with --board-vendor/--board-model/--topology/--boards");
            WriteRaw("  --no-hwinfo           never read HWiNFO's shared memory (optional source of per-core VID and per-thread effective clocks)");
            WriteRaw("  --hwinfo-probe        print what HWiNFO's shared memory offers to the bridge (read only; needs HWiNFO with Shared Memory Support on) and exit");
            WriteRaw("  --hwinfo-live, --cpu-family <n>   with --map-dump: also read the real HWiNFO map / pretend this CPU family (26 = Zen 5)");
            WriteRaw("  --selftest-load       load ZenStates-Core / LibreHardwareMonitorLib and check the members the real backend uses (no hardware, no driver)");
            WriteRaw("  --version, --help");
            WriteRaw("");
            WriteRaw("Real mode needs an elevated process and the PawnIO driver. See bridge/REAL-CHECK.md.");
        }
    }
}
