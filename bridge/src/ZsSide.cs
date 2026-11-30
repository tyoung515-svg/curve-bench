// ZenStates-Core (SMU) side of the real backend. READ ONLY.
//
// ZenStates-Core methods and members this file uses (the complete list; the report repeats it):
//   new Cpu(CoreOptions)            constructor: PawnIO + SMU bring-up as the library does it (same call the shaper-read.ps1 prototype made)
//   Cpu.info.cpuName / codeName / topology.cores / topology.ccds   plain field reads
//   Cpu.systemInfo.SmuVersion       plain read
//   Cpu.smu.Version, Cpu.smu.Rsmu.SMU_MSG_GetCurveShaperMargin     plain reads (message id for error text only)
//   Cpu.MakeCoreMask(core, ccd, ccx)                 pure arithmetic
//   Cpu.MakeCoreMaskForLogicalCore(logicalCore)      reads the APOB core map (only for CPUs whose CCDs are not all 8-core)
//   Cpu.RyzenSmu.PmTableVersion, Cpu.RyzenSmu.GetPmTable()   only with --pm-limits
//   Cpu.Dispose()
//   internal command classes, reached by reflection, status AND args kept (the public wrappers throw the status away):
//     Commands.GetPsmMarginSingleCore.Execute(coreMask)   per-core Curve Optimizer read
//     Commands.GetPBOScalar.Execute()                      PBO scalar read
//     Commands.GetAllCurveShaperMargins.Execute()          Curve Shaper read (SMU msg 0x84)
// Nothing named Set*, Write*, Enable*, Disable*, Start*, Stop*, Manage*, Transfer*, Refresh* is referenced.
// RunGet() refuses any command class that is not in the Get* allowlist below.
using System;
using System.Collections.Generic;
using System.Globalization;
using System.Reflection;
using ZenStates.Core;

namespace CurveBench.Bridge
{
    internal sealed class SmuResult
    {
        public string Status;   // SMU.Status name: OK, UNKNOWN_CMD, ...
        public uint[] Args;
    }

    internal sealed class ZsSide : IDisposable
    {
        private static readonly string[] AllowedCommands = new string[]
        {
            "GetPsmMarginSingleCore",
            "GetPBOScalar",
            "GetAllCurveShaperMargins"
        };

        private const string CommandNamespace = "ZenStates.Core.Hardware.Smu.Commands.";

        private Cpu _cpu;
        private readonly bool _pmLimits;

        public string InitError;        // null = Cpu is up
        public string PawnIoState = "missing";   // ok | missing | error

        public ZsSide(bool pmLimits) { _pmLimits = pmLimits; }

        /// <summary>
        /// No hardware, no driver, no Cpu instance: check that the internal command classes reached by reflection
        /// exist in the vendored DLL with the shapes RunGet() assumes. Returns the number of problems.
        /// </summary>
        public static int CheckReflectionShapes(Action<string> emit)
        {
            int bad = 0;
            Assembly asm = typeof(Cpu).Assembly;
            BindingFlags f = BindingFlags.Instance | BindingFlags.Public | BindingFlags.NonPublic;
            Type smu = typeof(Cpu).GetField("smu").FieldType;
            foreach (string name in AllowedCommands)
            {
                Type t = asm.GetType(CommandNamespace + name, false);
                if (t == null) { emit("FAIL command class missing: " + name); bad++; continue; }
                if (t.GetConstructor(f, null, new Type[] { smu }, null) == null) { emit("FAIL " + name + ": no constructor(SMU)"); bad++; continue; }
                Type[] sig = name == "GetPsmMarginSingleCore" ? new Type[] { typeof(uint) } : Type.EmptyTypes;
                MethodInfo m = null;
                try { m = t.GetMethod("Execute", f, null, sig, null); } catch (AmbiguousMatchException) { }
                if (m == null) { emit("FAIL " + name + ": Execute(" + sig.Length + " args) not found"); bad++; continue; }
                Type rt = m.ReturnType;
                FieldInfo st = rt.GetField("status"), ar = rt.GetField("args");
                if (st == null || ar == null || ar.FieldType != typeof(uint[]) || !st.FieldType.IsEnum)
                { emit("FAIL " + name + ": result type lacks status/args fields"); bad++; continue; }
                emit("ok   " + name + ".Execute(" + (sig.Length == 0 ? "" : "uint") + ") -> " + rt.Name + " { " + st.FieldType.Name + " status; uint[] args }");
            }
            foreach (string n in new string[] { "OK", "UNKNOWN_CMD", "FAILED" })
            {
                Type st = typeof(Cpu).Assembly.GetType("ZenStates.Core.SMU+Status", false);
                if (st == null || !Enum.IsDefined(st, n)) { emit("FAIL SMU.Status." + n + " missing"); bad++; }
            }
            if (bad == 0) emit("ok   SMU.Status has OK, UNKNOWN_CMD, FAILED");
            return bad;
        }

