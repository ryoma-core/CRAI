#requires -Version 5.1
[CmdletBinding()]
param(
    [ValidatePattern('^https?://')]
    [string]$ElasticsearchUrl = $(if ($env:CRAI_ELASTICSEARCH_URL) { $env:CRAI_ELASTICSEARCH_URL } else { 'http://127.0.0.1:9200' }),
    [ValidateRange(10, 86400)]
    [int]$DurationSeconds = 300,
    [ValidateRange(1, 300)]
    [int]$SampleIntervalSeconds = 5,
    [string]$OutputPath = '.\artifacts\elasticsearch-telemetry.json'
)

$ErrorActionPreference = 'Stop'
$base = $ElasticsearchUrl.TrimEnd('/')
$script:Samples = [Collections.Generic.List[object]]::new()

function Get-HostSnapshot {
    $os = Get-CimInstance -ClassName Win32_OperatingSystem
    $totalMb = [double]$os.TotalVisibleMemorySize / 1024
    $freeMb = [double]$os.FreePhysicalMemory / 1024

    $diskReadMb = $null
    $diskWriteMb = $null
    $diskQueue = $null
    $diskLatencyMs = $null
    try {
        $disk = Get-CimInstance -ClassName Win32_PerfFormattedData_PerfDisk_PhysicalDisk |
            Where-Object { $_.Name -eq '_Total' } |
            Select-Object -First 1
        if ($disk) {
            $diskReadMb = [Math]::Round(([double]$disk.DiskReadBytesPersec / 1MB), 3)
            $diskWriteMb = [Math]::Round(([double]$disk.DiskWriteBytesPersec / 1MB), 3)
            $diskQueue = [Math]::Round([double]$disk.CurrentDiskQueueLength, 3)
            $diskLatencyMs = [Math]::Round(([double]$disk.AvgDisksecPerTransfer * 1000), 3)
        }
    } catch { }

    $esProcesses = @()
    try {
        $javaProcesses = Get-CimInstance -ClassName Win32_Process -Filter "Name = 'java.exe'"
        foreach ($java in $javaProcesses) {
            if ($java.CommandLine -like '*org.elasticsearch.bootstrap.Elasticsearch*') {
                $process = Get-Process -Id $java.ProcessId -ErrorAction SilentlyContinue
                if ($process) {
                    $esProcesses += [pscustomobject]@{
                        pid = [int]$java.ProcessId
                        working_set_mb = [Math]::Round($process.WorkingSet64 / 1MB, 1)
                        private_memory_mb = [Math]::Round($process.PrivateMemorySize64 / 1MB, 1)
                        cpu_seconds = [Math]::Round([double]$process.CPU, 2)
                    }
                }
            }
        }
    } catch { }

    return [pscustomobject]@{
        total_memory_mb = [Math]::Round($totalMb, 1)
        available_memory_mb = [Math]::Round($freeMb, 1)
        disk_read_mb_s = $diskReadMb
        disk_write_mb_s = $diskWriteMb
        disk_queue_length = $diskQueue
        disk_latency_ms = $diskLatencyMs
        elasticsearch_processes = $esProcesses
    }
}

