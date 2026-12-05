; DownloadTurbo NSIS installer hooks.
;
; POSTINSTALL: write machine-wide force-install policies (falls back to
;   HKCU when the install is per-user and unelevated).
; PREUNINSTALL: run before files are deleted — nukes policies, manifests,
;   registry keys, app data and .tdl-* residues.

!macro NSIS_HOOK_POSTINSTALL
  nsExec::ExecToLog '"$INSTDIR\downloadturbo.exe" --install-policies'
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  nsExec::ExecToLog '"$INSTDIR\downloadturbo.exe" --uninstall-hook'
!macroend
