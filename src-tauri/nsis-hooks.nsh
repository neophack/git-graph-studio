; Module 15 — Build & Release Pipeline.
; The `ggs` command-line launcher (VS Code's `code` equivalent): the bundled
; binary is named ggs (see `mainBinaryName` in tauri.conf.json), so making the
; command reachable from any terminal only needs the install directory on the
; user's PATH. The deb/rpm packages get /usr/bin/ggs for free. The NSIS hooks
; DO NOT write PATH: an NSIS ReadRegStr is string-length limited, and a user
; PATH past that limit once read back empty — the hook's "Path was empty"
; branch then wrote the install directory alone, wiping the variable
; (2026-09-23). `cmd_assoc::user_path_apply` appends the install directory
; idempotently at every boot instead, with no length limit; only HKCU is
; written — per-user, correct even when the app itself was installed
; per-machine. The uninstaller below still deletes the entry, but only when
; the value is exactly the install directory (the empty shell a fresh install
; leaves) — never by rewriting a multi-entry PATH through NSIS string space.

; WordReplace comes from WordFunc.nsh, included by Tauri's installer.nsi
; before this file. The hook macros are included BEFORE Tauri's own defines
; ("a hook can only use what is already defined"), so the process names below
; are hardcoded — keep them in step with `mainBinaryName` in tauri.conf.json
; and prepare.mjs's staged sidecars (ggs-node, ggs-bash on Windows,
; ggs-config).

