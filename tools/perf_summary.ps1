<#
.SYNOPSIS
    Summarizes PresentMon CSV frame-time metrics and aligned LARP_CARD_TIMES=1 play.log telemetry.
.DESCRIPTION
    PowerShell 5.1 compatible. Uses nearest-rank floor(n * p) percentiles matching baseline convention.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true, Position = 0)]
    [string[]]$CsvPath,

    [string]$LogPath = 'D:\Runners\larp-amd-fix-4.5.1\logs\play.log'
)

$ErrorActionPreference = 'Stop'

function Get-NearestRank {
    param(
        [double[]]$Sorted,
        [double]$P
    )
    $n = $Sorted.Length
    if ($n -eq 0) { return [double]::NaN }
    $idx = [int][Math]::Floor($n * $P)
    if ($idx -ge $n) { $idx = $n - 1 }
    if ($idx -lt 0) { $idx = 0 }
    return $Sorted[$idx]
}

function Parse-LogUtc {
    param([string]$Stamp)
    $dt = [DateTimeOffset]::MinValue
    if ([DateTimeOffset]::TryParse(
        $Stamp,
        [System.Globalization.CultureInfo]::InvariantCulture,
        [System.Globalization.DateTimeStyles]::AssumeUniversal -bor [System.Globalization.DateTimeStyles]::AdjustToUniversal,
        [ref]$dt
    )) {
        return $dt.UtcDateTime
    }
    return $null
}

$logLines = $null
if ($LogPath -and (Test-Path -LiteralPath $LogPath)) {
    $logLines = Get-Content -LiteralPath $LogPath
}

