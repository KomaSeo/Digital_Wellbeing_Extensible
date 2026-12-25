# Responsibility: Run one test of a Rust test program the way the Windows service runs it: as
# SYSTEM, in session 0, on a window station that shows nothing. Windows answers some questions
# differently there (IsWindowVisible, for one), so a test that passes in a user's session does
# not prove that the service can do the same.
#
# Usage: run_test_as_system.ps1 -TestProgram <exe> -Arguments <text> [-Variables @{ NAME = "value" }]
param(
    [Parameter(Mandatory)] [string] $TestProgram,
    [Parameter(Mandatory)] [string] $Arguments,
    [hashtable] $Variables = @{},
    [int] $LimitMinutes = 8
)
$ErrorActionPreference = "Stop"
$folder = Join-Path $env:SystemDrive "dw-as-system"
Remove-Item $folder -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory $folder | Out-Null
$output = Join-Path $folder "output.txt"
$ended = Join-Path $folder "ended.txt"
$script = Join-Path $folder "run.cmd"
$lines = @("@echo off", "chcp 65001 >nul", "cd /d `"$PWD`"")
foreach ($name in $Variables.Keys) { $lines += "set `"$name=$($Variables[$name])`"" }
$lines += "`"$TestProgram`" $Arguments > `"$output`" 2>&1"
$lines += "echo %errorlevel% > `"$ended`""
[IO.File]::WriteAllLines($script, $lines)
$taskName = "dw-test-as-system"
$action = New-ScheduledTaskAction -Execute "cmd.exe" -Argument "/c `"$script`""
Register-ScheduledTask -TaskName $taskName -Action $action -User "SYSTEM" -RunLevel Highest -Force | Out-Null
Start-ScheduledTask -TaskName $taskName
$until = (Get-Date).AddMinutes($LimitMinutes)
while (-not (Test-Path $ended) -and (Get-Date) -lt $until) { Start-Sleep -Milliseconds 500 }
if (-not (Test-Path $ended)) { Stop-ScheduledTask -TaskName $taskName }
Unregister-ScheduledTask -TaskName $taskName -Confirm:$false
if (Test-Path $output) { Get-Content $output -Encoding utf8 }
if (-not (Test-Path $ended)) { throw "still running after $LimitMinutes minutes" }
Start-Sleep -Milliseconds 300
$code = [int](Get-Content $ended -Raw).Trim()
if ($code -ne 0) { throw "the test failed as SYSTEM (exit code $code)" }