!macro NSIS_HOOK_PREINSTALL
  ; The install directory carries four executables (ggs, ggs-node, ggs-bash,
  ; ggs-config) and every one of them is a file this installer overwrites.
  ; Tauri's own running-app check names only the main binary, so a lingering
  ; sidecar locks its file and the copy fails with "Error opening file for
  ; writing" (2026-11-21, ggs-node.exe: the extension backends this instance
  ; spawned outliving it — the app-update's exit races their stop, and a
  ; crashed window leaves them orphaned; a GGS Bash terminal locks
  ; ggs-bash.exe the same way). End this user's copies before the copies run.
  ; The ~/.ggs/shell/bash.exe copy is a different image name and is never
  ; touched; no /T beside the two /FI filters — that pair hangs taskkill
  ; forever when nothing matches (2026-10-12).
  ReadEnvStr $R7 USERNAME
  nsExec::Exec /TIMEOUT=5000 'taskkill /F /FI "IMAGENAME eq ggs-node.exe" /FI "USERNAME eq $R7"'
  Pop $R6
  nsExec::Exec /TIMEOUT=5000 'taskkill /F /FI "IMAGENAME eq ggs-bash.exe" /FI "USERNAME eq $R7"'
  Pop $R6
  nsExec::Exec /TIMEOUT=5000 'taskkill /F /FI "IMAGENAME eq ggs-config.exe" /FI "USERNAME eq $R7"'
  Pop $R6
  Sleep 500
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ; PATH is deliberately untouched here — see the module comment. The app's
  ; boot pass (`cmd_assoc::user_path_apply`) appends the install directory
  ; idempotently, without NSIS's string-length read limits.
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ; The same lingering sidecars that block the installer's copies block the
  ; uninstaller's deletions — NSIS Delete fails silently on a locked file and
  ; leaves it behind. End this user's copies first (the same kills the
  ; PREINSTALL hook runs; see its comment for why they exist).
  ReadEnvStr $R7 USERNAME
  nsExec::Exec /TIMEOUT=5000 'taskkill /F /FI "IMAGENAME eq ggs-node.exe" /FI "USERNAME eq $R7"'
  Pop $R6
  nsExec::Exec /TIMEOUT=5000 'taskkill /F /FI "IMAGENAME eq ggs-bash.exe" /FI "USERNAME eq $R7"'
  Pop $R6
  nsExec::Exec /TIMEOUT=5000 'taskkill /F /FI "IMAGENAME eq ggs-config.exe" /FI "USERNAME eq $R7"'
  Pop $R6
  Sleep 500
  ; The File Associations service (cmd_assoc) writes per-user ProgIds and the
  ; RegisteredApplications entry under HKCU; the installer never owns them, so the
  ; uninstaller removes them here - a leftover would leave "Git Graph Studio" in
  ; Default Apps pointing at a deleted executable.
  DeleteRegValue HKCU "Software\RegisteredApplications" "Git Graph Studio"
  DeleteRegKey HKCU "Software\Git Graph Studio"
  DeleteRegValue HKCU "Software\Classes\.blf" "GGS.blf.1"
  DeleteRegValue HKCU "Software\Classes\.asc" "GGS.asc.1"
  DeleteRegValue HKCU "Software\Classes\.dbc" "GGS.dbc.1"
  DeleteRegValue HKCU "Software\Classes\.ggx" "GGS.ggx.1"
  DeleteRegValue HKCU "Software\Classes\.bin" "GGS.bin.1"
  DeleteRegValue HKCU "Software\Classes\.hex" "GGS.hex.1"
  DeleteRegValue HKCU "Software\Classes\.dmp" "GGS.dmp.1"
  DeleteRegValue HKCU "Software\Classes\.mdmp" "GGS.mdmp.1"
  DeleteRegValue HKCU "Software\Classes\.elf" "GGS.elf.1"
  DeleteRegValue HKCU "Software\Classes\.axf" "GGS.axf.1"
  DeleteRegValue HKCU "Software\Classes\.map" "GGS.map.1"
  DeleteRegValue HKCU "Software\Classes\.dts" "GGS.dts.1"
  DeleteRegValue HKCU "Software\Classes\.dtsi" "GGS.dtsi.1"
  DeleteRegValue HKCU "Software\Classes\.dtb" "GGS.dtb.1"
  DeleteRegValue HKCU "Software\Classes\.ihex" "GGS.ihex.1"
  DeleteRegValue HKCU "Software\Classes\.srec" "GGS.srec.1"
  DeleteRegValue HKCU "Software\Classes\.s19" "GGS.s19.1"
  DeleteRegValue HKCU "Software\Classes\.s28" "GGS.s28.1"
  DeleteRegValue HKCU "Software\Classes\.s37" "GGS.s37.1"
  DeleteRegValue HKCU "Software\Classes\.mot" "GGS.mot.1"
  DeleteRegValue HKCU "Software\Classes\.uf2" "GGS.uf2.1"
  DeleteRegValue HKCU "Software\Classes\.svd" "GGS.svd.1"
  DeleteRegValue HKCU "Software\Classes\.config" "GGS.config.1"
  DeleteRegValue HKCU "Software\Classes\.kconfig" "GGS.kconfig.1"
  DeleteRegValue HKCU "Software\Classes\.defconfig" "GGS.defconfig.1"
  DeleteRegValue HKCU "Software\Classes\.itb" "GGS.itb.1"
  DeleteRegValue HKCU "Software\Classes\.its" "GGS.its.1"
  DeleteRegValue HKCU "Software\Classes\.mf4" "GGS.mf4.1"
  DeleteRegValue HKCU "Software\Classes\.mdf" "GGS.mdf.1"
  DeleteRegValue HKCU "Software\Classes\.a2l" "GGS.a2l.1"
  DeleteRegValue HKCU "Software\Classes\.pcap" "GGS.pcap.1"
  DeleteRegValue HKCU "Software\Classes\.pcapng" "GGS.pcapng.1"
  DeleteRegValue HKCU "Software\Classes\.cap" "GGS.cap.1"
  DeleteRegKey /ifempty HKCU "Software\Classes\.blf"
  DeleteRegKey /ifempty HKCU "Software\Classes\.asc"
  DeleteRegKey /ifempty HKCU "Software\Classes\.dbc"
  DeleteRegKey /ifempty HKCU "Software\Classes\.ggx"
  DeleteRegKey /ifempty HKCU "Software\Classes\.bin"
  DeleteRegKey /ifempty HKCU "Software\Classes\.hex"
  DeleteRegKey /ifempty HKCU "Software\Classes\.dmp"
  DeleteRegKey /ifempty HKCU "Software\Classes\.mdmp"
  DeleteRegKey /ifempty HKCU "Software\Classes\.elf"
  DeleteRegKey /ifempty HKCU "Software\Classes\.axf"
  DeleteRegKey /ifempty HKCU "Software\Classes\.map"
  DeleteRegKey /ifempty HKCU "Software\Classes\.dts"
  DeleteRegKey /ifempty HKCU "Software\Classes\.dtsi"
  DeleteRegKey /ifempty HKCU "Software\Classes\.dtb"
  DeleteRegKey /ifempty HKCU "Software\Classes\.ihex"
  DeleteRegKey /ifempty HKCU "Software\Classes\.srec"
  DeleteRegKey /ifempty HKCU "Software\Classes\.s19"
  DeleteRegKey /ifempty HKCU "Software\Classes\.s28"
  DeleteRegKey /ifempty HKCU "Software\Classes\.s37"
  DeleteRegKey /ifempty HKCU "Software\Classes\.mot"
  DeleteRegKey /ifempty HKCU "Software\Classes\.uf2"
  DeleteRegKey /ifempty HKCU "Software\Classes\.svd"
  DeleteRegKey /ifempty HKCU "Software\Classes\.config"
  DeleteRegKey /ifempty HKCU "Software\Classes\.kconfig"
  DeleteRegKey /ifempty HKCU "Software\Classes\.defconfig"
  DeleteRegKey /ifempty HKCU "Software\Classes\.itb"
  DeleteRegKey /ifempty HKCU "Software\Classes\.its"
  DeleteRegKey /ifempty HKCU "Software\Classes\.mf4"
  DeleteRegKey /ifempty HKCU "Software\Classes\.mdf"
  DeleteRegKey /ifempty HKCU "Software\Classes\.a2l"
  DeleteRegKey /ifempty HKCU "Software\Classes\.pcap"
  DeleteRegKey /ifempty HKCU "Software\Classes\.pcapng"
  DeleteRegKey /ifempty HKCU "Software\Classes\.cap"
  ; The ProgIds themselves are ours alone (named GGS.*), so they go unconditionally.
  DeleteRegKey HKCU "Software\Classes\GGS.blf.1"
  DeleteRegKey HKCU "Software\Classes\GGS.asc.1"
  DeleteRegKey HKCU "Software\Classes\GGS.dbc.1"
  DeleteRegKey HKCU "Software\Classes\GGS.ggx.1"
  DeleteRegKey HKCU "Software\Classes\GGS.bin.1"
  DeleteRegKey HKCU "Software\Classes\GGS.hex.1"
  DeleteRegKey HKCU "Software\Classes\GGS.dmp.1"
  DeleteRegKey HKCU "Software\Classes\GGS.mdmp.1"
  DeleteRegKey HKCU "Software\Classes\GGS.elf.1"
  DeleteRegKey HKCU "Software\Classes\GGS.axf.1"
  DeleteRegKey HKCU "Software\Classes\GGS.map.1"
  DeleteRegKey HKCU "Software\Classes\GGS.dts.1"
  DeleteRegKey HKCU "Software\Classes\GGS.dtsi.1"
  DeleteRegKey HKCU "Software\Classes\GGS.dtb.1"
  DeleteRegKey HKCU "Software\Classes\GGS.ihex.1"
  DeleteRegKey HKCU "Software\Classes\GGS.srec.1"
  DeleteRegKey HKCU "Software\Classes\GGS.s19.1"
  DeleteRegKey HKCU "Software\Classes\GGS.s28.1"
  DeleteRegKey HKCU "Software\Classes\GGS.s37.1"
  DeleteRegKey HKCU "Software\Classes\GGS.mot.1"
  DeleteRegKey HKCU "Software\Classes\GGS.uf2.1"
  DeleteRegKey HKCU "Software\Classes\GGS.svd.1"
  DeleteRegKey HKCU "Software\Classes\GGS.config.1"
  DeleteRegKey HKCU "Software\Classes\GGS.kconfig.1"
  DeleteRegKey HKCU "Software\Classes\GGS.defconfig.1"
  DeleteRegKey HKCU "Software\Classes\GGS.itb.1"
  DeleteRegKey HKCU "Software\Classes\GGS.its.1"
  DeleteRegKey HKCU "Software\Classes\GGS.mf4.1"
  DeleteRegKey HKCU "Software\Classes\GGS.mdf.1"
  DeleteRegKey HKCU "Software\Classes\GGS.a2l.1"
  DeleteRegKey HKCU "Software\Classes\GGS.pcap.1"
  DeleteRegKey HKCU "Software\Classes\GGS.pcapng.1"
  DeleteRegKey HKCU "Software\Classes\GGS.cap.1"
  ; The Explorer context-menu verbs (cmd_assoc's context_menu_apply) - the same four
  ; targets the command writes, removed whatever executable they name: a leftover would
  ; keep "Open with Git Graph Studio" in the right-click menu with a dead command.
  DeleteRegKey HKCU "Software\Classes\*\shell\GitGraphStudio"
  DeleteRegKey HKCU "Software\Classes\Directory\shell\GitGraphStudio"
  DeleteRegKey HKCU "Software\Classes\Directory\Background\shell\GitGraphStudio"
  DeleteRegKey HKCU "Software\Classes\Drive\shell\GitGraphStudio"
  ReadRegStr $R0 HKCU "Environment" "Path"
  ; Only the empty shell a fresh install could leave is deleted — anything
  ; multi-entry belongs to the user and must never be rewritten from NSIS
  ; string space (the module comment's wipe).
  StrCmp $R0 "$INSTDIR" 0 ggs_unpath_done
    DeleteRegValue HKCU "Environment" "Path"
    System::Call 'user32::SendMessageTimeout(p 0xffff, i 0x1A, p 0, t "Environment", i 2, i 5000, *p .r1)'
  ggs_unpath_done:
!macroend

; What lives outside the install directory (2026-10-12, the owner's direction: an uninstall
; leaves nothing of the program behind). Runs after Tauri's own removal and its app-is-
; running check, so a cancelled uninstall has touched nothing. Never on an update: the new
; version's installer runs this uninstaller with /UPDATE and must find the user's state —
; and the remote daemon the bundled GGS Remote package upgrades in place — as it was.
;
; Two tiers. Always: what the program put there and can rebuild — GGS Remote's tray daemon
; (its logon task, the process, its binary), the daemon's asset cache (whose version-keyed
; entries once served a reinstalled build's predecessor), the runtime files, the bytecode
; cache and the symbol indexes. Only with the uninstaller's own "Delete the application
; data" box ticked: the whole of ~/.ggs — settings, keybindings, extensions, the Claude
; state, the sealed provider keys, and the remote password, certificates and device key
; (the link's identity: a reinstall then gets a new link). Only the profile's own ~/.ggs is
; ever removed: a GGS_HOME override may name any directory, and an uninstaller must not
; recursively delete a path an environment variable chose.
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    StrCpy $R5 "$PROFILE\.ggs"
    ; Every nsExec is capped: a child the uninstaller waits on must never hold the
    ; uninstall open (the 2026-10-12 stuck uninstall: taskkill /T with two /FI filters
    ; matched nothing and blocked forever, leaving the page parked on the last
    ; "Delete file" line — the log text only moves on file operations).
    ; The logon task first: it restarts a daemon that exits on failure, and a killed one
    ; reads as failed. The Run value is the fallback autostart some systems are given.
    nsExec::Exec /TIMEOUT=8000 'schtasks /Delete /TN "GGS Remote" /F'
    Pop $R6
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "GGS Remote"
    ; A clean stop takes the tray icon with it; capped, since a wedged daemon's admin call
    ; would otherwise hold the uninstaller for its 30 s read timeout. Whatever is left of
    ; this user's daemon is then ended outright (another user's is theirs to keep).
    ${If} ${FileExists} "$R5\remote\bin\ggs-remote.exe"
      nsExec::Exec /TIMEOUT=3000 '"$R5\remote\bin\ggs-remote.exe" stop'
      Pop $R6
      Sleep 800
    ${EndIf}
    ReadEnvStr $R7 USERNAME
    ; No /T: the daemon's descendants are this machine's own app windows, which the
    ; app-is-running check already asked about — and /T beside two /FI filters hangs
    ; taskkill forever when the pair matches nothing (reproduced 2026-10-12).
    nsExec::Exec /TIMEOUT=8000 'taskkill /F /FI "IMAGENAME eq ggs-remote.exe" /FI "USERNAME eq $R7"'
    Pop $R6
    Sleep 500
    RMDir /r "$R5\remote\bin"
    RMDir /r "$R5\remote\cache"
    Delete "$R5\remote\loopback.json"
    Delete "$R5\remote\daemon.lock"
    RMDir /r "$R5\cache"
    RMDir /r "$R5\index"
    ${If} $DeleteAppDataCheckboxState = 1
      RMDir /r "$R5"
    ${EndIf}
  ${EndIf}
!macroend
