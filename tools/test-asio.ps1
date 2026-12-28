# ASIO both ways, sample by sample, without a device and without installing anything: a stand-in for a DAW (`daw`) loads
# Busmix's driver from its file, and `loopback` is an ASIO device whose outputs come back in. Silent. The mixer must not run.
# Next to this script: busmix.exe, busmix-plugins.exe, busmix_asio.dll, and the examples daw.exe and loopback.dll.
#   powershell -ExecutionPolicy Bypass -File test-asio.ps1 exact|matrix|odd|bad|restart
param([string]$Part = 'exact')
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$env:BUSMIX_HOME = "$here\home"
$env:BUSMIX_ASIO = "$here\loopback.dll"
$null = New-Item -ItemType Directory -Force $env:BUSMIX_HOME
$loop = @'
[[input]]
id = "session"
name = "Session"
channels = 8
to = ["out"]
source = [{ from = "daw" }]
[[input]]
id = "in"
name = "In"
channels = 8
to = ["rec"]
source = [{ from = { device = "Loopback" } }]
[[bus]]
id = "out"
name = "Out"
channels = 8
device = "Loopback"
[[bus]]
id = "rec"
name = "Recording"
channels = 8
daw = true
'@
$loop | Set-Content -Encoding ascii "$here\loop.toml"
$loop.Replace('"Recording"', '"Other"').Replace('channels = 8', 'channels = 4') | Set-Content -Encoding ascii "$here\other.toml"
# the outputs of the device the other way round, and its inputs too, so that all is again where it was
$cross = (1..8 | ForEach-Object { "[$_, $(9 - $_), 0.0]" }) -join ', '
$crossed = $loop.Replace("`r", '').Replace('to = ["rec"]', "to = [`"rec`"]`ngrids = { rec = [$cross] }")
$crossed.Replace("channels = 8`ndevice = `"Loopback`"", "channels = 8`ndevice = `"Loopback`"`nmatrix = [$cross]") | Set-Content -Encoding ascii "$here\matrix.toml"
function Start-It($name, $program, $arguments) {
    $p = Start-Process "$here\$program" $arguments -NoNewWindow -PassThru -RedirectStandardOutput "$here\$name.txt" -RedirectStandardError "$here\$name.err"
    # keeps the exit code readable
    $null = $p.Handle
    $p
}
function Show($name) {
    # without the meters' bars
    Get-Content "$here\$name.txt" -Tail 7 | Where-Object { $_ } | ForEach-Object { $_ -replace '[^ -~]+', '' -replace ' {3,}', '  ' }
    Get-Content "$here\$name.err"
}
function Try-It($mode, $size, $toml = 'loop.toml') {
    "== $toml, loopback '$mode' $size"
    $env:LOOPBACK = $mode
    $mixer = Start-It 'mixer' 'busmix.exe' "run `"$here\$toml`" --plain --seconds 11"
    if ($size) {
        Start-Sleep 5
        & "$here\daw.exe" "$here\busmix_asio.dll" --seconds 5 --size $size | Select-String 'switches|back|latencies'
    }
    $mixer.WaitForExit()
    "exit $($mixer.ExitCode)"
    Show 'mixer'
}
switch ($Part) {
    exact { Try-It '' 480; Try-It 'int24' 128 }
    matrix { Try-It '' 480 'matrix.toml'; Try-It 'int24' 128 'matrix.toml' }
    odd { Try-It '44100' 480; Try-It 'reset' 480 }
    bad { foreach ($mode in 'crash', 'hang', 'absent') { Try-It $mode } }
    restart {
        # the DAW goes on without the mixer, and starts again only when the channels are others
        $env:LOOPBACK = ''
        $mixer = Start-It 'mixer' 'busmix.exe' "run `"$here\loop.toml`" --plain"
        Start-Sleep 3
        $daw = Start-It 'daw' 'daw.exe' "`"$here\busmix_asio.dll`" --seconds 24"
        Start-Sleep 5
        foreach ($file in 'loop.toml', 'other.toml') {
            $mixer.Kill()
            Start-Sleep 2
            $mixer = Start-It 'mixer' 'busmix.exe' "run `"$here\$file`" --plain"
            Start-Sleep 6
        }
        $daw.WaitForExit()
        $mixer.Kill()
        "exit $($daw.ExitCode)"
        Get-Content "$here\daw.txt" | Select-String -NotMatch '^  (in|out)'
    }
}
"crash dumps: $(@(Get-ChildItem C:\Windows\Minidump -ErrorAction SilentlyContinue).Count)"
