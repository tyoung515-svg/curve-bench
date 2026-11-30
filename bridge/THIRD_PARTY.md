# Third-party code in `bridge/`

cb-bridge (GPL-3.0-or-later, like the rest of Curve Bench) links the libraries below. Binaries are vendored under
`bridge/lib/` so the build needs no NuGet and no network. Download folders (`bridge/third_party/dl/`) are git-ignored.

| Component | Version | Licence | Where in repo | SHA-256 of the vendored file |
|---|---|---|---|---|
| ZenStates-Core (`ZenStates-Core.dll`) | 1.93.770.0 (from SMU Debug Tool 1.44, upstream https://github.com/irusanov/ZenStates-Core) | GPL-3.0 (GitHub reports `GPL-3.0`; the vendored `LICENSE` is the plain GPL-3 text) | `lib/zenstates/` + `LICENSE` | `8c3d713312a3cff6d9dbab4323fe9457a3e083bb03c3a3bf3c02c3d39bcd0302` |
| LibreHardwareMonitorLib | 0.9.6 (net472, `runtimes/win-x64`) | MPL-2.0 | `lib/lhm/` + `LICENSE-MPL-2.0.txt` | `6ebc194316536ba61af5be24508ad9fcbb2ecc685e716c12e787c79530f66bf0` |
| DiskInfoToolkit | 1.1.2 (net472) | MPL-2.0 | `lib/lhm/` | `1acbf51b3c10c51c986cf43021680d34a2e38d9a5ba652bcfa9a1b5f7fc09800` |
| RAMSPDToolkit-NDD | 1.4.2 (net472) | MPL-2.0 | `lib/lhm/` | `b6882354c7c8ec186617e421507743dbfae09c5c1fc24cef76a1d0c0c26651de` |
| BlackSharp.Core | 1.0.7 (net472) | MPL-2.0 | `lib/lhm/` | `cafb93afcc8d8a367e21f619673d05c06887d8964867fed1371f02ded1cd3e23` |
| HidSharp | 2.6.4 (net35) | Apache-2.0 | `lib/lhm/` + `LICENSE-HidSharp-Apache-2.0.txt` | `d86690efde30ea9179f669320f39148853793b743a98b531afeaf30598e22f54` |
| System.Memory | 4.6.3 (net462) | MIT | `lib/lhm/` + `LICENSE-dotnet-MIT.txt` | `d5e8e4866f9cfa66f7765660f84b210198893e55335487afe5ebda342c0e913d` |
| System.Buffers | 4.6.1 (net462) | MIT | `lib/lhm/` | `2d78d770c9cb997199154ae8c018b9f1d1efbc86729f7264dde6dbad2a12cac3` |
| System.Numerics.Vectors | 4.6.1 (net462) | MIT | `lib/lhm/` | `20c2fa81b8c70d651099d762954f285fd4f942e63b2d7217c145dab8d4b2f4c9` |
| System.Runtime.CompilerServices.Unsafe | 6.1.2 (net462) | MIT | `lib/lhm/` | `08cbd7278b66f1e68425a82d4b97181a4130d93e3dd91831407aba7212ccdacf` |

## Where each file came from

- `ZenStates-Core.dll` and its `LICENSE`: copied unchanged from the SMU Debug Tool 1.44 release (the copy the PowerShell prototypes already used).
- LibreHardwareMonitorLib 0.9.6 is the newest stable release on nuget.org on 2026-11-30 (0.9.7 exists only as `-pre` builds).
  Package `librehardwaremonitorlib.0.9.6.nupkg`, SHA-256 `60db5e0d9135f4658b385cae139d3b9eaeac0a8e867d322d20b5dbe4c4039197`,
  repository commit `3d331e3370efb858411f19511373eff65a218701`. The licence text in `lib/lhm/LICENSE-MPL-2.0.txt` is that commit's `LICENSE` file.
- Its runtime dependencies for .NET Framework, each from its own nuget.org package: DiskInfoToolkit 1.1.2, RAMSPDToolkit-NDD 1.4.2, HidSharp 2.6.4,
  BlackSharp.Core 1.0.7, System.Memory 4.6.3 (+ System.Buffers 4.6.1, System.Numerics.Vectors 4.6.1, System.Runtime.CompilerServices.Unsafe 6.1.2).
  The NuGet `System.Management` and `System.Threading.AccessControl` packages are NOT needed: the net472 build of LibreHardwareMonitorLib binds to the
  in-box `System.Management` 4.0.0.0 (verified from the assembly references). `LICENSE-dotnet-MIT.txt` is the .NET runtime licence text (v8.0.0 `LICENSE.TXT`)
  that covers the four System.* packages.
- No `bindingRedirect` is needed: every vendored System.* assembly has exactly the version LibreHardwareMonitorLib and DiskInfoToolkit reference
  (System.Memory 4.0.5.0, System.Buffers 4.0.5.0, System.Numerics.Vectors 4.1.6.0, Unsafe 6.0.3.0).

## Driver (not vendored)

Both libraries talk to hardware through the **PawnIO** kernel driver (`\\?\GLOBALROOT\Device\PawnIO`, installed system-wide, signed, by namazso).
This repo does not contain it. Both DLLs embed their own PawnIO module binaries (`*.bin` resources: `ZenStates-Core.dll` has AMDFamily17, LpcIO, RyzenSMU, SmbusPIIX4;
`LibreHardwareMonitorLib.dll` has AMDFamily0F, AMDFamily10, AMDFamily17, IntelMSR, IsaBridgeEC, LpcACPIEC, LpcCrOSEC, LpcIO, RyzenSMU, SmbusI801,
SmbusNCT6793, SmbusPIIX4; the names were read from each assembly's resource table). The modules are the PawnIO.Modules project
(https://github.com/namazso/PawnIO.Modules, LGPL-2.1-or-later in its file headers, `COPYING` is the LGPL-2.1 text). That text is in
`lib/lhm/LICENSE-LGPL-2.1-PawnIO-Modules.txt`. The binaries are unmodified and travel inside the unmodified upstream DLLs; that they were built from that
repository is taken from the upstream projects' own statements and resource names, not verified byte for byte.
