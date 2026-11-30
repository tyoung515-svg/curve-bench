// Which logical processor belongs to which physical core, asked of the OS (GetLogicalProcessorInformationEx,
// RelationProcessorCore). This is a plain OS query: no driver, no hardware access, no elevation.
// LibreHardwareMonitor names its CPU load sensors "CPU Core #1".."CPU Core #N" for the N logical processors in OS
// order; the mapper uses this table to turn them into per-physical-core usage. A 2n / 2n+1 pairing is never assumed.
using System;
using System.Collections.Generic;
using System.Globalization;
using System.Runtime.InteropServices;
using System.Text;

namespace CurveBench.Bridge
{
    internal static class Topology
    {
        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool GetLogicalProcessorInformationEx(int relationshipType, IntPtr buffer, ref uint returnedLength);

        private const int RelationProcessorCore = 0;
        private const int ErrorInsufficientBuffer = 122;

        /// <summary>
        /// Returns map[logical processor index] = physical core number (0-based, cores ordered by their lowest logical processor),
        /// -1 for indices that are not a processor. Returns null when the OS cannot say (the caller then reports no per-core usage).
        /// Processor groups: index = group * 64 + bit (exact for systems with up to 64 logical processors, which is every desktop Ryzen).
        /// </summary>
        public static int[] Read(Action<string> log)
        {
            try
            {
                if (IntPtr.Size != 8) { log("topology: needs a 64-bit process"); return null; }
                uint len = 0;
                GetLogicalProcessorInformationEx(RelationProcessorCore, IntPtr.Zero, ref len);
                int err = Marshal.GetLastWin32Error();
                if (len == 0 || err != ErrorInsufficientBuffer) { log("topology: size query failed (win32 error " + err + ")"); return null; }

                IntPtr p = Marshal.AllocHGlobal((int)len);
                try
                {
                    if (!GetLogicalProcessorInformationEx(RelationProcessorCore, p, ref len))
                    { log("topology: query failed (win32 error " + Marshal.GetLastWin32Error() + ")"); return null; }
                    byte[] buf = new byte[len];
                    Marshal.Copy(p, buf, 0, (int)len);
                    int[] map = ParseProcessorCores(buf, (int)len);
                    if (map == null) log("topology: no processor core records in the OS answer");
                    return map;
                }
                finally { Marshal.FreeHGlobal(p); }
            }
            catch (Exception ex)
            {
                log("topology: " + ex.GetType().Name + ": " + ex.Message);
                return null;
            }
        }

        /// <summary>
        /// Parse a buffer of SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX records (x64 layout) for RelationProcessorCore.
        /// Record: Relationship(4) Size(4) | PROCESSOR_RELATIONSHIP: Flags(1) EfficiencyClass(1) Reserved(20) GroupCount(2) GroupMask[GroupCount]
        /// with GROUP_AFFINITY = Mask(8) Group(2) Reserved(6).
        /// </summary>
        public static int[] ParseProcessorCores(byte[] buf, int len)
        {
            List<List<int>> cores = new List<List<int>>();
            int off = 0;
            while (off + 8 <= len)
            {
                int rel = BitConverter.ToInt32(buf, off);
                int size = (int)BitConverter.ToUInt32(buf, off + 4);
                if (size < 8 || off + size > len) break;
                if (rel == RelationProcessorCore && size >= 32)
                {
                    int groups = BitConverter.ToUInt16(buf, off + 30);
                    List<int> lps = new List<int>();
                    for (int g = 0; g < groups; g++)
                    {
                        int at = off + 32 + 16 * g;
                        if (at + 16 > off + size) break;
                        ulong mask = BitConverter.ToUInt64(buf, at);
                        int group = BitConverter.ToUInt16(buf, at + 8);
                        for (int bit = 0; bit < 64; bit++)
                            if ((mask & (1UL << bit)) != 0) lps.Add(group * 64 + bit);
                    }
                    if (lps.Count > 0) { lps.Sort(); cores.Add(lps); }
                }
                off += size;
            }
            if (cores.Count == 0) return null;

            cores.Sort(delegate(List<int> a, List<int> b) { return a[0].CompareTo(b[0]); });
            int max = 0;
            foreach (List<int> c in cores) foreach (int lp in c) if (lp > max) max = lp;
            int[] map = new int[max + 1];
            for (int i = 0; i < map.Length; i++) map[i] = -1;
            for (int ci = 0; ci < cores.Count; ci++) foreach (int lp in cores[ci]) map[lp] = ci;
            return map;
        }

        public static int CoreCount(int[] map)
        {
            int max = -1;
            foreach (int c in map) if (c > max) max = c;
            return max + 1;
        }

        public static int LogicalCount(int[] map)
        {
            int n = 0;
            foreach (int c in map) if (c >= 0) n++;
            return n;
        }

        /// <summary>Synthetic topologies for tests and --map-dump: "pairs:N" (core i = logical 2i,2i+1), "split:N" (core i = logical i and i+N), "flat:N" (one logical per core), "none".</summary>
        public static int[] FromSpec(string spec)
        {
            if (string.IsNullOrEmpty(spec) || spec == "none") return null;
            string[] p = spec.Split(':');
            int n = int.Parse(p[1], CultureInfo.InvariantCulture);
            int[] map;
            switch (p[0])
            {
                case "pairs": map = new int[2 * n]; for (int i = 0; i < map.Length; i++) map[i] = i / 2; break;
                case "split": map = new int[2 * n]; for (int i = 0; i < map.Length; i++) map[i] = i % n; break;
                case "flat": map = new int[n]; for (int i = 0; i < n; i++) map[i] = i; break;
                default: throw new ArgumentException("unknown topology spec: " + spec);
            }
            return map;
        }

        public static string Describe(int[] map)
        {
            StringBuilder sb = new StringBuilder();
            sb.Append("{\"logical\":").Append(LogicalCount(map)).Append(",\"cores\":").Append(CoreCount(map)).Append(",\"map\":[");
            for (int i = 0; i < map.Length; i++) { if (i > 0) sb.Append(','); sb.Append(map[i]); }
            sb.Append("]}");
            return sb.ToString();
        }
    }
}
