# Stage the PostgreSQL 17 server runtime used by the desktop LAN host.
$ErrorActionPreference = "Stop"
$repo = Split-Path -Parent $PSScriptRoot
$archive = "postgresql-17.12-2-windows-x64-binaries.zip"
$sha256 = "520C8C6F19ABB3B31FA83EC5E486E2F769EEDD7593D94E60A7CDA8A5BFB4DF91"
$cache = Join-Path $repo "target\desktop-postgres"
$zip = Join-Path $cache $archive
$out = Join-Path $repo "apps\desktop\src-tauri\resources\postgres"
New-Item -ItemType Directory -Force $cache, $out | Out-Null

if (-not (Test-Path $zip)) {
    $partial = "$zip.download"
    Invoke-WebRequest -UseBasicParsing -Uri "https://get.enterprisedb.com/postgresql/$archive" -OutFile $partial
    if ((Get-FileHash $partial -Algorithm SHA256).Hash -ne $sha256) {
        throw "PostgreSQL archive checksum mismatch: $partial"
    }
    Move-Item -LiteralPath $partial -Destination $zip
}
if ((Get-FileHash $zip -Algorithm SHA256).Hash -ne $sha256) {
    throw "PostgreSQL archive checksum mismatch: $zip"
}

$files = @(
    'pgsql/bin/*.dll', 'pgsql/bin/postgres.exe', 'pgsql/bin/initdb.exe', 'pgsql/bin/pg_ctl.exe',
    'pgsql/lib', 'pgsql/share', 'pgsql/server_license.txt', 'pgsql/commandlinetools_3rd_party_licenses.txt'
)
tar.exe -xf $zip -C $out --strip-components 1 @files
if ($LASTEXITCODE -ne 0) { throw "Could not extract the PostgreSQL runtime" }

# The server's Visual C++ runtime must be available on a fresh Windows install.
$vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
$vs = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
$crt = Get-ChildItem "$vs\VC\Redist\MSVC\*\x64\Microsoft.VC*.CRT" -Directory |
    Where-Object { Test-Path (Join-Path $_.FullName "vcruntime140.dll") } |
    Sort-Object { [version]$_.Parent.Parent.Name } -Descending |
    Select-Object -First 1
if (-not $crt) { throw "Could not find the x64 Visual C++ redistributable files in Visual Studio Build Tools" }
Copy-Item (Join-Path $crt.FullName "*.dll") (Join-Path $out "bin") -Force
