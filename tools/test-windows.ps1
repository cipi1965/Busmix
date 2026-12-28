# Runs the mixer with virtual devices, and separate programs that play and check tones. Nothing is audible: the physical
# output is muted. Needs usbip-win2.
#   powershell -ExecutionPolicy Bypass -File test-windows.ps1 [-Seconds 20]
param([int]$Seconds = 20)
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$exe = "$here\busmix.exe"
Copy-Item $exe "$here\player.exe" -Force
function Defaults { (& $exe devices | Select-String -Context 1 'default') -join '|' }
$before = Defaults
@'
[[input]]
id = "tone"
name = "Tone"
to = ["muted", "b1"]
source = [{ from = { tone = 997.0 } }]
# What a program plays to a virtual output, through a bus into another bus
[[input]]
id = "in1"
name = "Busmix In 1"
to = ["muted", "group"]
source = [{ from = "output" }]
[[input]]
id = "app"
name = "Application"
to = ["b3"]
source = [{ from = { app = "player.exe" } }]
[[bus]]
id = "muted"
name = "Speakers"
device = "default"
mute = true
[[bus]]
id = "group"
name = "Group"
to = ["b2"]
[[bus]]
id = "b1"
name = "Busmix B1"
microphone = true
[[bus]]
id = "b2"
name = "Busmix B2"
microphone = true
[[bus]]
id = "b3"
name = "Busmix B3"
microphone = true
'@ | Set-Content -Encoding ascii "$here\test.toml"
$script:all = @()
function Start-It($name, $program, $arguments) {
    $p = Start-Process $program $arguments -NoNewWindow -PassThru -RedirectStandardOutput "$here\$name.txt" -RedirectStandardError "$here\$name.err"
    # keeps the exit code readable
    $null = $p.Handle
    $script:all += $p
    $p
}
try {
    $mixer = Start-It 'mixer' $exe "run `"$here\test.toml`" --plain --seconds $($Seconds + 40)"
    foreach ($try in 1..40) {
        Start-Sleep -Milliseconds 500
        $found = (& $exe devices) -join "`n"
        if (('B1', 'B2', 'B3', 'In 1' | Where-Object { $found -notmatch "Busmix $_ \(" }).Count -eq 0) { break }
    }
    "devices ready after $($try / 2) s"
    $null = Start-It 'player' "$here\player.exe" "play `"Busmix In 1`" --seconds $($Seconds + 20)"
    Start-Sleep 3
    $listeners = 'B1', 'B2', 'B3' | ForEach-Object { Start-It $_ $exe "listen `"Busmix $_`" --settle 6 --seconds $Seconds" }
    $listeners | ForEach-Object { $_.WaitForExit() }
    $i = 0
    foreach ($name in 'B1', 'B2', 'B3') {
        "$name exit $($listeners[$i].ExitCode): $(Get-Content "$here\$name.txt") $(Get-Content "$here\$name.err")"
        $i++
    }
    Get-Content "$here\mixer.txt" -Tail 14
    Get-Content "$here\mixer.err"
    "mixer used $([math]::Round($mixer.TotalProcessorTime.TotalSeconds, 1)) s of processor time in $([math]::Round(((Get-Date) - $mixer.StartTime).TotalSeconds)) s"
} finally {
    $script:all | Where-Object { -not $_.HasExited } | Stop-Process -Force
    Start-Sleep 3
}
"default devices unchanged: $($before -eq (Defaults))"
"left behind: $(((& $exe devices) -match 'Busmix').Count)"
"crash dumps: $(@(Get-ChildItem C:\Windows\Minidump -ErrorAction SilentlyContinue).Count)"