function Get-ElasticsearchSnapshot {
    $nodeStats = Invoke-RestMethod -Method Get -Uri ($base + '/_nodes/stats/jvm,process,indices,fs,thread_pool') -TimeoutSec 10
    $health = Invoke-RestMethod -Method Get -Uri ($base + '/_cluster/health') -TimeoutSec 10

    $nodes = @()
    foreach ($entry in $nodeStats.nodes.PSObject.Properties) {
        $node = $entry.Value
        $indices = $node.indices
        $writePool = $node.thread_pool.write
        if (-not $writePool) { $writePool = $node.thread_pool.write_coordination }
        $searchPool = $node.thread_pool.search
        $gc = $node.jvm.gc.collectors
        $nodes += [pscustomobject]@{
            node_id = $entry.Name
            node_name = $node.name
            heap_used_mb = [Math]::Round(([double]$node.jvm.mem.heap_used_in_bytes / 1MB), 1)
            heap_max_mb = [Math]::Round(([double]$node.jvm.mem.heap_max_in_bytes / 1MB), 1)
            heap_used_percent = $node.jvm.mem.heap_used_percent
            young_gc_count = $gc.young.collection_count
            young_gc_time_ms = $gc.young.collection_time_in_millis
            old_gc_count = $gc.old.collection_count
            old_gc_time_ms = $gc.old.collection_time_in_millis
            process_rss_mb = [Math]::Round(([double]$node.process.mem.resident_set_size_in_bytes / 1MB), 1)
            process_cpu_percent = $node.process.cpu.percent
            indexing_total = $indices.indexing.index_total
            indexing_time_ms = $indices.indexing.index_time_in_millis
            search_query_total = $indices.search.query_total
            search_query_time_ms = $indices.search.query_time_in_millis
            search_fetch_total = $indices.search.fetch_total
            search_fetch_time_ms = $indices.search.fetch_time_in_millis
            refresh_total = $indices.refresh.total
            refresh_time_ms = $indices.refresh.total_time_in_millis
            flush_total = $indices.flush.total
            flush_time_ms = $indices.flush.total_time_in_millis
            merge_current = $indices.merges.current
            merge_current_bytes = $indices.merges.current_size_in_bytes
            merge_total_time_ms = $indices.merges.total_time_in_millis
            fs_read_bytes = $node.fs.io_stats.total.read_kilobytes * 1KB
            fs_write_bytes = $node.fs.io_stats.total.write_kilobytes * 1KB
            write_queue = if ($writePool) { $writePool.queue } else { $null }
            write_rejected = if ($writePool) { $writePool.rejected } else { $null }
            search_queue = if ($searchPool) { $searchPool.queue } else { $null }
            search_rejected = if ($searchPool) { $searchPool.rejected } else { $null }
        }
    }

    return [pscustomobject]@{
        cluster_status = $health.status
        node_count = $health.number_of_nodes
        active_primary_shards = $health.active_primary_shards
        active_shards = $health.active_shards
        nodes = $nodes
    }
}

try {
    $null = Invoke-RestMethod -Method Get -Uri $base -TimeoutSec 5
} catch {
    throw "Elasticsearch is not reachable at $base. Start it separately, then rerun this read-only collector. $($_.Exception.Message)"
}

$started = (Get-Date).ToUniversalTime()
$watch = [Diagnostics.Stopwatch]::StartNew()
while ($watch.Elapsed.TotalSeconds -lt $DurationSeconds) {
    $sampledAt = (Get-Date).ToUniversalTime().ToString('o')
    try {
        $es = Get-ElasticsearchSnapshot
        $hostSnapshot = Get-HostSnapshot
        $script:Samples.Add([pscustomobject]@{
            sampled_at_utc = $sampledAt
            status = 'OK'
            cluster = $es
            host = $hostSnapshot
        })
        $node = $es.nodes | Select-Object -First 1
        Write-Host ('[{0}] ES Heap={1}/{2}MB ({3}%) RSS={4}MB HostFree={5}MB DiskQ={6} Read={7}MB/s Write={8}MB/s Merge={9}' -f
            $sampledAt, $node.heap_used_mb, $node.heap_max_mb, $node.heap_used_percent,
            $node.process_rss_mb, $hostSnapshot.available_memory_mb, $hostSnapshot.disk_queue_length,
            $hostSnapshot.disk_read_mb_s, $hostSnapshot.disk_write_mb_s, $node.merge_current)
    } catch {
        $script:Samples.Add([pscustomobject]@{
            sampled_at_utc = $sampledAt
            status = 'ERROR'
            error = $_.Exception.Message
        })
        Write-Warning ('[{0}] Elasticsearch telemetry sample failed: {1}' -f $sampledAt, $_.Exception.Message)
    }

    if ($watch.Elapsed.TotalSeconds -lt $DurationSeconds) {
        Start-Sleep -Seconds $SampleIntervalSeconds
    }
}
$watch.Stop()

$valid = @($script:Samples | Where-Object { $_.status -eq 'OK' })

function Get-Percentile {
    param([object[]]$Values, [double]$Percentile)
    $sorted = @($Values | Where-Object { $null -ne $_ } | ForEach-Object { [double]$_ } | Sort-Object)
    if ($sorted.Count -eq 0) { return $null }
    $index = [Math]::Max(0, [Math]::Ceiling($Percentile * $sorted.Count) - 1)
    return [Math]::Round($sorted[$index], 2)
}

