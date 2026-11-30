; Curve Bench: NSIS installer hooks for the Tauri 2 bundler.
;
; Wired in through `bundle.windows.nsis.installerHooks` (see packaging/tauri-bundle.json). Tauri expands these four macros
; inside its own installer script, where $INSTDIR is the install folder (Program Files\Curve Bench for a per-machine install).
; The files benchd.exe and cb-bridge\ arrive in $INSTDIR through `bundle.resources`; packaging/stage.ps1 assembles them.
;
; What the hooks do:
;   PREINSTALL    an older helper may be running and holding benchd.exe: stop and unregister it (its data folder is kept).
;   POSTINSTALL   check for PawnIO and point the user at the official download when it is missing (never bundled, never
;                 silently installed: packaging/PAWNIO.md says why), then register the CurveBench service with `benchd install`.
;   PREUNINSTALL  stop and unregister the service.
;   POSTUNINSTALL nothing: %ProgramData%\CurveBench (ledger, recipes, stats, owner.sid) is kept, and PawnIO is shared with other
;                 programs, so it is left alone.
;
; The installer must run elevated (installMode perMachine): registering a service and creating the data folder with an
; Administrators-only ACL both need it. `benchd install` records the SID of the user running the installer as the pipe owner.

!include "LogicLib.nsh"

!define CB_PAWNIO_UNINSTALL_KEY "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\PawnIO"
!define CB_PAWNIO_URL "https://pawnio.eu"

!macro NSIS_HOOK_PREINSTALL
  ${If} ${FileExists} "$INSTDIR\benchd.exe"
    DetailPrint "Stopping the previous Curve Bench helper"
    nsExec::ExecToLog '"$INSTDIR\benchd.exe" uninstall'
    Pop $0
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ; 1. The hardware driver. PawnIO registers itself under this uninstall key (64-bit view).
  SetRegView 64
  ReadRegStr $0 HKLM "${CB_PAWNIO_UNINSTALL_KEY}" "DisplayVersion"
  ${If} $0 == ""
    DetailPrint "PawnIO is not installed"
    MessageBox MB_YESNO|MB_ICONINFORMATION "Curve Bench reads CPU and board sensors through the PawnIO driver, which is not installed on this PC.$\r$\n$\r$\nOpen the official PawnIO download page now? You can also install it later (it is a separate program by namazso). Until then Curve Bench shows sensors as unavailable." /SD IDNO IDNO cb_skip_pawnio
      ExecShell "open" "${CB_PAWNIO_URL}"
    cb_skip_pawnio:
  ${Else}
    DetailPrint "PawnIO $0 found"
  ${EndIf}

  ; 2. The helper service.
  ${IfNot} ${FileExists} "$INSTDIR\benchd.exe"
    MessageBox MB_OK|MB_ICONSTOP "benchd.exe is missing from the install folder, so the Curve Bench helper service was not registered. Reinstall Curve Bench." /SD IDOK
    Goto cb_post_done
  ${EndIf}
  DetailPrint "Registering the Curve Bench helper service"
  nsExec::ExecToLog '"$INSTDIR\benchd.exe" install'
  Pop $0
  ${If} $0 != 0
    MessageBox MB_OK|MB_ICONEXCLAMATION "The Curve Bench helper service could not be registered (exit code $0). Curve Bench will start but cannot read the hardware. Run the installer again as an administrator, or run 'benchd.exe install' from an elevated prompt." /SD IDOK
  ${EndIf}
  cb_post_done:
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  DetailPrint "Removing the Curve Bench helper service"
  nsExec::ExecToLog '"$INSTDIR\benchd.exe" uninstall'
  Pop $0
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ; Deliberately empty. See the header.
!macroend
