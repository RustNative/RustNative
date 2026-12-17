# Runs one cargo command from the repository root, logs it, and prints a
# compact summary: failures, compiler errors and warnings, and the count of
# passing test binaries. The whole gate is `tools/gate/gate.sh` (Git Bash).
#
#   powershell -File tools/gate/gate.ps1 <log-name> <cargo args...>
#
# The log is target/gate/<log-name>.log (or $env:GATE_OUT/<log-name>.log).
# Exits with cargo's exit code.
# No param() block: a declared parameter makes PowerShell bind `--` itself
# and drop it, and cargo needs it to reach the test binary.
$name, $cargoArgs = $args[0], @($args | Select-Object -Skip 1)
if (-not $name) { Write-Error "usage: gate.ps1 <log-name> <cargo args...>"; exit 2 }
Set-Location (Split-Path -Parent (Split-Path -Parent $PSScriptRoot))
$out = if ($env:GATE_OUT) { $env:GATE_OUT } else { "target\gate" }
New-Item -ItemType Directory -Force $out | Out-Null
$log = Join-Path $out "$name.log"
# Windows PowerShell wraps each stderr line of a native command in an
# error record ("cargo.exe : error: ...") and `*>` writes UTF-16; each
# record's own line (its TargetObject) and UTF-8 keep the log readable and
# the patterns below anchored.
& cargo @cargoArgs 2>&1 | ForEach-Object {
    if ($_ -is [System.Management.Automation.ErrorRecord]) { "$($_.TargetObject)" } else { "$_" }
} | Out-File -Encoding utf8 $log
$code = $LASTEXITCODE
Select-String -Path $log -CaseSensitive -Pattern '\.\.\. FAILED|test result: FAILED|panicked at|^error(\[|:)|^warning:' |
    Select-Object -First 40 | ForEach-Object { $_.Line }
$ok = (Select-String -Path $log -CaseSensitive -Pattern '^test result: ok').Count
"exit=$code ok-binaries=$ok log=$log"
exit $code
