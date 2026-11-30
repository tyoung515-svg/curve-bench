// --selftest-load: proves the vendored libraries can be loaded next to the exe and that the members the real
// backend depends on exist. It loads assemblies and reads their metadata only: no Cpu or Computer object is
// created, no driver is opened, no hardware is touched, no elevation is needed.
using System;
using System.Collections.Generic;
using System.Reflection;

namespace CurveBench.Bridge
{
    internal static class LoadSelfTest
    {
        public static int Run(Action<string> emit)
        {
            int bad = 0;
            string[] libs = new string[] { "ZenStates-Core", "LibreHardwareMonitorLib" };
            foreach (string lib in libs)
            {
                Assembly a;
                try { a = Assembly.Load(lib); }
                catch (Exception ex) { emit("FAIL cannot load " + lib + ": " + ex.Message); bad++; continue; }
                emit("ok   loaded " + a.GetName().Name + " " + a.GetName().Version + " from " + a.Location);

                try { a.GetTypes(); emit("ok   " + lib + ": all types resolve"); }
                catch (ReflectionTypeLoadException rtle)
                {
                    bad++;
                    emit("FAIL " + lib + ": " + rtle.LoaderExceptions.Length + " type load problem(s)");
                    foreach (Exception le in rtle.LoaderExceptions) emit("     " + le.Message);
                }

                // Follow the references of everything that was loaded from our own folder (the vendored DLLs), transitively.
                string appDir = AppDomain.CurrentDomain.BaseDirectory;
                HashSet<string> seen = new HashSet<string>();
                Queue<Assembly> queue = new Queue<Assembly>();
                queue.Enqueue(a);
                int count = 0;
                while (queue.Count > 0)
                {
                    Assembly cur = queue.Dequeue();
                    foreach (AssemblyName dep in cur.GetReferencedAssemblies())
                    {
                        if (!seen.Add(dep.FullName)) continue;
                        try
                        {
                            Assembly d = Assembly.Load(dep);
                            count++;
                            if (!string.IsNullOrEmpty(d.Location) && d.Location.StartsWith(appDir, StringComparison.OrdinalIgnoreCase)) queue.Enqueue(d);
                        }
                        catch (Exception ex) { bad++; emit("FAIL " + cur.GetName().Name + " needs " + dep.FullName + ": " + ex.Message); }
                    }
                }
                emit("ok   " + lib + ": " + count + " referenced assemblies (transitively through the vendored DLLs) all load");
            }

            bad += ZsSide.CheckReflectionShapes(emit);
            emit(bad == 0 ? "selftest-load: PASS" : "selftest-load: FAIL (" + bad + " problem(s))");
            return bad == 0 ? 0 : 1;
        }
    }
}
