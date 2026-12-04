
' _shortcut.vbs - create a .lnk without PowerShell.
' usage: wscript //nologo _shortcut.vbs "<lnk path>" "<target>" "<arguments>"
Option Explicit
Dim sh, lnk
Set sh = CreateObject("WScript.Shell")
Set lnk = sh.CreateShortcut(WScript.Arguments(0))
lnk.TargetPath = WScript.Arguments(1)
If WScript.Arguments.Count > 2 Then lnk.Arguments = WScript.Arguments(2)
lnk.WindowStyle = 7
lnk.Description = "esurfing-uplink auto login"
lnk.Save
