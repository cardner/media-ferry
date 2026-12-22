# Installs or updates Media Ferry on Windows, for this user only:
#
#   irm https://github.com/cardner/media-ferry/releases/latest/download/install.ps1 | iex
#
# It never asks for an administrator, changes PATH or touches your settings.
# To choose, set before running it:
#   $env:MEDIA_FERRY_VERSION = 'v0.3.0'   this version, not the latest
#   $env:MEDIA_FERRY_FILES = '<folder>'   release files already on this computer
#   $env:MEDIA_FERRY_NO_OPEN = '1'        do not open the app afterwards
#
# Works in Windows PowerShell 5.1. .NET unpacks and checks the download:
# Expand-Archive and Get-FileHash are scripts there, which Windows blocks by
# default. Keep this file ASCII: 5.1 misreads anything else.

& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'  # drawing it slows 5.1's downloads
    $repo = 'https://github.com/cardner/media-ferry'
    $archive = 'media-ferry-windows-x64.zip'
    $work = $null

    try {
        if ($env:OS -ne 'Windows_NT') {
            throw 'this script is for Windows; on a Mac use install.sh'
        }
        if (-not [Environment]::Is64BitOperatingSystem) { throw 'it needs 64-bit Windows' }

        $version = $env:MEDIA_FERRY_VERSION
        if (-not $version) {
            $from = "$repo/releases/latest/download"
        } elseif ($version -match '^[A-Za-z0-9.+-]+$') {
            $from = "$repo/releases/download/$version"
        } else {
            throw 'MEDIA_FERRY_VERSION should look like v0.3.0'
        }

        # the folder `paths::program_dir` names, so the app can uninstall itself
        $local = [Environment]::GetFolderPath('LocalApplicationData')
        $program = [IO.Path]::Combine($local, 'Programs', 'Media Ferry')
        $exe = Join-Path $program 'media-ferry.exe'
        $old = Join-Path $program 'media-ferry.old'
        $work = Join-Path $program ('.install-' + [Guid]::NewGuid().ToString('N'))
        [void][IO.Directory]::CreateDirectory($work)

        Write-Host 'Downloading Media Ferry...'
        [Net.ServicePointManager]::SecurityProtocol =
            [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
        foreach ($name in $archive, 'SHA256SUMS.txt') {
            $to = Join-Path $work $name
            if ($env:MEDIA_FERRY_FILES) {
                Copy-Item -LiteralPath (Join-Path $env:MEDIA_FERRY_FILES $name) -Destination $to
            } else {
                Invoke-WebRequest -UseBasicParsing -Uri "$from/$name" -OutFile $to
            }
        }

        Write-Host 'Checking the download...'
        $want = $null
        foreach ($line in [IO.File]::ReadAllLines((Join-Path $work 'SHA256SUMS.txt'))) {
            $hash, $name = $line -split '\s+', 2
            if ($name -eq $archive) { $want = $hash }
        }
        if (-not $want) { throw "SHA256SUMS.txt does not list $archive" }
        $sha = [Security.Cryptography.SHA256]::Create()
        $file = [IO.File]::OpenRead((Join-Path $work $archive))
        try {
            $got = [BitConverter]::ToString($sha.ComputeHash($file)) -replace '-', ''
        } finally {
            $file.Dispose()
            $sha.Dispose()
        }
        if ($got -ne $want) { throw 'the download is damaged (its checksum differs). Try again' }

        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $new = Join-Path $work 'new'
        [IO.Compression.ZipFile]::ExtractToDirectory((Join-Path $work $archive), $new)
        $label = & (Join-Path $new 'media-ferry.exe') --version
        if ($LASTEXITCODE -ne 0) { throw 'Windows did not let the new version run' }

        $running = Get-Process -Name 'media-ferry' -ErrorAction SilentlyContinue |
            Where-Object { $_.Path -eq $exe }
        if ($running) { throw 'Media Ferry is open. Quit it (q), then run this again' }

        # the old program steps aside, and comes back if the new one can't go in
        if (Test-Path -LiteralPath $old) { Remove-Item -LiteralPath $old -Force }
        $had = Test-Path -LiteralPath $exe
        if ($had) { [IO.File]::Move($exe, $old) }
        try {
            [IO.File]::Move((Join-Path $new 'media-ferry.exe'), $exe)
        } catch {
            if ($had) { [IO.File]::Move($old, $exe) }
            throw
        }
        if ($had) { Remove-Item -LiteralPath $old -Force -ErrorAction SilentlyContinue }
        foreach ($name in 'COPYING', 'THIRD-PARTY-NOTICES.txt') {
            Copy-Item -LiteralPath (Join-Path $new $name) -Destination $program -Force
        }

        [void](& $exe --install-shortcut)
        if ($LASTEXITCODE -ne 0) {
            throw "the program is in $program, but its shortcuts could not be made"
        }
        Write-Host "Installed $label. Open it from the Media Ferry icon on your Desktop."
        if (-not $env:MEDIA_FERRY_NO_OPEN) {
            $programs = [Environment]::GetFolderPath('Programs')
            Start-Process -FilePath (Join-Path $programs 'Media Ferry.lnk')
        }
    } catch {
        # a script that ran this one hears of it; a person reads one plain line.
        # The call stack tells: $PSCommandPath is empty here under `iex`
        if (Get-PSCallStack | Where-Object { $_.ScriptName }) { throw }
        Write-Host "Media Ferry was not installed: $($_.Exception.Message)" -ForegroundColor Red
    } finally {
        if ($work -and (Test-Path -LiteralPath $work)) {
            Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}
