// Optional second source: HWiNFO's shared memory ("Global\HWiNFO_SENS_SM2", HWiNFO > Settings > Shared Memory Support).
// READ ONLY (the mapping is opened with read rights, nothing is ever written to it) and entirely optional: when HWiNFO is not
// running, has the option off, or has stopped refreshing the map (the free version stops sharing after 12 hours), Read() returns null
// and the mapper falls back to LibreHardwareMonitor, silently.
//
// Why it exists (measured on a Ryzen 9 9950X, Zen 5, SMT on, against HWiNFO): LibreHardwareMonitor's per-core VID is wrong on Zen 5
// (0.22-0.33 V where HWiNFO shows 1.28-1.30 V) and its "Core #n (Effective)" clock is the average of the core's two threads (about half of
// the busy thread's clock when only one thread is busy). HWiNFO has the per-core VID and one effective clock per thread.
//
// Layout (HWiNFO_SENSORS_SHARED_MEM2, packed, little endian):
//   header   0 signature "HWiS" (0x53695748; 0xDEADDEAD / anything else = not usable) | 4 version | 8 revision | 12 poll_time (int64, UTC seconds)
//            20 sensor section offset | 24 sensor element size | 28 sensor count | 32 reading section offset | 36 reading element size | 40 reading count
//   sensor   0 id | 4 instance | 8 name (char[128], ANSI) | 136 user name (char[128])
//   reading  0 type (1 temp 2 volt 3 fan 4 current 5 power 6 clock 7 usage 8 other) | 4 sensor index | 8 reading id |
//            12 label (char[128]) | 140 user label (char[128]) | 268 unit (char[16]) | 284 value (double) | 292 min | 300 max | 308 avg
// The element sizes are read from the header (HWiNFO appends fields in newer versions), never assumed.
// C# 5 (in-box csc): no $"", no ?., no nameof.
using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO.MemoryMappedFiles;
using System.Text;

namespace CurveBench.Bridge
{
    /// <summary>One reading of HWiNFO's table.</summary>
    internal sealed class HwinfoReading
    {
        public string Sensor;   // the sensor (device) it belongs to, e.g. "CPU [#0]: AMD Ryzen 9 9950X"
        public string Label;    // e.g. "Core 0 VID"
        public string Unit;
        public int Type;        // HwinfoTable.TypeVolt etc.
        public double Value;
    }

    /// <summary>
    /// What the status lamps need to know about HWiNFO's shared memory right now (docs/CONTRACTS.md, "Status components").
    /// State "ok" = mapping present, signature HWiS, polled at most 30 s ago; "stale" = mapping present but not live; "off" = no mapping.
    /// </summary>
    internal sealed class HwinfoStatus
    {
        public string State = "off";
        public long PollAgeSeconds = -1;    // -1 = no mapping (or no poll time in it)
        public string Reason;               // null when ok
    }

    /// <summary>A snapshot of HWiNFO's readings plus the few lookups the mapper needs. Pure data: built by Parse (real map) or by tests.</summary>
    internal sealed class HwinfoTable
    {
        public const int TypeTemp = 1;
        public const int TypeVolt = 2;
        public const int TypePower = 5;
        public const int TypeClock = 6;
        public const int TypeUsage = 7;
        public const int TypeOther = 8;   // HWiNFO's "other": memory timings (unit "T"), Yes/No flags, DRAM bandwidth (GB/s)
        public const uint Signature = 0x53695748;   // "HWiS"
        /// <summary>A map whose poll time is older than this is treated as not there (HWiNFO polls every 2 s by default).</summary>
        public const int MaxAgeSeconds = 30;

        public long PollTime;       // seconds since the Unix epoch (UTC) of HWiNFO's last poll
        public uint Version;
        public uint Revision;
        public readonly List<string> Sensors = new List<string>();
        public readonly List<HwinfoReading> Readings = new List<HwinfoReading>();

        private Dictionary<string, HwinfoReading> _byLabel;

        public void Add(string sensor, string label, string unit, int type, double value)
        {
            HwinfoReading r = new HwinfoReading();
            r.Sensor = sensor ?? ""; r.Label = label ?? ""; r.Unit = unit ?? ""; r.Type = type; r.Value = value;
            Readings.Add(r);
            _byLabel = null;
        }

        internal static bool IsFirstCpu(string sensor)
        {
            return sensor != null && sensor.StartsWith("CPU [#0]", StringComparison.OrdinalIgnoreCase);
        }

