# Runs one cargo command from the repository root, logs it, and prints a
# compact summary: failures, compiler errors and warnings, and the count of
# passing test binaries. The whole gate is `tools/gate/gate.sh` (Git Bash).
#
#   powershell -File tools/gate/gate.ps1 <log-name> <cargo args...>
#
# The log is target/gate/<log-name>.log (or $env:GATE_OUT/<log-name>.log).
# As for `gate.sh`, a test that needs a browser or Node.js fails without,
# unless $env:GATE_WITHOUT names what there is none of ("browser", "node" or
# both), and the summary then names what a test run did not prove.
# Exits with cargo's exit code, or with 127 where cargo did not start.
# No param() block: a declared parameter makes PowerShell bind `--` itself
# and drop it, and cargo needs it to reach the test binary.
$name, $cargoArgs = $args[0], @($args | Select-Object -Skip 1)
if (-not $name) { Write-Error "usage: gate.ps1 <log-name> <cargo args...>"; exit 2 }
$without = @("$env:GATE_WITHOUT" -split '\s+' | Where-Object { $_ })
$unknown = @($without | Where-Object { $_ -notin 'browser', 'node' })
if ($unknown) { Write-Error "GATE_WITHOUT: browser, node or both, not '$unknown'"; exit 2 }
function Set-Required($variable, $value) {
    if ($null -eq $value) { Remove-Item "Env:$variable" -ErrorAction Ignore }
    else { Set-Item "Env:$variable" $value }
}
$before = @{}
foreach ($instrument in 'browser', 'node') {
    $variable = "RUSTNATIVE_$($instrument.ToUpper())_REQUIRED"
    $before[$variable] = [Environment]::GetEnvironmentVariable($variable)
    $required = if ($instrument -in $without) { $null } else { '1' }
    Set-Required $variable $required
}
Set-Location (Split-Path -Parent (Split-Path -Parent $PSScriptRoot))
$out = if ($env:GATE_OUT) { $env:GATE_OUT } else { "target\gate" }
New-Item -ItemType Directory -Force $out | Out-Null
$log = Join-Path $out "$name.log"
# A command that is not found sets no exit code: an empty one is 0 to `exit`, and
# a session can still have that of an older program.
$global:LASTEXITCODE = 127
# Windows PowerShell wraps each stderr line of a native command in an
# error record ("cargo.exe : error: ...") and `*>` writes UTF-16; each
# record's own line (its TargetObject) and UTF-8 keep the log readable and
# the patterns below anchored.
& cargo @cargoArgs 2>&1 | ForEach-Object {
    if ($_ -is [System.Management.Automation.ErrorRecord]) { "$($_.TargetObject)" } else { "$_" }
} | Out-File -Encoding utf8 $log
$code = $LASTEXITCODE
# For a session that called this script without a PowerShell of its own.
$before.GetEnumerator() | ForEach-Object { Set-Required $_.Key $_.Value }
Select-String -Path $log -CaseSensitive -Pattern '\.\.\. FAILED|test result: FAILED|panicked at|^error(\[|:)|^warning:' |
    Select-Object -First 40 | ForEach-Object { $_.Line }
$ok = (Select-String -Path $log -CaseSensitive -Pattern '^test result: ok').Count
if ($ok) { $without | ForEach-Object { "NOT PROVED: every test that needs $_ (GATE_WITHOUT)" } }
Select-String -Path $log -CaseSensitive -Pattern '^skipped \w[\w: -]*:' | ForEach-Object { "   $($_.Line)" }
"exit=$code ok-binaries=$ok log=$log"
exit $code
