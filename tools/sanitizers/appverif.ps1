# Runs rustnative-windows's test binaries under Windows Application Verifier
# (plan Task 1.14 step 5): the Handles, Heaps and Locks layers, one binary at
# a time, each started as `cargo test` starts it, then reads the verifier's
# logs and fails if one holds an error entry. Needs an elevated shell
# (verifier settings live under HKLM); CI's runner is one. Non-blocking in CI
# (E2) until a clean baseline exists.
#
# Each process that can write one has a log of its own, also one that a test
# starts from the same program. A stop of the verifier ends the process; the
# tests after it are then run again without the one that had begun, a few
# times at most.
#
#   powershell -File tools/sanitizers/appverif.ps1 [-Package rustnative-windows]
param([string]$Package = "rustnative-windows",
    [string]$AppVerif = "$env:WINDIR\System32\appverif.exe",
    [string]$Logs = "target/appverif")
$ErrorActionPreference = "Stop"
# PowerShell 7: a program that fails is judged here, by its exit code.
$PSNativeCommandUseErrorActionPreference = $false
Set-Location (Split-Path -Parent (Split-Path -Parent $PSScriptRoot))

if (-not (Test-Path $AppVerif)) { throw "Application Verifier is not installed ($AppVerif)" }

$programs = @(cargo test -p $Package --no-run --message-format=json-render-diagnostics |
    ForEach-Object { try { $_ | ConvertFrom-Json } catch { $null } } |
    Where-Object { $_.reason -eq "compiler-artifact" -and $_.profile.test -and $_.executable })
# The others are built and listed also where one does not compile.
if ($LASTEXITCODE -ne 0) { throw "cargo test --no-run ended with $LASTEXITCODE" }
if (-not $programs) { throw "cargo built no test binaries for $Package" }

$folder = (New-Item -ItemType Directory -Force $Logs).FullName
$failed = @()
foreach ($program in $programs) {
    $name = Split-Path -Leaf $program.executable
    $wrong = @()
    $without = @()
    & $AppVerif -enable Handles Heaps Locks -for $name | Out-Null
    try {
        do {
            $start = New-Object System.Diagnostics.ProcessStartInfo $program.executable
            $start.Arguments = (@("--test-threads", "1", "--exact") + @($without | ForEach-Object { "--skip", $_ })) -join " "
            $start.WorkingDirectory = Split-Path -Parent $program.manifest_path
            $env:CARGO_MANIFEST_DIR = $start.WorkingDirectory
            $start.UseShellExecute = $false
            $start.RedirectStandardOutput = $true
            $start.StandardOutputEncoding = [System.Text.Encoding]::UTF8
            $process = [System.Diagnostics.Process]::Start($start)
            # As it comes, not by lines: a test that hangs has begun one.
            $said = ""
            $buffer = New-Object char[] 4096
            while (($read = $process.StandardOutput.Read($buffer, 0, $buffer.Length)) -gt 0) {
                $part = [string]::new($buffer, 0, $read)
                Write-Host -NoNewline $part
                $said += $part
            }
            Write-Host ""
            $begun = $null
            $finished = $false
            foreach ($line in $said -split "\r?\n") {
                if ($line -match '^test result: ') { $finished = $true }
                elseif ($line -match '^test (\S+) (- should panic )?\.\.\. ') { $begun = $Matches[1]; $finished = $false }
            }
            $process.WaitForExit()
            $code = "0x{0:X8}" -f $process.ExitCode
            if (-not $finished) { $wrong += "process $($process.Id) ended with $code in the middle of $(if ($begun) { $begun } else { 'no test' })" }
            elseif ($process.ExitCode -ne 0) { $wrong += "process $($process.Id), tests FAILED ($code)" }
            # Said at once, whatever becomes of the logs.
            "$name : process $($process.Id) ended with $code"
            if ($wrong) { $wrong[-1] }

            # From the last process (no number) back to the first (-1, -2,
            # ...), until one was there before or three in a row are none: a
            # process that was ended may have left one that says nothing.
            $sessions = @()
            $none = 0
            for ($back = 0; $none -lt 3; $back--) {
                $log = Join-Path $folder "$name.xml"
                if (Test-Path $log) { Remove-Item $log }
                $which = @("To=$log") + @(if ($back) { "Log=$back" })
                & $AppVerif -export log -for $name -with $which | Out-Null
                if (-not (Test-Path $log)) { $none++; continue }
                try {
                    [xml]$xml = Get-Content $log
                    $session = $xml.SelectSingleNode("//*[local-name()='logSession']")
                    if (-not $session) { throw "no session" }
                } catch {
                    $none++
                    $kept = "$name.run$($without.Count + 1).unread$(-$back).xml"
                    Move-Item -Force $log (Join-Path $folder $kept)
                    $wrong += "a log cannot be read ($kept): $_"
                    continue
                }
                $id = "$($session.GetAttribute('PID')) $($session.GetAttribute('TimeStarted'))"
                if ($sessions -contains $id) { Remove-Item $log; break }
                $sessions += $id
                if ($none) { $wrong += "no log to read of $none of the processes" }
                $none = 0
                $kept = "$name.run$($without.Count + 1).pid$($session.GetAttribute('PID')).xml"
                Move-Item -Force $log (Join-Path $folder $kept)
                foreach ($entry in $xml.SelectNodes("//*[local-name()='logEntry'][@Severity='Error']")) {
                    $wrong += "verifier: $($entry.GetAttribute('LayerName')) $($entry.GetAttribute('StopCode')) ($kept)"
                    $entry.OuterXml
                }
            }
            if (-not ($sessions -like "$($process.Id) *")) { $wrong += "the verifier has no log of the program itself ($($sessions.Count) of others)" }
            & $AppVerif -delete logs -for $name | Out-Null

            $again = -not $finished -and $begun -and $without -notcontains $begun -and $without.Count -lt 3
            if ($again) { $without += $begun }
        } while ($again)
    } catch {
        # The other programs run all the same.
        $wrong += "$_"
    } finally {
        & $AppVerif -delete logs -for $name | Out-Null
        & $AppVerif -delete settings -for $name | Out-Null
    }
    "$name : $(if ($wrong) { $wrong -join '; ' } else { 'tests ok, no verifier error' })"
    if ($wrong) { $failed += "$name ($($wrong -join '; '))" }
}
if ($failed) { throw "Application Verifier: $($failed -join ', ')" }
