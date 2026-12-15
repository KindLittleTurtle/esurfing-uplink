' Update the existing SYSTEM boot task without running it or replacing its action.
' cscript //nologo _task-settings.vbs /apply
Option Explicit
Const TaskName = "esurfing-uplink"
Const TASK_VALIDATE_ONLY = 1
Const TASK_UPDATE = 4
Const TASK_IGNORE_REGISTRATION_TRIGGERS = 32
Const TASK_LOGON_SERVICE_ACCOUNT = 5

Function CanStart(settings)
  CanStart = settings.Enabled And settings.AllowDemandStart
End Function

Sub Configure(settings)
  settings.DisallowStartIfOnBatteries = False
  settings.StopIfGoingOnBatteries = False
  settings.ExecutionTimeLimit = "PT0S"
  ' The supervisor already handles daemon crashes. Cover the supervisor itself.
  If settings.RestartCount = 0 Then
    settings.RestartInterval = "PT1M"
    settings.RestartCount = 3
  End If
End Sub

Sub Verify(settings)
  If settings.DisallowStartIfOnBatteries Or settings.StopIfGoingOnBatteries _
      Or settings.ExecutionTimeLimit <> "PT0S" Or settings.RestartCount < 1 Then
    WScript.Echo "The task still has unexpected power, time or recovery settings."
    WScript.Quit 1
  End If
End Sub

Dim service, folder, definition, action, updated, testing, fso, trigger
Set service = CreateObject("Schedule.Service")
service.Connect
Set folder = service.GetFolder("\")
testing = WScript.Arguments.Named.Exists("test")
If testing Then
  ' Test the settings on a new definition in memory, never a registered task.
  Set definition = service.NewTask(0)
  definition.Principal.UserId = "SYSTEM"
  definition.Principal.LogonType = TASK_LOGON_SERVICE_ACCOUNT
  Set trigger = definition.Triggers.Create(8)
  Set action = definition.Actions.Create(0)
  action.Path = "C:\Program Files\esurfing-uplink\esurfing-uplink.exe"
  action.Arguments = "-config ""C:\ProgramData\esurfing-uplink\config.json"" supervise"
ElseIf WScript.Arguments.Named.Exists("apply") Or WScript.Arguments.Named.Exists("check-start") Then
  Set definition = folder.GetTask(TaskName).Definition
Else
  WScript.Echo "Usage: cscript //nologo _task-settings.vbs /apply, /check-start or /test"
  WScript.Quit 2
End If

If definition.Principal.LogonType <> TASK_LOGON_SERVICE_ACCOUNT Then WScript.Quit 1
If definition.Actions.Count <> 1 Then WScript.Quit 1
Set action = definition.Actions.Item(1)
If action.Type <> 0 Then WScript.Quit 1
Set fso = CreateObject("Scripting.FileSystemObject")
If LCase(fso.GetFileName(Replace(action.Path, """", ""))) <> "esurfing-uplink.exe" Then WScript.Quit 1
If Right(" " & LCase(Trim(action.Arguments)), Len(" supervise")) <> " supervise" Then WScript.Quit 1

If WScript.Arguments.Named.Exists("check-start") And Not testing Then
  If Not CanStart(definition.Settings) Then
    WScript.Echo "The esurfing-uplink boot task is disabled or disallows manual starts."
    WScript.Quit 1
  End If
  WScript.Quit 0
End If

Configure definition.Settings
If testing Then
  If Not CanStart(definition.Settings) Then WScript.Quit 1
  Verify definition.Settings
  If definition.Settings.RestartInterval <> "PT1M" Or definition.Settings.RestartCount <> 3 Then WScript.Quit 1
  folder.RegisterTaskDefinition TaskName, definition, TASK_VALIDATE_ONLY, _
      definition.Principal.UserId, Empty, TASK_LOGON_SERVICE_ACCOUNT
  definition.Settings.RestartCount = 5
  definition.Settings.Enabled = False
  Configure definition.Settings
  If CanStart(definition.Settings) Or definition.Settings.Enabled Then WScript.Quit 1
  definition.Settings.Enabled = True
  definition.Settings.AllowDemandStart = False
  If CanStart(definition.Settings) Then WScript.Quit 1
  If definition.Settings.RestartCount <> 5 Then WScript.Quit 1
  WScript.Echo "Task settings test passed."
  WScript.Quit 0
End If

Set updated = folder.RegisterTaskDefinition(TaskName, definition, _
    TASK_UPDATE Or TASK_IGNORE_REGISTRATION_TRIGGERS, definition.Principal.UserId, Empty, TASK_LOGON_SERVICE_ACCOUNT)
Verify updated.Definition.Settings
WScript.Echo "Boot task configured for battery operation, unlimited runtime and recovery."