        public static string LibraryVersion()
        {
            return typeof(Cpu).Assembly.GetName().Version.ToString();
        }

        public bool Up { get { return _cpu != null && InitError == null; } }

        public void Init()
        {
            try
            {
                Cpu cpu = new Cpu(new CoreOptions());
                _cpu = cpu;
                PawnIoState = "ok";
                if (cpu.InitErrors != null)
                {
                    foreach (Cpu.CpuInitError e in cpu.InitErrors)
                        Program.Log("ZenStates-Core non-fatal init error: " + e);
                }
                Program.Log("ZenStates-Core up: " + cpu.info.cpuName + " / " + cpu.info.codeName + " / SMU " + SmuVersionString());
            }
            catch (Exception ex)
            {
                // The library throws "PawnIO is not installed." before touching anything when the driver is absent.
                PawnIoState = ex.Message.IndexOf("not installed", StringComparison.OrdinalIgnoreCase) >= 0 ? "missing" : "error";
                InitError = ex.GetType().Name + ": " + ex.Message;
                Program.Log("ZenStates-Core init failed: " + ex);
                _cpu = null;
            }
        }

        private void Need()
        {
            if (!Up) throw new BridgeException("ZenStates-Core is not available: " + (InitError ?? "not initialised"), null);
        }

        // ------------------------------------------------------------ hello fields
        public string CpuName() { return Up ? (_cpu.info.cpuName ?? "").Trim() : null; }
        public string CodeName() { return Up ? _cpu.info.codeName.ToString() : null; }
        public int Cores() { return Up ? (int)_cpu.info.topology.cores : 0; }
        public int Ccds() { return Up ? (int)_cpu.info.topology.ccds : 0; }

        public string SmuVersionString()
        {
            if (!Up) return null;
            try
            {
                if (_cpu.systemInfo != null) return _cpu.systemInfo.SmuVersion.ToString();
            }
            catch (Exception) { /* fall through to the raw value */ }
            uint v = _cpu.smu.Version;
            return ((v >> 16) & 0xFF).ToString(CultureInfo.InvariantCulture) + "." +
                   ((v >> 8) & 0xFF).ToString(CultureInfo.InvariantCulture) + "." +
                   (v & 0xFF).ToString(CultureInfo.InvariantCulture);
        }

        // ------------------------------------------------------------ SMU reads with status
        /// <summary>
        /// Run one READ command class through reflection and keep the SMU status the public API hides.
        /// Only Get* classes in AllowedCommands may be named here.
        /// </summary>
        private SmuResult RunGet(string commandClass, params object[] execArgs)
        {
            Need();
            if (Array.IndexOf(AllowedCommands, commandClass) < 0)
                throw new InvalidOperationException("refused: " + commandClass + " is not an allowed read command");

            Type t = typeof(Cpu).Assembly.GetType(CommandNamespace + commandClass, true);
            BindingFlags f = BindingFlags.Instance | BindingFlags.Public | BindingFlags.NonPublic;

            Type[] argTypes = new Type[execArgs.Length];
            for (int i = 0; i < execArgs.Length; i++) argTypes[i] = execArgs[i].GetType();

            object cmd = Activator.CreateInstance(t, f, null, new object[] { _cpu.smu }, null);
            MethodInfo exec = t.GetMethod("Execute", f, null, argTypes, null);
            if (exec == null) throw new InvalidOperationException(commandClass + ".Execute has an unexpected signature");

            object res;
            try { res = exec.Invoke(cmd, execArgs); }
            catch (TargetInvocationException tie) { throw new BridgeException(commandClass + " threw " + tie.InnerException.GetType().Name + ": " + tie.InnerException.Message, null); }

            Type rt = res.GetType();
            SmuResult r = new SmuResult();
            r.Status = rt.GetField("status").GetValue(res).ToString();
            r.Args = (uint[])rt.GetField("args").GetValue(res);
            return r;
        }

