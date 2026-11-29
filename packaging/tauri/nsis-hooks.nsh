; Entropy (Tauri) NSIS installer hooks, wired in by crates/entropy-tauri/tauri.conf.json
; (bundle.windows.nsis.installerHooks; tauri-cli 2.12.6 `!include`s this file before its own
; definitions and runs NSIS_HOOK_PREINSTALL at the start of Section Install, before any file,
; shortcut or registry value is written).
;
; WebView2 policy: this installer bundles no WebView2 bootstrapper and no browser runtime and
; never downloads one (bundle.windows.webviewInstallMode is "skip", which makes Tauri's own
; WebView2 section a no-op). The runtime is a prerequisite. Without this hook "skip" would
; install a launcher that cannot open any window, so the install stops here with an explicit
; message instead.
;
; Detection follows Microsoft's documented rule for the Evergreen runtime: the `pv` (REG_SZ)
; value of the EdgeUpdate client {F3017226-FE2A-4295-8BDF-00C3A9A7E4C5} must exist and be neither
; empty nor 0.0.0.0, in at least one of the per-machine or per-user keys. A key without a usable
; `pv` does not count. Both registry views are probed explicitly (SetRegView) so the result does
; not depend on which view the installer process starts in:
;   HKLM 64-bit view  SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{GUID}   (HKLM32 data; where the
;                     64-bit-OS runtime registers)
;   HKLM 64-bit view  SOFTWARE\Microsoft\EdgeUpdate\Clients\{GUID}               (HKLM64 data)
;   HKLM 32-bit view  SOFTWARE\Microsoft\EdgeUpdate\Clients\{GUID}               (32-bit Windows)
;   HKCU 64/32 view   Software\Microsoft\EdgeUpdate\Clients\{GUID}               (per-user runtime)
; The view is restored to NSIS's default (32-bit) afterwards; the pinned Tauri template never
; calls SetRegView itself.
;
; Silent installs (/S) skip the message box and fail through Abort (NSIS exit code 2).

!macro ENTROPY_WEBVIEW2_PROBE VIEW ROOT SUBKEY
  ${If} $1 == ""
    SetRegView ${VIEW}
    ReadRegStr $2 ${ROOT} "${SUBKEY}" "pv"
    ${If} $2 != ""
    ${AndIf} $2 != "0.0.0.0"
      StrCpy $1 $2
    ${EndIf}
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREINSTALL
  Push $1
  Push $2
  StrCpy $1 ""
  !insertmacro ENTROPY_WEBVIEW2_PROBE 64 HKLM "SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"
  !insertmacro ENTROPY_WEBVIEW2_PROBE 64 HKLM "SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"
  !insertmacro ENTROPY_WEBVIEW2_PROBE 32 HKLM "SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"
  !insertmacro ENTROPY_WEBVIEW2_PROBE 64 HKCU "Software\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"
  !insertmacro ENTROPY_WEBVIEW2_PROBE 32 HKCU "Software\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"
  SetRegView 32
  ${If} $1 == ""
    ; SetOutPath at the top of this section created $INSTDIR; remove it again if it is empty.
    RMDir "$INSTDIR"
    MessageBox MB_OK|MB_ICONSTOP "Entropy needs the Microsoft Edge WebView2 Runtime, which is not installed on this computer.$\r$\n$\r$\nInstall the WebView2 Runtime from Microsoft first, then run this installer again. Entropy never downloads it for you.$\r$\n$\r$\nNo Entropy files were installed." /SD IDOK
    Abort "The Microsoft Edge WebView2 Runtime is not installed; no Entropy files were installed."
  ${EndIf}
  Pop $2
  Pop $1
!macroend