        /// <summary>First reading per label; readings of the first CPU's sensors win over same-named ones elsewhere.</summary>
        private Dictionary<string, HwinfoReading> Index()
        {
            if (_byLabel != null) return _byLabel;
            Dictionary<string, HwinfoReading> d = new Dictionary<string, HwinfoReading>(StringComparer.OrdinalIgnoreCase);
            foreach (HwinfoReading r in Readings) if (IsFirstCpu(r.Sensor) && !d.ContainsKey(r.Label)) d[r.Label] = r;
            foreach (HwinfoReading r in Readings) if (!d.ContainsKey(r.Label)) d[r.Label] = r;
            _byLabel = d;
            return d;
        }

        private bool Get(string label, int type, string unit, out double value)
        {
            value = 0;
            HwinfoReading r;
            if (!Index().TryGetValue(label, out r)) return false;
            if (r.Type != type) return false;
            if (unit != null && !string.Equals(r.Unit, unit, StringComparison.OrdinalIgnoreCase)) return false;
            if (double.IsNaN(r.Value) || double.IsInfinity(r.Value)) return false;
            value = r.Value;
            return true;
        }

        /// <summary>"Core N VID" in volts (N = physical core, 0-based, as HWiNFO counts). A value that is not above 0 is not a VID.</summary>
        public bool CoreVid(int core, out double volts)
        {
            return Get("Core " + core.ToString(CultureInfo.InvariantCulture) + " VID", TypeVolt, "V", out volts) && volts > 0;
        }

        /// <summary>"Core N T{t} Effective Clock" in MHz (t = 0 or 1: the core's logical processors in OS order).</summary>
        public bool ThreadEffClock(int core, int thread, out double mhz)
        {
            return Get("Core " + core.ToString(CultureInfo.InvariantCulture) + " T" + thread.ToString(CultureInfo.InvariantCulture) + " Effective Clock", TypeClock, "MHz", out mhz) && mhz >= 0;
        }

        /// <summary>"Core N T{t} Usage" in percent.</summary>
        public bool ThreadUsage(int core, int thread, out double pct)
        {
            return Get("Core " + core.ToString(CultureInfo.InvariantCulture) + " T" + thread.ToString(CultureInfo.InvariantCulture) + " Usage", TypeUsage, "%", out pct) && pct >= 0;
        }

        // ------------------------------------------------------------ status (header only)

        public const uint DeadSignature = 0xDEADDEAD;

        /// <summary>
        /// Classify a mapping from its first bytes alone (no table is parsed): "ok" when it carries the HWiS signature and HWiNFO polled it at most
        /// MaxAgeSeconds ago, "stale" when the mapping exists but is not live (inactive signature, an old poll time, a header that does not fit).
        /// "off" is for "there is no mapping" and is decided by the caller. <paramref name="head"/> needs at least 44 bytes; <paramref name="nowUnix"/> is UTC seconds.
        /// </summary>
        public static HwinfoStatus Classify(byte[] head, long nowUnix)
        {
            HwinfoStatus s = new HwinfoStatus();
            s.State = "stale";
            if (head == null || head.Length < 44) { s.Reason = "the mapping is too small to be HWiNFO's"; return s; }
            uint sig = U32(head, 0);
            long poll = BitConverter.ToInt64(head, 12);
            long age = nowUnix - poll;
            if (poll > 0) s.PollAgeSeconds = age < 0 ? 0 : age;
            if (sig == DeadSignature) { s.Reason = "HWiNFO marked its shared memory inactive"; return s; }
            if (sig != Signature) { s.Reason = "the signature is not HWiS"; return s; }
            if (age > MaxAgeSeconds) { s.Reason = "last poll " + age.ToString(CultureInfo.InvariantCulture) + " s ago (HWiNFO stopped refreshing its shared memory)"; return s; }
            long sensSize = U32(head, 24), sensNum = U32(head, 28), readSize = U32(head, 36), readNum = U32(head, 40);
            if (sensSize < 264 || readSize < 292 || sensNum > 4096 || readNum > 100000) { s.Reason = "unexpected element sizes or counts (a HWiNFO layout this bridge does not know)"; return s; }
            s.State = "ok";
            return s;
        }

        // ------------------------------------------------------------ parsing

        /// <summary>Now as UTC seconds since the Unix epoch (HWiNFO's poll_time is a __time64_t).</summary>
        public static long NowUnix()
        {
            return (long)(DateTime.UtcNow - new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc)).TotalSeconds;
        }

        private static string Str(byte[] b, int off, int len)
        {
            if (off < 0 || off + len > b.Length) return "";
            int n = 0;
            while (n < len && b[off + n] != 0) n++;
            return n == 0 ? "" : Encoding.Default.GetString(b, off, n);
        }

        private static uint U32(byte[] b, int off) { return BitConverter.ToUInt32(b, off); }

