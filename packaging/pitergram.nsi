Unicode True
Name "Pitergram"
OutFile "${OUTPUT}"
Icon "../native/icons/icon.ico"
RequestExecutionLevel user
InstallDir "$LOCALAPPDATA\Programs\Pitergram"
SetCompressor /SOLID lzma
Page instfiles
Section
  SetOutPath "$INSTDIR"
  SetOverwrite on
  File "${PAYLOAD}\*"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  CreateShortcut "$SMPROGRAMS\Pitergram.lnk" "$INSTDIR\Pitergram.exe"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Pitergram" "DisplayName" "Pitergram"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Pitergram" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  IfSilent +2
  Exec '"$INSTDIR\Pitergram.exe"'
SectionEnd
Section "Uninstall"
  Delete "$SMPROGRAMS\Pitergram.lnk"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Pitergram"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Pitergram"
  Delete "$INSTDIR\Pitergram.exe"
  Delete "$INSTDIR\ntgcalls.dll"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\GPL-3.txt"
  Delete "$INSTDIR\NTgCalls-LICENSE"
  Delete "$INSTDIR\opus-pure-LICENSE"
  Delete "$INSTDIR\THIRD_PARTY_NOTICES.md"
  Delete "$INSTDIR\OFL.txt"
  Delete "$INSTDIR\Reactions-OFL.txt"
  Delete "$INSTDIR\OxigramFlags-LICENSE.md"
  Delete "$INSTDIR\Calls.txt"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
SectionEnd