        private uint CoreMask(int core, int cores, int ccds)
        {
            // Proven path (shaper-read.ps1 on this 9950X): ccd = core / 8, MakeCoreMask(core, ccd, 0).
            // Valid only when every CCD has all 8 cores enabled.
            if (ccds > 0 && cores == ccds * 8)
                return _cpu.MakeCoreMask((uint)core, (uint)(core / 8), 0);

            uint? m = _cpu.MakeCoreMaskForLogicalCore(core);
            if (!m.HasValue)
                throw new BridgeException("Unsupported: this CPU has disabled cores and no APOB core map was found, cannot address core " + core, null);
            return m.Value;
        }

        public object Probe()
        {
            JObj statuses = new JObj();
            bool co = false, pbo = false, shaper = false;

            if (!Up)
            {
                statuses.Add("ZenStatesCore", "UNAVAILABLE: " + (InitError ?? "not initialised"));
            }
            else
            {
                int cores = Cores(), ccds = Ccds();
                try
                {
                    SmuResult r = RunGet("GetPsmMarginSingleCore", CoreMask(0, cores, ccds));
                    statuses.Add("GetDldoPsmMargin", r.Status);
                    co = r.Status == "OK";
                }
                catch (BridgeException be) { statuses.Add("GetDldoPsmMargin", "ERROR: " + be.Message); }

                try
                {
                    SmuResult r = RunGet("GetPBOScalar");
                    statuses.Add("GetPBOScalar", r.Status);
                    pbo = r.Status == "OK";
                }
                catch (BridgeException be) { statuses.Add("GetPBOScalar", "ERROR: " + be.Message); }

                try
                {
                    SmuResult r = RunGet("GetAllCurveShaperMargins");
                    statuses.Add("GetAllCurveShaperMargins", r.Status);
                    shaper = r.Status == "OK";   // status only; an OK read of all zero words is still refused at read time
                }
                catch (BridgeException be) { statuses.Add("GetAllCurveShaperMargins", "ERROR: " + be.Message); }
            }

            JObj p = new JObj();
            p.Add("co_read", co).Add("pbo_read", pbo).Add("shaper_read", shaper).Add("statuses", statuses);
            return p;
        }

        // ------------------------------------------------------------ co_read
        public object CoRead()
        {
            Need();
            int cores = Cores(), ccds = Ccds();
            if (cores <= 0 || ccds <= 0) throw new BridgeException("CPU topology unknown (cores=" + cores + ", ccds=" + ccds + ")", null);

            List<object> co = new List<object>();
            for (int c = 0; c < cores; c++)
            {
                SmuResult r = RunGet("GetPsmMarginSingleCore", CoreMask(c, cores, ccds));
                if (r.Status != "OK")
                    throw new BridgeException("Unsupported: SMU GetDldoPsmMargin answered " + r.Status + " for core " + c, r.Status);

                // Same decode as the proven prototype: low 16 bits, two's complement.
                int v = (int)(r.Args[0] & 0xFFFF);
                if (v >= 0x8000) v -= 0x10000;
                if (v < -200 || v > 200)
                    throw new BridgeException("Curve Optimizer value out of range for core " + c + ": raw 0x" + r.Args[0].ToString("X8", CultureInfo.InvariantCulture), r.Status);
                co.Add(v);
            }
            return new JObj().Add("co", co);
        }

        // ------------------------------------------------------------ pbo_read
        private static bool Plausible(double v, double lo, double hi) { return !double.IsNaN(v) && !double.IsInfinity(v) && v > lo && v <= hi; }

        public object PboRead()
        {
            Need();
            object scalar = null, ppt = null, tdc = null, edc = null, tctl = null;
            string scalarStatus;

            SmuResult s = RunGet("GetPBOScalar");
            scalarStatus = s.Status;
            if (s.Status == "OK")
            {
                float f = BitConverter.ToSingle(BitConverter.GetBytes(s.Args[0]), 0);
                if (f >= 1.0f && f <= 10.0f) scalar = Math.Round((double)f, 3);
                else Program.Log("PBO scalar word 0x" + s.Args[0].ToString("X8", CultureInfo.InvariantCulture) + " decodes to " + f + ", outside 1..10; reported as null");
            }

