# Copyright 2026 Tahsan Ahmed Rafat and contributors
# SPDX-License-Identifier: Apache-2.0
#
# Manual test of starting agent runners de-elevated (task T2.2, ADR-012).
#
# When the app runs as administrator, runner programs are started as
# children of Windows Explorer, with your ordinary rights, while the app
# still reads their output through pipes and can end their whole process
# tree. CI runs elevated without a desktop, so this path is only tested
# here, by hand.
#
# Run it from an ELEVATED PowerShell (Run as administrator), with UAC on and
# Explorer running normally on your desktop.
#
# What it does:
#   1. builds the tests in target\runner-deelevated-test (a separate build
#      folder, so files written by the elevated build don't mix with your
#      normal build);
#   2. runs `user_process::...::deelevated_piped_child_has_ordinary_rights`
#      (core-system): starts `whoami /groups` as a child of Explorer with
#      pipes and checks it has Medium integrity, not High;
#   3. runs `runner::standin_tests::deelevated_runner_from_an_elevated_app`
#      (core-agents): starts the stand-in runner (never Claude Code or
#      OpenCode) through ProcessRunner, checks it and the child it starts
#      have ordinary rights, cancels, and checks the child is gone.
#
# Nothing on this PC is changed: the tests use temp folders they create and
# remove, and start only whoami.exe and the stand-in. No UAC prompt appears.
#
# Usage: ./scripts/test-runner-deelevated.ps1 [-NoBuild]
param([switch]$NoBuild)
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path -Parent $PSScriptRoot)

$principal = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Write-Host 'This test needs an elevated PowerShell (Run as administrator).' -ForegroundColor Red
    Write-Host 'Without elevation there are no rights to shed, so it would prove nothing.'
    exit 1
}

Write-Host 'This test starts whoami.exe and the stand-in runner de-elevated, as children of Explorer.' -ForegroundColor Yellow
Write-Host 'It builds into target\runner-deelevated-test and changes nothing else.'
$answer = Read-Host 'Run it now? (y/N)'
if ($answer -notmatch '^(y|yes)$') {
    Write-Host 'Nothing was done.'
    exit 0
}

$targetDir = Join-Path (Get-Location) 'target\runner-deelevated-test'
if (-not $NoBuild) {
    cargo build -p core-agents --bin core-agents-standin --target-dir $targetDir
    if ($LASTEXITCODE -ne 0) { throw 'The stand-in did not build.' }
}

$failed = $false
cargo test -p core-system --lib --target-dir $targetDir -- --ignored --nocapture deelevated_piped_child_has_ordinary_rights
if ($LASTEXITCODE -ne 0) { $failed = $true }
cargo test -p core-agents --lib --target-dir $targetDir -- --ignored --nocapture deelevated_runner_from_an_elevated_app
if ($LASTEXITCODE -ne 0) { $failed = $true }

if ($failed) {
    Write-Host 'The de-elevated start FAILED; see the test output above.' -ForegroundColor Red
    exit 1
}
Write-Host 'Runners start de-elevated with working pipes, and cancel ends their tree.' -ForegroundColor Green