$summary = $null
if ($valid.Count -gt 0) {
    $nodeSamples = @($valid | ForEach-Object { $_.cluster.nodes | Select-Object -First 1 })
    $firstNode = $nodeSamples[0]
    $lastNode = $nodeSamples[-1]
    $elapsedSeconds = ([DateTime]::Parse($valid[-1].sampled_at_utc) - [DateTime]::Parse($valid[0].sampled_at_utc)).TotalSeconds
    $indexDelta = [double]$lastNode.indexing_total - [double]$firstNode.indexing_total
    $searchDelta = [double]$lastNode.search_query_total - [double]$firstNode.search_query_total
    $youngGcDelta = [double]$lastNode.young_gc_time_ms - [double]$firstNode.young_gc_time_ms
    $oldGcDelta = [double]$lastNode.old_gc_time_ms - [double]$firstNode.old_gc_time_ms
    $summary = [ordered]@{
        heap_used_mb_p50 = Get-Percentile -Values @($nodeSamples | ForEach-Object { $_.heap_used_mb }) -Percentile 0.50
        heap_used_mb_p95 = Get-Percentile -Values @($nodeSamples | ForEach-Object { $_.heap_used_mb }) -Percentile 0.95
        heap_used_percent_p95 = Get-Percentile -Values @($nodeSamples | ForEach-Object { $_.heap_used_percent }) -Percentile 0.95
        process_rss_mb_p95 = Get-Percentile -Values @($nodeSamples | ForEach-Object { $_.process_rss_mb }) -Percentile 0.95
        host_available_memory_mb_p05 = Get-Percentile -Values @($valid | ForEach-Object { $_.host.available_memory_mb }) -Percentile 0.05
        disk_queue_p95 = Get-Percentile -Values @($valid | ForEach-Object { $_.host.disk_queue_length }) -Percentile 0.95
        disk_latency_ms_p95 = Get-Percentile -Values @($valid | ForEach-Object { $_.host.disk_latency_ms }) -Percentile 0.95
        indexing_operations_per_second = if ($elapsedSeconds -gt 0 -and $indexDelta -ge 0) { [Math]::Round($indexDelta / $elapsedSeconds, 2) } else { $null }
        search_queries_per_second = if ($elapsedSeconds -gt 0 -and $searchDelta -ge 0) { [Math]::Round($searchDelta / $elapsedSeconds, 2) } else { $null }
        young_gc_time_delta_ms = if ($youngGcDelta -ge 0) { $youngGcDelta } else { $null }
        old_gc_time_delta_ms = if ($oldGcDelta -ge 0) { $oldGcDelta } else { $null }
        write_queue_max = Get-Percentile -Values @($nodeSamples | ForEach-Object { $_.write_queue }) -Percentile 1.0
        search_queue_max = Get-Percentile -Values @($nodeSamples | ForEach-Object { $_.search_queue }) -Percentile 1.0
        write_rejected_delta = [double]$lastNode.write_rejected - [double]$firstNode.write_rejected
        search_rejected_delta = [double]$lastNode.search_rejected - [double]$firstNode.search_rejected
        elapsed_seconds = [Math]::Round($elapsedSeconds, 2)
    }
}

$report = [ordered]@{
    schema_version = 1
    collector = 'crai-elasticsearch-telemetry'
    started_at_utc = $started.ToString('o')
    finished_at_utc = (Get-Date).ToUniversalTime().ToString('o')
    endpoint = $base
    requested_duration_seconds = $DurationSeconds
    sample_interval_seconds = $SampleIntervalSeconds
    sample_count = $script:Samples.Count
    successful_sample_count = $valid.Count
    failed_sample_count = $script:Samples.Count - $valid.Count
    summary = $summary
    samples = $script:Samples.ToArray()
    interpretation_notes = @(
        'JVM heap is not total Elasticsearch process memory; compare heap, Elasticsearch RSS, and host available memory.',
        'Disk counters are host-wide Windows physical-disk totals, not Elasticsearch-only attribution.',
        'Indexing/search/merge counters are cumulative node counters; calculate deltas between samples for interval rates.',
        'Run baseline and post-change captures with the same workload, duration, cache state, and machine conditions.',
        'This collector is read-only and does not change Elasticsearch settings, indices, or CRAI data.'
    )
}
$fullPath = [IO.Path]::GetFullPath($OutputPath)
$parent = Split-Path -Parent $fullPath
if ($parent) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
$report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $fullPath -Encoding UTF8
Write-Host ('Elasticsearch telemetry saved: {0} (OK={1}, Failed={2})' -f $fullPath, $valid.Count, ($script:Samples.Count - $valid.Count))
if ($valid.Count -eq 0) { throw "No successful Elasticsearch telemetry samples were collected. Report: $fullPath" }
