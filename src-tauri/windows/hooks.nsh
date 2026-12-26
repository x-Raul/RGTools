; Ganchos del instalador NSIS de Tauri (bundle.windows.nsis.installerHooks).
;
; musicrg_tap.dll es la DLL de "Taskbar background": la carga Explorer, no
; RG Tools, así que al actualizar sigue cargada (y bloqueada) aunque la app ya
; esté cerrada. Un archivo bloqueado no se puede sobrescribir, pero sí
; renombrar: se aparta con un nombre único y se copia la nueva. Explorer sigue
; con la vieja hasta que se reinicia.
;
; Hasta la 4.1.5 el producto se llamaba MusicRG, y de ese nombre salían las
; claves del registro y, hasta la 4.1.4, también la carpeta. Para Windows,
; RG Tools es otra app: aquí se pasa todo lo de la antigua y se borran sus
; claves, para que quede una sola. scripts/test-upgrade.ps1 lo prueba.
!define RG_OLD "MusicRG"

; La carpeta de la instalación antigua, si es otra; si no, vacía.
Var RgOldDir

; Un acceso directo de la instalación antigua pasa a la nueva.
!macro RG_MOVE_SHORTCUT lnk olddir
  !insertmacro IsShortcutTarget "${lnk}" "${olddir}\${MAINBINARYNAME}.exe"
  Pop $0
  ${If} $0 = 1
    !insertmacro SetShortcutTarget "${lnk}" "$INSTDIR\${MAINBINARYNAME}.exe"
  ${EndIf}
!macroend

!macro RG_MOVE_SHORTCUTS dir
  ${If} $RgOldDir != ""
    !insertmacro RG_MOVE_SHORTCUT "${dir}\${PRODUCTNAME}.lnk" "$RgOldDir"
    !insertmacro RG_MOVE_SHORTCUT "${dir}\${RG_OLD}.lnk" "$RgOldDir"
  ${EndIf}
  ; El nombre viejo, si es nuestro.
  !insertmacro IsShortcutTarget "${dir}\${RG_OLD}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
  Pop $0
  ${If} $0 = 1
    ${If} ${FileExists} "${dir}\${PRODUCTNAME}.lnk"
      Delete "${dir}\${RG_OLD}.lnk"
    ${Else}
      Rename "${dir}\${RG_OLD}.lnk" "${dir}\${PRODUCTNAME}.lnk"
    ${EndIf}
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREINSTALL
  StrCpy $RgOldDir ""
  ReadRegStr $0 SHCTX "${MANUPRODUCTKEY}" ""
  ${If} $0 == ""
    ReadRegStr $RgOldDir SHCTX "${MANUKEY}\${RG_OLD}" ""
    ${If} $RgOldDir == ""
      StrCpy $RgOldDir "$LOCALAPPDATA\${RG_OLD}"
    ${EndIf}
    ${IfNot} ${FileExists} "$RgOldDir\${MAINBINARYNAME}.exe"
      StrCpy $RgOldDir ""
    ${ElseIf} $RgOldDir != "$LOCALAPPDATA\${RG_OLD}"
    ${AndIf} $INSTDIR == "$LOCALAPPDATA\${PRODUCTNAME}"
      ; La antigua estaba en una carpeta elegida a mano: se respeta.
      StrCpy $INSTDIR $RgOldDir
      SetOutPath $INSTDIR
      RMDir "$LOCALAPPDATA\${PRODUCTNAME}"
    ${EndIf}
    ${If} $RgOldDir == $INSTDIR
      StrCpy $RgOldDir ""
    ${EndIf}
  ${EndIf}
  ${If} $RgOldDir != ""
    !insertmacro CheckIfAppIsRunning "$RgOldDir\${MAINBINARYNAME}.exe" "${PRODUCTNAME}"
  ${EndIf}

  ; Restos de actualizaciones anteriores que Explorer ya soltó. Las que sigan
  ; cargadas se quedan para la próxima vez. RMDir solo borra carpetas vacías.
  Delete "$INSTDIR\musicrg_tap.dll.*.old"
  Delete "$LOCALAPPDATA\${RG_OLD}\musicrg_tap.dll.*.old"
  RMDir "$LOCALAPPDATA\${RG_OLD}"
  ${If} ${FileExists} "$INSTDIR\musicrg_tap.dll"
    Push $0
    System::Call "kernel32::GetTickCount() i .r0"
    Rename "$INSTDIR\musicrg_tap.dll" "$INSTDIR\musicrg_tap.dll.$0.old"
    Pop $0
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ; Hasta la 3.1.0 la app escribía aquí la DLL como musicrg_tap-<huella>.dll.
  Delete "$INSTDIR\musicrg_tap-*.dll"
  Delete "$INSTDIR\musicrg_tap-*.tmp"

  !insertmacro RG_MOVE_SHORTCUTS "$SMPROGRAMS"
  !insertmacro RG_MOVE_SHORTCUTS "$DESKTOP"
  !insertmacro RG_MOVE_SHORTCUTS "$APPDATA\Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar"

  ; Los índices y el registro de errores de la carpeta antigua los pasa la app
  ; al abrirse (`settings::migrate_local`); aquí, solo el programa.
  ${If} $RgOldDir != ""
    ReadRegStr $0 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${RG_OLD}"
    ${If} $0 == '"$RgOldDir\${MAINBINARYNAME}.exe" --autostart'
      WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${RG_OLD}" '"$INSTDIR\${MAINBINARYNAME}.exe" --autostart'
    ${EndIf}
    Delete "$RgOldDir\${MAINBINARYNAME}.exe"
    Delete "$RgOldDir\uninstall.exe"
    Delete "$RgOldDir\musicrg_tap-*.dll"
    Delete "$RgOldDir\musicrg_tap.dll"
    ${If} ${FileExists} "$RgOldDir\musicrg_tap.dll"
      System::Call "kernel32::GetTickCount() i .r0"
      Rename "$RgOldDir\musicrg_tap.dll" "$RgOldDir\musicrg_tap.dll.$0.old"
    ${EndIf}
    RMDir "$RgOldDir"
  ${EndIf}

  ; La app antigua deja de salir en "Aplicaciones instaladas".
  DeleteRegKey SHCTX "Software\Microsoft\Windows\CurrentVersion\Uninstall\${RG_OLD}"
  DeleteRegKey SHCTX "${MANUKEY}\${RG_OLD}"
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ; Al actualizar también se puede pasar por aquí: el arranque se queda.
  ${If} $UpdateMode <> 1
    ; La app se registra con su nombre interno (autostart.rs).
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${RG_OLD}"
  ${EndIf}
  Delete "$INSTDIR\musicrg_tap.dll.*.old"
  Delete "$INSTDIR\musicrg_tap-*.dll"
  RMDir "$INSTDIR"
!macroend
