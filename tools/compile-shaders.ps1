# Compiles GPUI's shaders with fxc.exe, for cross-building busmix-ui on another system.
# Copy shaders.hlsl from the gpui_renderer_d3d11 crate next to this file; the results go to .\shaders.
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$fxc = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\fxc.exe" | Sort-Object FullName | Select-Object -Last 1
if (-not $fxc) { throw 'no fxc.exe: install the Windows SDK' }
New-Item -ItemType Directory -Force "$here\shaders" | Out-Null
foreach ($m in 'quad', 'opaque_quad', 'shadow', 'path_tile', 'underline', 'monochrome_sprite', 'subpixel_sprite', 'polychrome_sprite') {
    foreach ($s in @('vertex', 'vs'), @('fragment', 'ps')) {
        & $fxc.FullName /nologo /T "$($s[1])_4_1" /E "$($m)_$($s[0])" /Fo "$here\shaders\$($m)_$($s[1]).cso" /O3 "$here\shaders.hlsl" | Out-Null
        if ($LASTEXITCODE) { throw "$m $($s[0]) failed" }
    }
}
"$(@(Get-ChildItem "$here\shaders\*.cso").Count) shaders"