        /// <summary>
        /// Parse a copy of the mapped section. Returns null with a reason in <paramref name="problem"/> when it is not a usable map:
        /// wrong signature (closed / not HWiNFO), a layout that does not fit the bytes, or a poll time older than MaxAgeSeconds.
        /// <paramref name="nowUnix"/> is the current time in UTC seconds (a parameter so tests can pin it).
        /// </summary>
        public static HwinfoTable Parse(byte[] img, long nowUnix, out string problem)
        {
            problem = null;
            if (img == null || img.Length < 44) { problem = "map too small"; return null; }
            if (U32(img, 0) != Signature) { problem = "signature is not HWiS (HWiNFO closed the map)"; return null; }
            long poll = BitConverter.ToInt64(img, 12);
            long age = nowUnix - poll;
            if (age > MaxAgeSeconds) { problem = "stale: last poll " + age.ToString(CultureInfo.InvariantCulture) + " s ago (HWiNFO stopped refreshing its shared memory)"; return null; }

            long sensOff = U32(img, 20), sensSize = U32(img, 24), sensNum = U32(img, 28);
            long readOff = U32(img, 32), readSize = U32(img, 36), readNum = U32(img, 40);
            if (sensSize < 264 || readSize < 292 || sensNum > 4096 || readNum > 100000) { problem = "unexpected element sizes or counts"; return null; }
            if (sensOff + sensSize * sensNum > img.Length || readOff + readSize * readNum > img.Length) { problem = "sections do not fit the mapping"; return null; }

            HwinfoTable t = new HwinfoTable();
            t.PollTime = poll;
            t.Version = U32(img, 4);
            t.Revision = U32(img, 8);
            for (long i = 0; i < sensNum; i++)
            {
                int o = (int)(sensOff + i * sensSize);
                string user = Str(img, o + 136, 128);
                t.Sensors.Add(user.Length > 0 ? user : Str(img, o + 8, 128));
            }
            for (long i = 0; i < readNum; i++)
            {
                int o = (int)(readOff + i * readSize);
                uint type = U32(img, o);
                uint si = U32(img, o + 4);
                // match on HWiNFO's own label (the user label is what the person renamed it to)
                string label = Str(img, o + 12, 128);
                if (label.Length == 0) label = Str(img, o + 140, 128);
                string unit = Str(img, o + 268, 16);
                double v = BitConverter.ToDouble(img, o + 284);
                t.Add(si < t.Sensors.Count ? t.Sensors[(int)si] : "", label, unit, (int)type, v);
            }
            return t;
        }
    }

    /// <summary>The live mapping. Keeps it open between calls, reopens it after HWiNFO restarts, never throws.</summary>
    internal sealed class HwinfoShm : IDisposable
    {
        public const string MapName = "Global\\HWiNFO_SENS_SM2";

        private MemoryMappedFile _map;
        private MemoryMappedViewAccessor _view;
        private DateTime _nextTry = DateTime.MinValue;
        private string _state;      // last state logged, so a change is logged once and a steady state is not repeated

        /// <summary>Why the last Read() returned null (null when it returned a table).</summary>
        public string LastProblem;

        private bool _wasOk;                    // this process has seen the map live at some time
        private DateTime _procCheckedAt = DateTime.MinValue;
        private bool? _running;

        private void Close()
        {
            if (_view != null) { try { _view.Dispose(); } catch (Exception) { } _view = null; }
            if (_map != null) { try { _map.Dispose(); } catch (Exception) { } _map = null; }
        }

        private void Note(string state)
        {
            if (state == _state) return;
            _state = state;
            Program.Log("HWiNFO shared memory: " + state);
        }

        /// <summary>
        /// The state of the mapping for the status lamps: a header-only look through its own short-lived read-only handle (the handle Read()
        /// keeps is not touched, so the two never disagree about when to let go of a dead mapping). Never throws.
        /// </summary>
        public HwinfoStatus Peek()
        {
            HwinfoStatus off = new HwinfoStatus();
            MemoryMappedFile map = null;
            MemoryMappedViewAccessor view = null;
            byte[] head = new byte[44];
            try
            {
                try
                {
                    map = MemoryMappedFile.OpenExisting(MapName, MemoryMappedFileRights.Read);
                    view = map.CreateViewAccessor(0, 0, MemoryMappedFileAccess.Read);
                    if (view.Capacity < 44) head = null;
                    else view.ReadArray<byte>(0, head, 0, 44);
                }
                catch (System.IO.FileNotFoundException)
                {
                    off.Reason = "there is no HWiNFO shared memory (HWiNFO is not running, or Shared Memory Support is off)";
                    return off;
                }
                catch (Exception ex)
                {
                    off.Reason = "cannot open HWiNFO's shared memory (" + ex.GetType().Name + ")";
                    return off;
                }
                HwinfoStatus s = HwinfoTable.Classify(head, HwinfoTable.NowUnix());
                if (s.State == "ok") _wasOk = true;
                return s;
            }
            finally
            {
                if (view != null) { try { view.Dispose(); } catch (Exception) { } }
                if (map != null) { try { map.Dispose(); } catch (Exception) { } }
            }
        }

        /// <summary>Is a HWiNFO process there? Names only, nothing is opened or touched. Cached for 4 s. null = could not tell.</summary>
        private bool? Running()
        {
            if ((DateTime.UtcNow - _procCheckedAt).TotalSeconds < 4) return _running;
            _procCheckedAt = DateTime.UtcNow;
            try
            {
                bool any = false;
                foreach (string name in new string[] { "HWiNFO64", "HWiNFO32" })
                {
                    System.Diagnostics.Process[] ps = System.Diagnostics.Process.GetProcessesByName(name);
                    if (ps.Length > 0) any = true;
                    foreach (System.Diagnostics.Process p in ps) p.Dispose();
                }
                _running = any;
            }
            catch (Exception) { _running = null; }
            return _running;
        }

        /// <summary>The `hwinfo` object of the bridge command `status` (CONTRACTS: Transport benchd - cb-bridge).</summary>
        public JObj Report()
        {
            HwinfoStatus s = Peek();
            return BuildReport(s, s.State == "ok" ? null : Running(), _wasOk);
        }

        /// <summary>Shared by Report and the self test. `running` is only reported for a state other than ok.</summary>
        internal static JObj BuildReport(HwinfoStatus s, bool? running, bool wasOk)
        {
            JObj o = new JObj();
            o.Add("state", s.State);
            o.Add("poll_age_s", s.PollAgeSeconds >= 0 ? (object)s.PollAgeSeconds : null);
            o.Add("running", s.State == "ok" || !running.HasValue ? null : (object)running.Value);
            o.Add("was_ok", wasOk);
            o.Add("reason", s.Reason);
            return o;
        }

        /// <summary>`hwinfo` when the bridge was started with --no-hwinfo: it never looks.</summary>
        public static JObj DisabledReport()
        {
            HwinfoStatus s = new HwinfoStatus();
            s.Reason = "HWiNFO is switched off for this bridge (--no-hwinfo)";
            return BuildReport(s, null, false);
        }

        /// <summary>The current table, or null (HWiNFO not running / option off / map stale or odd). Cheap enough to call every second.</summary>
        public HwinfoTable Read()
        {
            try
            {
                if (_view == null)
                {
                    if (DateTime.UtcNow < _nextTry) return null;
                    try
                    {
                        _map = MemoryMappedFile.OpenExisting(MapName, MemoryMappedFileRights.Read);
                        _view = _map.CreateViewAccessor(0, 0, MemoryMappedFileAccess.Read);
                    }
                    catch (Exception ex)
                    {
                        Close();
                        _nextTry = DateTime.UtcNow.AddSeconds(3);
                        LastProblem = "not available (" + ex.GetType().Name + "): HWiNFO is not running or Shared Memory Support is off";
                        Note("not available, using LibreHardwareMonitor only");
                        return null;
                    }
                }

                long cap = _view.Capacity;
                byte[] head = new byte[44];
                _view.ReadArray<byte>(0, head, 0, 44);
                long total = cap;
                if (BitConverter.ToUInt32(head, 0) == HwinfoTable.Signature)
                {
                    long end = (long)BitConverter.ToUInt32(head, 32) + (long)BitConverter.ToUInt32(head, 36) * BitConverter.ToUInt32(head, 40);
                    long sEnd = (long)BitConverter.ToUInt32(head, 20) + (long)BitConverter.ToUInt32(head, 24) * BitConverter.ToUInt32(head, 28);
                    total = Math.Min(cap, Math.Max(end, Math.Max(sEnd, 44)));
                }
                byte[] img = new byte[total];
                _view.ReadArray<byte>(0, img, 0, (int)total);

                string problem;
                HwinfoTable t = HwinfoTable.Parse(img, HwinfoTable.NowUnix(), out problem);
                if (t == null)
                {
                    // a closed or stale map: drop our handle so a restarted HWiNFO (a new mapping) is picked up
                    Close();
                    _nextTry = DateTime.UtcNow.AddSeconds(5);
                    LastProblem = problem;
                    Note("ignored (" + problem + "), using LibreHardwareMonitor only");
                    return null;
                }
                LastProblem = null;
                _wasOk = true;
                Note("in use (" + t.Readings.Count + " readings)");
                return t;
            }
            catch (Exception ex)
            {
                Close();
                _nextTry = DateTime.UtcNow.AddSeconds(5);
                LastProblem = ex.GetType().Name + ": " + ex.Message;
                Note("read failed (" + ex.GetType().Name + "), using LibreHardwareMonitor only");
                return null;
            }
        }

        public void Dispose() { Close(); }
    }
}
