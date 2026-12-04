
' esurfing-uplink-launch.vbs - start the supervisor with no visible window.
' Put next to esurfing-uplink.exe; an optional first argument overrides the config path.
Option Explicit
Dim fso, sh, dir, exe, cfg, cmd
Set fso = CreateObject("Scripting.FileSystemObject")
Set sh = CreateObject("WScript.Shell")
dir = fso.GetParentFolderName(WScript.ScriptFullName)
exe = dir & "\esurfing-uplink.exe"
If WScript.Arguments.Count > 0 Then
  cfg = WScript.Arguments(0)
Else
  cfg = sh.ExpandEnvironmentStrings("%ProgramData%") & "\esurfing-uplink\config.json"
End If
cmd = """" & exe & """ -config """ & cfg & """ supervise"
sh.Run cmd, 0, False
