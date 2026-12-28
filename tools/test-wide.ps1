# Strips with 8 channels for a while: a program plays another tone to each channel of a virtual output, and another one
# checks them all as a microphone, sample by sample. Beside that, 8 channels go through all effects, crossed in the matrix.
# Nothing is audible: the physical output is muted. Needs usbip-win2, and no other mixer.
#   powershell -ExecutionPolicy Bypass -File test-wide.ps1 [-Channels 8] [-Seconds 600]
param([int]$Channels = 8, [int]$Seconds = 600)
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$exe = "$here\busmix.exe"
$env:BUSMIX_HOME = "$here\home"
$null = New-Item -ItemType Directory -Force $env:BUSMIX_HOME
@'
[[input]]
id = "wide-in"
name = "Wide In"
channels = 8
to = ["muted", "group"]
source = [{ from = "output" }]
[[input]]
id = "worked-on"
name = "Worked on"
channels = 8
to = ["muted"]
gate = { on = true }
equalizer = { on = true, cutting = true, low = 200.0, low_gain = -3.0, mid = 3000.0, mid_gain = 5.0, high = 9000.0, high_gain = 3.0 }
compressor = { on = true, threshold = -30.0, makeup = 6.0 }
source = [{ from = { tone = 440.0 } }]
[input.grids]
muted = [[1, 2, -6.0], [2, 1, -3.0]]
[[bus]]
id = "muted"
name = "Speakers"
channels = 8
device = "default"
outputs = [1, 2]
mute = true
[[bus]]
id = "group"
name = "Group"
channels = 8
to = ["wide-mic"]
[[bus]]
id = "wide-mic"
name = "Wide Mic"
channels = 8
microphone = true
'@.Replace('channels = 8', "channels = $Channels") | Set-Content -Encoding ascii "$here\wide.toml"
$script:all = @()
function Start-It($name, $arguments) {
    $p = Start-Process $exe $arguments -NoNewWindow -PassThru -RedirectStandardOutput "$here\$name.txt" -RedirectStandardError "$here\$name.err"
    # keeps the exit code readable
    $null = $p.Handle
    $script:all += $p
    $p
}
try {
    $mixer = Start-It 'mixer' "run `"$here\wide.toml`" --plain"
    Start-Sleep 8
    $null = Start-It 'player' "play `"Wide In`" --hz 431 --apart 170 --seconds $($Seconds + 30)"
    Start-Sleep 3
    $before = $mixer.TotalProcessorTime.TotalSeconds
    $from = Get-Date
    $listener = Start-It 'listener' "listen `"Wide Mic`" --hz 431 --apart 170 --settle 4 --seconds $Seconds"
    $listener.WaitForExit()
    $mixer.Refresh()
    $used = ($mixer.TotalProcessorTime.TotalSeconds - $before) / ((Get-Date) - $from).TotalSeconds
    "$Channels channels, $Seconds s: exit $($listener.ExitCode), the mixer used $([math]::Round(100 * $used, 1))% of a core"
    Get-Content "$here\player.txt", "$here\player.err", "$here\mixer.err", "$here\listener.err"
    Get-Content "$here\listener.txt" | Where-Object { $_ -notmatch 'each second' }
    Get-Content "$here\mixer.txt" -Tail 9 | ForEach-Object { $_ -replace '[^ -~]+', '' -replace ' {3,}', '  ' }
} finally {
    $script:all | Where-Object { -not $_.HasExited } | Stop-Process -Force
    Start-Sleep 3
}
"crash dumps: $(@(Get-ChildItem C:\Windows\Minidump -ErrorAction SilentlyContinue).Count)"
