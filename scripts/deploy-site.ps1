# Puts the website (the site folder) online with Cloudflare Pages, as the project "ncompute".
#
#   .\scripts\deploy-site.ps1          upload the site as it is now; the address stays the same
#
# The first time, Cloudflare asks the owner to allow it with a short code, in the browser where they
# are logged in to dash.cloudflare.com (5 minutes). Only three rights: account and user details, Pages.
# Wrangler keeps that login in %APPDATA%\xdg.config\.wrangler: never print, copy or commit it.
# Only the files of the site folder are uploaded, and everything in it becomes public.
param(
    [string]$Project = "ncompute"
)
$repo = Split-Path -Parent $PSScriptRoot
$site = Join-Path $repo "site"
# Cloudflare's upload tool, at a version that had been out for two weeks. Raise it on purpose.
$wrangler = "wrangler@4.171.0"
# No usage reports to Cloudflare from this PC.
$env:WRANGLER_SEND_METRICS = "false"

# Wrangler writes notes to stderr; Windows PowerShell would stop on them, so they are read as text.
function Invoke-Wrangler {
    $ErrorActionPreference = "Continue"
    $out = & npx.cmd --yes $wrangler @args 2>&1 | ForEach-Object { "$_" }
    if ($LASTEXITCODE -ne 0) { $out | Out-Host; throw "wrangler $($args -join ' ') failed" }
    $out
}

# The project's line in `wrangler pages project list`, or nothing.
function Get-ProjectLine {
    Invoke-Wrangler pages project list | Where-Object { $_ -match "^\W*$([regex]::Escape($Project))\s" } | Select-Object -First 1
}

# The data search engines and AI assistants read, rebuilt from the page's visible questions.
python "$PSScriptRoot\site-data.py"
if ($LASTEXITCODE -ne 0) { throw "Could not rebuild the site's structured data" }

# The Download buttons link straight to the installer of the version on the page: it must exist.
$installer = [regex]::Match((Get-Content "$site\index.html" -Raw), 'https://github\.com/[^"]+_x64-setup\.exe').Value
try { Invoke-WebRequest $installer -Method Head -UseBasicParsing -TimeoutSec 30 | Out-Null }
catch { throw "The Download buttons point to $installer, which is not there. Publish that release first." }
Write-Host "Download buttons: $installer"

# Only website files: a stray file here would be public.
$allowed = '\.(html|css|js|svg|png|jpe?g|webp|ico|txt|xml|mp4|webm|m3u8|m4s)$|^_headers$|^_redirects$'
$odd = Get-ChildItem $site -Recurse -File | Where-Object { $_.Name -notmatch $allowed }
if ($odd) { throw "Not a website file, so nothing was uploaded: $($odd.FullName -join ', ')" }

$ErrorActionPreference = "Continue"
$me = & npx.cmd --yes $wrangler whoami 2>&1 | Out-String
if ($me -notmatch "You are logged in") {
    Write-Host "Log in to dash.cloudflare.com in your browser, then enter the code shown below there." -ForegroundColor Yellow
    & npx.cmd --yes $wrangler login --device --scopes account:read user:read pages:write
    if ($LASTEXITCODE -ne 0) { throw "Cloudflare login did not finish" }
}
$ErrorActionPreference = "Stop"

if (-not (Get-ProjectLine)) {
    Write-Host "Making the project $Project" -ForegroundColor Cyan
    # --force: a classic Pages project (address <name>.pages.dev). Without it wrangler tries to make
    # a Worker instead, which these login rights don't allow. Later commands need no --force.
    Invoke-Wrangler pages project create $Project --production-branch main --force | Out-Host
}

Write-Host "Uploading $site" -ForegroundColor Cyan
Invoke-Wrangler pages deploy $site --project-name $Project --branch main --commit-dirty=true | Out-Host

$domain = [regex]::Match("$(Get-ProjectLine)", "[\w-]+\.pages\.dev").Value
if (-not $domain) { throw "The project's address was not in the list" }
# A new address can take a minute or two before it answers.
foreach ($try in 1..18) {
    try {
        $r = Invoke-WebRequest "https://$domain/" -UseBasicParsing -TimeoutSec 20
        if ($r.StatusCode -eq 200) { Write-Host "Online: https://$domain/" -ForegroundColor Green; exit 0 }
    } catch { Start-Sleep 10 }
}
throw "Uploaded, but https://$domain/ did not answer yet"
