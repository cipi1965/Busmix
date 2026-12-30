# Signs files with Azure Artifact Signing and checks them. The settings are in a file with lines such as NAME=value, of
# which only these are read: AZURE_TENANT_ID, AZURE_CLIENT_ID, AZURE_CLIENT_SECRET, and the paths of Microsoft's library
# and its metadata.json in WIN_SIGN_DLIB and WIN_SIGN_METADATA, also with a prefix, as in MY_WIN_SIGN_DLIB.
param([Parameter(Mandatory)][string]$Settings, [Parameter(Mandatory)][string]$Folder)
$ErrorActionPreference = 'Stop'
foreach ($line in Get-Content $Settings) {
    if ($line -match '^\s*(?:export\s+)?(AZURE_(?:TENANT_ID|CLIENT_ID|CLIENT_SECRET)|(?:\w+_)?WIN_SIGN_(?:DLIB|METADATA))=(.*)$') {
        # only for this process
        [Environment]::SetEnvironmentVariable(($Matches[1] -replace '^\w+_(?=WIN_SIGN_)'), $Matches[2].Trim("`"' "), 'Process')
    }
}
$tool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\10.*\x64\signtool.exe" | Sort-Object FullName | Select-Object -Last 1
$files = @(Get-ChildItem $Folder -File | ForEach-Object FullName)
# certificates last for three days: the time stamp keeps the signatures valid
& $tool.FullName sign /q /fd SHA256 /tr http://timestamp.acs.microsoft.com /td SHA256 /dlib $env:WIN_SIGN_DLIB /dmdf $env:WIN_SIGN_METADATA $files
if ($LASTEXITCODE) { exit $LASTEXITCODE }
& $tool.FullName verify /pa /q $files
exit $LASTEXITCODE