            // boost_override_mhz is NOT readable: GetBoostLimitFrequency returns the effective max boost clock, not the BIOS override offset.
            // ppt_w / tdc_a / edc_a / tctl_max_c have no verified live source on Zen 5 (GetPboFusedLimits returns the fused DEFAULTS, not
            // the BIOS-set limits). --pm-limits reads the PM table header as a candidate; see bridge/REAL-CHECK.md step 6.
            if (_pmLimits)
            {
                try
                {
                    float[] t = _cpu.RyzenSmu.GetPmTable();
                    Program.Log("PM table version 0x" + _cpu.RyzenSmu.PmTableVersion.ToString("X", CultureInfo.InvariantCulture) + ", " + (t == null ? 0 : t.Length) + " floats (--pm-limits)");
                    if (t != null && t.Length >= 10)
                    {
                        // Layout used by ryzen_smu/ZenTimings-style tools for Zen 3/4 tables: [0]=PPT limit [2]=TDC limit [4]=THM limit [8]=EDC limit.
                        // UNVERIFIED for Granite Ridge table 0x620205/0x620105.
                        if (Plausible(t[0], 0, 2000)) ppt = Math.Round((double)t[0], 3);
                        if (Plausible(t[2], 0, 2000)) tdc = Math.Round((double)t[2], 3);
                        if (Plausible(t[8], 0, 2000)) edc = Math.Round((double)t[8], 3);
                        if (Plausible(t[4], 40, 130)) tctl = Math.Round((double)t[4], 3);
                    }
                }
                catch (Exception ex) { Program.Log("--pm-limits read failed: " + ex.Message); }
            }

            if (scalar == null && ppt == null && tdc == null && edc == null && tctl == null)
                throw new BridgeException("Unsupported: GetPBOScalar answered " + scalarStatus + " and no other PBO source is available", scalarStatus);

            JObj p = new JObj();
            p.Add("ppt_w", ppt).Add("tdc_a", tdc).Add("edc_a", edc).Add("scalar", scalar).Add("tctl_max_c", tctl).Add("boost_override_mhz", null);
            return p;
        }

        // ------------------------------------------------------------ shaper_read
        public object ShaperRead()
        {
            Need();
            SmuResult r = RunGet("GetAllCurveShaperMargins");
            if (r.Status != "OK")
            {
                uint msg = _cpu.smu.Rsmu.SMU_MSG_GetCurveShaperMargin;
                // The public GetAllCurveShaperMargins() returns zeros in this case. Those zeros are NEVER reported as values.
                throw new BridgeException("Unsupported: SMU 0x" + msg.ToString("X2", CultureInfo.InvariantCulture) + " answered " + r.Status +
                                          " on SMU " + SmuVersionString(), r.Status);
            }
            if (r.Args == null || r.Args.Length < 5)
                throw new BridgeException("Shaper read returned fewer than 5 words", r.Status);

            // Decode per ZenStates-Core's own comment and the shaper-read.ps1 prototype (UNVERIFIED on real firmware:
            // SMU 98.82.0 answers UNKNOWN_CMD): word i = tier i = high<<24 | med<<16 | low<<8 | flag<<7 | tier.
            // Rows Min,Low,Med,High,Max; columns lowT, medT, highT.
            List<object> grid = new List<object>();
            for (int i = 0; i < 5; i++)
            {
                uint w = r.Args[i];
                int tier = (int)(w & 0x7F);
                bool flag = ((w >> 7) & 1) == 1;
                int lo = (sbyte)(byte)((w >> 8) & 0xFF);
                int md = (sbyte)(byte)((w >> 16) & 0xFF);
                int hi = (sbyte)(byte)((w >> 24) & 0xFF);
                if (tier != i)
                    throw new BridgeException("Shaper decode mismatch: word " + i + " = 0x" + w.ToString("X8", CultureInfo.InvariantCulture) + " carries tier " + tier, r.Status);
                if (!flag && (lo != 0 || md != 0 || hi != 0))
                    throw new BridgeException("Shaper decode unverified: flag bit clear but margins non-zero in word " + i, r.Status);

                List<object> row = new List<object>();
                int[] vals = new int[] { lo, md, hi };
                foreach (int v in vals)
                {
                    JObj cell = new JObj();
                    if (flag) cell.Add("state", "enabled").Add("value", v);
                    else cell.Add("state", "auto");
                    row.Add(cell);
                }
                grid.Add(row);
            }
            return grid;
        }

        public void Dispose()
        {
            if (_cpu != null)
            {
                try { _cpu.Dispose(); } catch (Exception ex) { Program.Log("Cpu.Dispose: " + ex.Message); }
                _cpu = null;
            }
        }
    }
}
