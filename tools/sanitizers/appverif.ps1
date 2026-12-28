# Runs rustnative-windows's test binaries under Windows Application Verifier
# (plan Task 1.14 step 5): the Handles, Heaps and Locks layers, one binary at
# a time, then reads each binary's verifier log and fails if it holds an
# error entry. Needs an elevated shell (verifier settings live under HKLM);
# CI's runner is one. Non-blocking in CI (E2) until a clean baseline exists.
#
#   powershell -File tools/sanitizers/appverif.ps1 [-Package rustnative-windows]
param([string]$Package = "rustnative-windows",
    [string]$AppVerif = "$env:WINDIR\System32\appverif.exe")
$ErrorActionPreference = "Stop"
Set-Location (Split-Path -Parent (Split-Path -Parent $PSScriptRoot))

if (-not (Test-Path $appverif)) { throw "Application Verifier is not installed ($appverif)" }

$executables = cargo test -p $Package --no-run --message-format=json-render-diagnostics |
    ForEach-Object { try { $_ | ConvertFrom-Json } catch { $null } } |
    Where-Object { $_.reason -eq "compiler-artifact" -and $_.profile.test -and $_.executable } |
    ForEach-Object { $_.executable }
# The others are built and listed also where one does not compile.
if ($LASTEXITCODE -ne 0) { throw "cargo test --no-run ended with $LASTEXITCODE" }
if (-not $executables) { throw "cargo built no test binaries for $Package" }

$logs = Join-Path (Get-Location) "target\appverif"
New-Item -ItemType Directory -Force $logs | Out-Null
$failed = @()
foreach ($exe in $executables) {
    $name = Split-Path -Leaf $exe
    & $appverif -enable Handles Heaps Locks -for $name | Out-Null
    try {
        & $exe --test-threads 1
        $testsFailed = $LASTEXITCODE -ne 0
        $log = Join-Path $logs "$name.xml"
        & $appverif -export log -for $name -with "To=$log" | Out-Null
        [xml]$xml = Get-Content $log
        $errors = @($xml.SelectNodes("//*[local-name()='logEntry'][@Severity='Error']"))
        "$name : tests $(if ($testsFailed) { 'FAILED' } else { 'ok' }), verifier errors $($errors.Count) ($log)"
        if ($testsFailed -or $errors.Count -gt 0) { $failed += $name }
    } finally {
        & $appverif -delete logs -for $name | Out-Null
        & $appverif -delete settings -for $name | Out-Null
    }
}
if ($failed) { throw "Application Verifier: $($failed -join ', ')" }
