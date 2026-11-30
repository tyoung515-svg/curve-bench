// LibreHardwareMonitorLib side of the real backend. READ ONLY.
//
// LibreHardwareMonitorLib members this file uses (the complete list; the report repeats it):
//   new Computer { IsCpuEnabled, IsGpuEnabled, IsMemoryEnabled, IsMotherboardEnabled, IsStorageEnabled }
//   Computer.Open(), Computer.Close(), Computer.Hardware
//   IHardware.Update(), .HardwareType, .Name, .Identifier, .Sensors, .SubHardware
//   ISensor.Name, .SensorType, .Identifier, .Index, .Value
// Never referenced: ISensor.Control, IControl.*, SetSoftware, SetDefault, any fan or power control.
// Controllers (USB HID fan/pump controllers), network, PSU and battery categories stay disabled.
using System;
using System.Collections.Generic;
using LibreHardwareMonitor.Hardware;

namespace CurveBench.Bridge
{
    internal sealed class LhmSide : IDisposable
    {
        private Computer _computer;
        private readonly HashSet<string> _warned = new HashSet<string>();

        public string InitError;   // null = LHM is up

        public static string LibraryVersion()
        {
            return typeof(Computer).Assembly.GetName().Version.ToString();
        }

        public bool Up { get { return _computer != null && InitError == null; } }

        public void Init()
        {
            try
            {
                Computer c = new Computer();
                c.IsCpuEnabled = true;
                c.IsGpuEnabled = true;
                c.IsMemoryEnabled = true;
                c.IsMotherboardEnabled = true;
                c.IsStorageEnabled = true;
                c.Open();
                _computer = c;
                Program.Log("LibreHardwareMonitorLib up: " + c.Hardware.Count + " top-level hardware item(s)");
            }
            catch (Exception ex)
            {
                InitError = ex.GetType().Name + ": " + ex.Message;
                Program.Log("LibreHardwareMonitorLib init failed: " + ex);
                _computer = null;
            }
        }

        /// <summary>Update every device and return all sensors that currently have a finite value.</summary>
        public List<RawSensor> Collect()
        {
            if (!Up) throw new BridgeException("LibreHardwareMonitorLib is not available: " + (InitError ?? "not initialised"), null);
            List<RawSensor> list = new List<RawSensor>();
            foreach (IHardware hw in _computer.Hardware) Walk(hw, list);
            return list;
        }

        private void Walk(IHardware hw, List<RawSensor> list)
        {
            string hwId = hw.Identifier.ToString();
            try { hw.Update(); }
            catch (Exception ex)
            {
                if (_warned.Add("update:" + hwId)) Program.Log("Update failed for " + hw.Name + " (" + hwId + "): " + ex.Message);
            }

            string hwKind = hw.HardwareType.ToString();
            foreach (ISensor s in hw.Sensors)
            {
                float? v = s.Value;
                if (!v.HasValue) continue;                                   // absent, never 0
                double d = v.Value;
                if (double.IsNaN(d) || double.IsInfinity(d)) continue;

                RawSensor r = new RawSensor();
                r.HwKind = hwKind;
                r.HwName = hw.Name;
                r.HwId = hwId;
                r.Name = s.Name;
                r.Type = s.SensorType.ToString();
                r.Id = s.Identifier.ToString();
                r.Index = s.Index;
                r.Value = d;
                list.Add(r);
            }

            foreach (IHardware sub in hw.SubHardware) Walk(sub, list);
        }

        public void Dispose()
        {
            if (_computer != null)
            {
                try { _computer.Close(); } catch (Exception ex) { Program.Log("Computer.Close: " + ex.Message); }
                _computer = null;
            }
        }
    }
}
