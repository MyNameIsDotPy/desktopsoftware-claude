# Copyright 2026 Tahsan Ahmed Rafat and contributors
# SPDX-License-Identifier: Apache-2.0
#
# Manual end-to-end test of the agents' elevated helper (task T1.14).
#
# What it does:
#   1. builds the app with the `agent-test-helper` feature (a debug build in
#      target\agent-elevated-test, so your normal build is untouched);
#   2. runs `windows-all-in-one-utility.exe --agent-elevated-selftest <out>`,
#      which plays the app's side: it creates the user-only pipe and starts
#      the same exe with `--agent-elevated` through runas.
#      >>> Windows shows ONE administrator (UAC) prompt. Answer Yes. <<<
#   3. the helper checks the pipe, the nonce and the plan, runs the test step
#      `test.admin_echo` (it only echoes a text, nothing on the PC changes),
#      undoes it, refuses a second run of the same step, and exits;
#   4. the script checks the report: the step ran in another process, with
#      administrator rights, and was undone.
#
# Answering No must give "Windows didn't get your permission..."; run it a
# second time and answer No to check that too.
#
# The settings file of the app is only read (the agents' folders); nothing
# is written outside target\ and %TEMP%.
#
# Usage: ./scripts/test-agent-elevated.ps1 [-NoBuild]
param([switch]$NoBuild)
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path -Parent $PSScriptRoot)

Write-Host 'This test shows a Windows administrator (UAC) prompt once.' -ForegroundColor Yellow
Write-Host 'Answer Yes to test the helper (or No to test the refusal message).'
Write-Host 'Nothing on this PC is changed: the test step only echoes a text.'
Write-Host 'Press any key to start, or Ctrl+C to stop.'
[void][System.Console]::ReadKey($true)

$targetDir = Join-Path (Get-Location) 'target\agent-elevated-test'
if (-not $NoBuild) {
    cargo build -p windows-all-in-one-utility --features agent-test-helper --target-dir $targetDir
    if ($LASTEXITCODE -ne 0) { throw 'The build failed.' }
}
$exe = Join-Path $targetDir 'debug\windows-all-in-one-utility.exe'
if (-not (Test-Path $exe)) { throw "No test build at $exe; run without -NoBuild." }

$out = Join-Path $env:TEMP ("agent-elevated-test-{0}.json" -f [guid]::NewGuid())
$process = Start-Process -FilePath $exe -ArgumentList '--agent-elevated-selftest', "`"$out`"" `
    -Wait -PassThru -WindowStyle Hidden
if (-not (Test-Path $out)) {
    throw "The test wrote no report (exit code $($process.ExitCode))."
}
$result = Get-Content -Raw $out | ConvertFrom-Json
Remove-Item $out

if (-not $result.ok) {
    Write-Host "The helper did not run: $($result.error)" -ForegroundColor Red
    if ($result.error -like "Windows didn't get your permission*") {
        Write-Host 'That is the expected message when the prompt is answered No.' -ForegroundColor Yellow
    }
    exit 1
}

$report = $result.report
$failures = @()
if ($report.journal.echo -ne 'hello from the elevated helper test') { $failures += 'the echo came back wrong' }
if (-not $report.journal.elevated) { $failures += 'the step did not run with administrator rights' }
if ($report.journal.pid -eq $report.appPid) { $failures += 'the step ran in the app, not in the helper' }
if (-not $report.undone) { $failures += 'the step was not undone' }
if (-not $report.secondRunRefused) { $failures += 'a second run of the same step was not refused' }

if ($failures.Count -gt 0) {
    $failures | ForEach-Object { Write-Host "FAIL: $_" -ForegroundColor Red }
    exit 1
}
Write-Host "OK: the step ran elevated in process $($report.journal.pid) (app: $($report.appPid)), was undone, and a second run was refused:" -ForegroundColor Green
Write-Host "    $($report.secondRunRefused)"
