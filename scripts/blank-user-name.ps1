# Rust programs name the source files they were built from, under this user's folder. Blank the
# Windows user name in the programs that go to other people, keeping the length.
#   blank-user-name.ps1 <program.exe> [<program.exe> ...]
param([Parameter(Mandatory, ValueFromRemainingArguments)][string[]]$Programs)
$ErrorActionPreference = "Stop"
# Latin-1 maps every byte to one character and back.
$latin1 = [Text.Encoding]::GetEncoding(28591)
$user = Split-Path -Leaf $env:USERPROFILE
foreach ($program in $Programs) {
    $path = (Resolve-Path -LiteralPath $program).Path
    $text = $latin1.GetString([IO.File]::ReadAllBytes($path))
    $clean = [regex]::Replace($text, "(?i)(?<=:[\\/]Users[\\/])$([regex]::Escape($user))(?=[\\/])", "x" * $user.Length)
    if ($clean.Length -ne $text.Length) { Write-Host "STOP: $program changed its size"; exit 1 }
    if (-not [string]::Equals($clean, $text)) { [IO.File]::WriteAllBytes($path, $latin1.GetBytes($clean)) }
}
exit 0
