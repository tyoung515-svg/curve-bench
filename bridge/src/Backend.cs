using System;

namespace CurveBench.Bridge
{
    /// <summary>
    /// A command failed in an expected way. Becomes {"id":..,"ok":false,"error":Message,"status":Status}.
    /// Status is the SMU status string when there is one (e.g. UNKNOWN_CMD), else null (field omitted).
    /// </summary>
    internal sealed class BridgeException : Exception
    {
        public readonly string Status;
        public BridgeException(string message, string status) : base(message) { Status = status; }
        public BridgeException(string message) : base(message) { Status = null; }
    }

    /// <summary>
    /// What the protocol layer needs. Every method returns a JSON-serialisable tree (JObj / lists / primitives)
    /// that is exactly the "result" of the CONTRACTS.md table, or throws BridgeException.
    /// There is deliberately no method that writes anything to hardware.
    /// </summary>
    internal interface IBackend : IDisposable
    {
        object Hello();
        object Probe();
        object Sensors();
        object CoRead();
        object PboRead();
        object ShaperRead();
        /// <summary>The bridge command `status`: PawnIO state and HWiNFO's shared memory, for the status lamps. No hardware access.</summary>
        object Status();
    }
}