foreach ($rawPath in $CsvPath) {
    $resolvedList = @(Resolve-Path -LiteralPath $rawPath -ErrorAction Stop)
    foreach ($rp in $resolvedList) {
        $csvFile = Get-Item -LiteralPath $rp.ProviderPath
        $rows = @(Import-Csv -LiteralPath $csvFile.FullName)

        $valid = New-Object System.Collections.Generic.List[object]
        foreach ($r in $rows) {
            $pres = 0.0
            if ([double]::TryParse($r.MsBetweenPresents, [System.Globalization.NumberStyles]::Float, [System.Globalization.CultureInfo]::InvariantCulture, [ref]$pres)) {
                $tMs = 0.0
                [void][double]::TryParse($r.TimeInMs, [System.Globalization.NumberStyles]::Float, [System.Globalization.CultureInfo]::InvariantCulture, [ref]$tMs)
                $gpu = [double]::NaN
                [void][double]::TryParse($r.MsGPUBusy, [System.Globalization.NumberStyles]::Float, [System.Globalization.CultureInfo]::InvariantCulture, [ref]$gpu)
                $cpu = [double]::NaN
                [void][double]::TryParse($r.MsCPUBusy, [System.Globalization.NumberStyles]::Float, [System.Globalization.CultureInfo]::InvariantCulture, [ref]$cpu)
                $valid.Add([pscustomobject]@{
                    TimeInMs = $tMs
                    Pres     = $pres
                    GpuBusy  = $gpu
                    CpuBusy  = $cpu
                })
            }
        }

        $n = $valid.Count
        if ($n -eq 0) {
            Write-Warning "No valid rows in $($csvFile.FullName)"
            continue
        }

        $sortedPres = [double[]]($valid | ForEach-Object { $_.Pres } | Sort-Object)
        $avgPres = ($valid | ForEach-Object { $_.Pres } | Measure-Object -Average).Average
        $fps = if ($avgPres -gt 0) { 1000.0 / $avgPres } else { 0.0 }
        $p50 = Get-NearestRank -Sorted $sortedPres -P 0.50
        $p99 = Get-NearestRank -Sorted $sortedPres -P 0.99
        $p999 = Get-NearestRank -Sorted $sortedPres -P 0.999

        $gpuVals = @($valid | Where-Object { -not [double]::IsNaN($_.GpuBusy) } | ForEach-Object { $_.GpuBusy })
        $cpuVals = @($valid | Where-Object { -not [double]::IsNaN($_.CpuBusy) } | ForEach-Object { $_.CpuBusy })
        $avgGpu = if ($gpuVals.Count -gt 0) { ($gpuVals | Measure-Object -Average).Average } else { [double]::NaN }
        $avgCpu = if ($cpuVals.Count -gt 0) { ($cpuVals | Measure-Object -Average).Average } else { [double]::NaN }

        Write-Output "=== $($csvFile.Name) ==="
        [pscustomobject]@{
            n         = $n
            AvgMs     = ('{0:F2}' -f $avgPres)
            FPS       = ('{0:F2}' -f $fps)
            p50       = ('{0:F2}' -f $p50)
            'p99(1%)' = ('{0:F2}' -f $p99)
            'p99.9(0.1%)' = ('{0:F2}' -f $p999)
            AvgGPUBusy = ('{0:F2}' -f $avgGpu)
            AvgCPUBusy = ('{0:F2}' -f $avgCpu)
        } | Format-Table -AutoSize | Out-String | ForEach-Object { $_.TrimEnd() }

        # 5-second bucket trend check
        $t0 = $valid[0].TimeInMs
        $tEnd = $valid[$n - 1].TimeInMs
        $buckets = @{}
        foreach ($row in $valid) {
            $b = [int][Math]::Floor(($row.TimeInMs - $t0) / 5000.0)
            if ($b -lt 0) { $b = 0 }
            if (-not $buckets.ContainsKey($b)) {
                $buckets[$b] = New-Object System.Collections.Generic.List[object]
            }
            $buckets[$b].Add($row)
        }

        $bucketSummary = New-Object System.Collections.Generic.List[object]
        foreach ($b in ($buckets.Keys | Sort-Object)) {
            $items = $buckets[$b]
            $bPres = ($items | ForEach-Object { $_.Pres } | Measure-Object -Average).Average
            $bGpuList = @($items | Where-Object { -not [double]::IsNaN($_.GpuBusy) } | ForEach-Object { $_.GpuBusy })
            $bGpu = if ($bGpuList.Count -gt 0) { ($bGpuList | Measure-Object -Average).Average } else { [double]::NaN }
            $bucketSummary.Add([pscustomobject]@{
                Bucket    = ('{0}s-{1}s' -f ($b * 5), (($b + 1) * 5))
                n         = $items.Count
                AvgMs     = ('{0:F2}' -f $bPres)
                AvgGPUBusy = ('{0:F2}' -f $bGpu)
                _AvgMsNum = $bPres
            })
        }

        $fullBuckets = @($bucketSummary | Where-Object { $_.n -ge 5 })
        $driftNote = 'OK (stable)'
        if ($fullBuckets.Count -ge 2) {
            $firstAvg = $fullBuckets[0]._AvgMsNum
            $lastAvg = $fullBuckets[$fullBuckets.Count - 1]._AvgMsNum
            $pct = if ($firstAvg -gt 0) { (($lastAvg - $firstAvg) / $firstAvg) * 100.0 } else { 0.0 }
            if ([Math]::Abs($pct) -gt 10.0) {
                $driftNote = ('FLAG: WORKLOAD DRIFT ({0:+0.0;-0.0}% first->last full bucket)' -f $pct)
            } else {
                $driftNote = ('OK ({0:+0.0;-0.0}% first->last full bucket)' -f $pct)
            }
        }
        Write-Output "5s Buckets [$driftNote]:"
        $bucketSummary | Select-Object Bucket, n, AvgMs, AvgGPUBusy | Format-Table -AutoSize | Out-String | ForEach-Object { $_.TrimEnd() }

        # Aligned LARP_CARD_TIMES=1 summary
        $spanMs = [Math]::Max(0.0, $tEnd - $t0)
        $endUtc = $csvFile.LastWriteTimeUtc
        $startUtc = $endUtc.AddMilliseconds(-$spanMs)
        $winStart = $startUtc.AddSeconds(-5)
        $winEnd = $endUtc.AddSeconds(6)

        if ($null -eq $logLines) {
            Write-Output "LARP_CARD_TIMES: log file not found ($LogPath)"
            continue
        }

        $drawsList = New-Object System.Collections.Generic.List[double]
        $gfxFrames = 0.0
        $gfxWeighted = 0.0
        $cmpWeighted = 0.0
        $uploadsWeighted = 0.0
        $betweenWeighted = 0.0
        $betweenMax = 0.0
        $computeMap = @{}
        $pixelMap = @{}

        foreach ($line in $logLines) {
            $cleanLine = $line -replace '\x1b\[[0-9;]*m', ''
            if ($cleanLine -notmatch '^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z)\s+(.*)$') {
                continue
            }
            $ts = Parse-LogUtc -Stamp $Matches[1]
            if ($null -eq $ts -or $ts -lt $winStart -or $ts -gt $winEnd) {
                continue
            }
            $body = $Matches[2]

            if ($body -match 'larp_gpu::host:\s+[\d.]+\s+fps,.*?(\d+)\s+draws/frame') {
                $drawsList.Add([double]$Matches[1])
            }

            if ($body -match "the card's time by what ran \(LARP_CARD_TIMES\), per frame over (\d+) frames: graphics queue ([\d.]+) ms in \d+ kinds, compute queue ([\d.]+) ms in \d+ kinds, .*?; the heaviest as ms a frame \(stretches a frame, the longest stretch in ms\): (.+?); the draws of all pipelines by their last stage's program .*?: (.+)$") {
                $fCount = [double]$Matches[1]
                $gfxMs = [double]$Matches[2]
                $cmpMs = [double]$Matches[3]
                $heaviestStr = $Matches[4]
                $drawsStr = $Matches[5]

                $gfxFrames += $fCount
                $gfxWeighted += $gfxMs * $fCount
                $cmpWeighted += $cmpMs * $fCount

                foreach ($entry in ($heaviestStr -split '; ')) {
                    if ($entry -match '^(?<name>.+?)\s+(?<ms>[\d.]+)\s+\((?<n>[\d.]+),\s*(?<max>[\d.]+)\)$') {
                        $ename = $Matches['name'].Trim()
                        $ems = [double]$Matches['ms']
                        $emax = [double]$Matches['max']

                        if ($ename -eq 'layer: uploads into texture objects') {
                            $uploadsWeighted += $ems * $fCount
                        } elseif ($ename -eq 'between lists') {
                            $betweenWeighted += $ems * $fCount
                            if ($emax -gt $betweenMax) { $betweenMax = $emax }
                        }

                        if ($ename -match '(?:^|\[\s*)compute\s+([0-9a-f]{16})') {
                            $h = $Matches[1]
                            if (-not $computeMap.ContainsKey($h)) { $computeMap[$h] = 0.0 }
                            $computeMap[$h] += $ems * $fCount
                        }
                    }
                }

                foreach ($entry in ($drawsStr -split '; ')) {
                    if ($entry -match '^(?<name>.+?)\s+(?<ms>[\d.]+)$') {
                        $dname = $Matches['name'].Trim()
                        $dms = [double]$Matches['ms']
                        if ($dname -match '(?:^|\[\s*)pixel\s+([0-9a-f]{16})') {
                            $h = $Matches[1]
                            if (-not $pixelMap.ContainsKey($h)) { $pixelMap[$h] = 0.0 }
                            $pixelMap[$h] += $dms * $fCount
                        }
                    }
                }
            }
        }

        Write-Output ("LARP_CARD_TIMES (UTC window {0} .. {1}):" -f $startUtc.ToString('HH:mm:ss'), $endUtc.ToString('HH:mm:ss'))
        if ($gfxFrames -le 0) {
            Write-Output "  No aligned LARP_CARD_TIMES entries found in $LogPath for this UTC window."
        } else {
            $avgDraws = if ($drawsList.Count -gt 0) { ($drawsList | Measure-Object -Average).Average } else { [double]::NaN }
            Write-Output ("  Graphics queue: {0:F2} ms/f | Compute queue: {1:F2} ms/f | Draws/frame: {2:F0} | uploads->tex: {3:F3} ms/f | between lists: {4:F3} ms/f (max {5:F3} ms)" -f `
                ($gfxWeighted / $gfxFrames), ($cmpWeighted / $gfxFrames), $avgDraws, ($uploadsWeighted / $gfxFrames), ($betweenWeighted / $gfxFrames), $betweenMax)

            $topCompute = $computeMap.GetEnumerator() | Sort-Object Value -Descending | Select-Object -First 5
            if ($topCompute) {
                $parts = $topCompute | ForEach-Object { '{0} ({1:F3} ms/f)' -f $_.Key, ($_.Value / $gfxFrames) }
                Write-Output ("  Top-5 compute: " + ($parts -join ', '))
            } else {
                Write-Output "  Top-5 compute: (none in heaviest-40)"
            }

            $topPixel = $pixelMap.GetEnumerator() | Sort-Object Value -Descending | Select-Object -First 5
            if ($topPixel) {
                $parts = $topPixel | ForEach-Object { '{0} ({1:F3} ms/f)' -f $_.Key, ($_.Value / $gfxFrames) }
                Write-Output ("  Top-5 pixel:   " + ($parts -join ', '))
            } else {
                Write-Output "  Top-5 pixel:   (none)"
            }
        }
        Write-Output ''
    }
}
