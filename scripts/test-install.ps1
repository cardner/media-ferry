# Installs, updates, refuses a damaged download and uninstalls, on Windows:
#
#   scripts\test-install.ps1 <folder with the release files>
#
# For a clean computer: it refuses one that already has Media Ferry.
param([Parameter(Mandatory)][string]$Files)
$ErrorActionPreference = 'Stop'

$local = [Environment]::GetFolderPath('LocalApplicationData')
$data = Join-Path $local 'Media Ferry'
$program = [IO.Path]::Combine($local, 'Programs', 'Media Ferry')
$exe = Join-Path $program 'media-ferry.exe'
$icons = foreach ($folder in 'Desktop', 'Programs') {
    Join-Path ([Environment]::GetFolderPath($folder)) 'Media Ferry.lnk'
}
$script = Get-Content -Raw (Join-Path $PSScriptRoot 'install.ps1')
$env:MEDIA_FERRY_NO_OPEN = '1'

function Install([string]$From) {
    $env:MEDIA_FERRY_FILES = $From
    Invoke-Expression $script  # as `irm | iex` does
}
function Confirm-Settled([string]$After) {
    if (Get-ChildItem -Force $program | Where-Object Name -Match '^\.install|\.old$') {
        throw "$After left files behind"
    }
}
foreach ($path in @($data, $program) + $icons) {
    if (Test-Path $path) { throw "this computer already has $path" }
}

[void](New-Item -ItemType Directory $data)
Set-Content (Join-Path $data 'sync.json') '{"source_dir": "C:/kept"}'

Install $Files
& $exe --version
if ($LASTEXITCODE -ne 0) { throw 'the installed program does not run' }
foreach ($icon in $icons) { if (-not (Test-Path $icon)) { throw "no $icon" } }
Confirm-Settled 'install'

Install $Files
Confirm-Settled 'update'

$before = (Get-FileHash $exe).Hash
$bad = Join-Path ([IO.Path]::GetTempPath()) ([Guid]::NewGuid())
[void](New-Item -ItemType Directory $bad)
Copy-Item (Join-Path $Files '*') $bad
Add-Content (Join-Path $bad 'media-ferry-windows-x64.zip') 'x'
$refused = $false
try { Install $bad } catch { $refused = $_.Exception.Message -match 'damaged' }
if (-not $refused) { throw 'took a damaged download' }
if ((Get-FileHash $exe).Hash -ne $before) { throw 'a damaged download changed the program' }
Confirm-Settled 'a damaged download'
Remove-Item -Recurse $bad

& $exe --uninstall
if ($LASTEXITCODE -ne 0) { throw 'uninstall failed' }
foreach ($path in @($program) + $icons) {
    if (Test-Path $path) { throw "uninstall left $path" }
}
if ((Get-Content -Raw (Join-Path $data 'sync.json')) -notmatch 'kept') { throw 'settings were lost' }
Write-Host 'All install checks passed.'
