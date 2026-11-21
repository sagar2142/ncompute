# Measures nc-agent idle CPU and memory from OS process accounting.
# Usage: .\scripts\bench\agent-idle.ps1 -Seconds 300
# Run with no workloads and the desktop app closed. Reports % of ONE logical core and of
# the whole machine, plus working set, averaged over the window.
param([int]$Seconds = 300)

$p = Get-Process nc-agent -ErrorAction Stop | Select-Object -First 1
$cores = [Environment]::ProcessorCount
$t0 = $p.TotalProcessorTime.TotalMilliseconds
$w0 = Get-Date
$ws = @()
for ($i = 0; $i -lt $Seconds; $i += 5) {
    Start-Sleep -Seconds 5
    $p.Refresh()
    $ws += $p.WorkingSet64
}
$p.Refresh()
$cpuMs = $p.TotalProcessorTime.TotalMilliseconds - $t0
$wallMs = ((Get-Date) - $w0).TotalMilliseconds
[pscustomobject]@{
    window_s           = [math]::Round($wallMs / 1000, 1)
    cpu_ms             = [math]::Round($cpuMs, 1)
    pct_of_one_core    = [math]::Round(100 * $cpuMs / $wallMs, 3)
    pct_of_machine     = [math]::Round(100 * $cpuMs / $wallMs / $cores, 4)
    working_set_mib_avg = [math]::Round((($ws | Measure-Object -Average).Average) / 1MB, 1)
    threads            = $p.Threads.Count
} | ConvertTo-Json
