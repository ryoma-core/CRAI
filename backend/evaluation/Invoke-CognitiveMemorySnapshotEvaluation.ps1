[CmdletBinding()]
param(
    [string]$BackendBaseUrl = 'http://127.0.0.1:1869',
    [string]$ControlToken = $env:CRAI_CONTROL_TOKEN,
    [string]$BaselineSnapshot,
    [switch]$CreateBaselineOnly,
    [ValidateRange(1,50)][int]$PageSize = 50,
    [ValidateRange(0.0,1.0)][double]$MinimumRetentionRatio = 0.95,
    [string]$OutputPath = '.\artifacts\cognitive-memory-snapshot.json'
)

$ErrorActionPreference = 'Stop'
if ([string]::IsNullOrWhiteSpace($ControlToken) -or $ControlToken.Length -lt 32 -or $ControlToken.Length -gt 256) {
    throw 'ControlToken or CRAI_CONTROL_TOKEN must contain 32-256 characters.'
}
if ($CreateBaselineOnly -and $BaselineSnapshot) {
    throw 'Use either -CreateBaselineOnly or -BaselineSnapshot, not both.'
}
if (-not $CreateBaselineOnly -and -not $BaselineSnapshot) {
    throw 'A longitudinal comparison requires -BaselineSnapshot. Use -CreateBaselineOnly for the first snapshot.'
}
if ($BaselineSnapshot) {
    $BaselineSnapshot = [IO.Path]::GetFullPath($BaselineSnapshot)
    if (-not (Test-Path -LiteralPath $BaselineSnapshot -PathType Leaf)) {
        throw "Baseline snapshot not found: $BaselineSnapshot"
    }
}
$snapshotPath = if ([IO.Path]::IsPathRooted($OutputPath)) { [IO.Path]::GetFullPath($OutputPath) } else { [IO.Path]::GetFullPath((Join-Path (Get-Location) $OutputPath)) }
if ($BaselineSnapshot -and $snapshotPath.Equals($BaselineSnapshot,[System.StringComparison]::OrdinalIgnoreCase)) {
    throw 'OutputPath must not overwrite the BaselineSnapshot.'
}
if ($CreateBaselineOnly -and (Test-Path -LiteralPath $snapshotPath)) {
    throw "Baseline output already exists; choose a new path to preserve the previous snapshot: $snapshotPath"
}

$backendUri = $null
if (-not [Uri]::TryCreate($BackendBaseUrl.TrimEnd('/'), [UriKind]::Absolute, [ref]$backendUri)) {
    throw 'BackendBaseUrl must be an absolute HTTP(S) URL.'
}
if ($backendUri.Scheme -ne 'https' -and -not (
    $backendUri.Scheme -eq 'http' -and
    ($backendUri.Host -eq '127.0.0.1' -or $backendUri.Host -eq 'localhost' -or $backendUri.Host -eq '::1')
)) {
    throw 'Cognitive Memory snapshot evaluation requires HTTPS; HTTP is allowed only for localhost.'
}
if ($backendUri.UserInfo -or $backendUri.Query -or $backendUri.Fragment) {
    throw 'BackendBaseUrl must not contain credentials, query, or fragment components.'
}

$baseline = $null
if ($BaselineSnapshot) {
    $baselineDocument = Get-Content -LiteralPath $BaselineSnapshot -Raw | ConvertFrom-Json -ErrorAction Stop
    $baseline = if ($baselineDocument.snapshot) { $baselineDocument.snapshot } else { $baselineDocument }
    if ($baseline.schema_version -ne 1 -or $baseline.snapshot_type -ne 'crai_cognitive_memory_metadata_snapshot' -or $null -eq $baseline.experiences) {
        throw 'Baseline snapshot schema or type is unsupported.'
    }
}

Add-Type -AssemblyName System.Net.Http
$client = [System.Net.Http.HttpClient]::new()
$client.Timeout = [TimeSpan]::FromSeconds(60)
$client.DefaultRequestHeaders.Accept.ParseAdd('application/json')
[void]$client.DefaultRequestHeaders.TryAddWithoutValidation('x-crai-control-token',$ControlToken)
$base = $backendUri.GetLeftPart([UriPartial]::Authority).TrimEnd('/')
if ($baseline -and $baseline.backend_base_url -ne $base) {
    throw 'Baseline snapshot belongs to a different Backend URL; refusing cross-instance memory comparison.'
}
if ($baseline) {
    $baselineIds = @($baseline.experiences | ForEach-Object { [string]$_.id })
    if (@($baselineIds | Where-Object { [string]::IsNullOrWhiteSpace($_) }).Count -gt 0) {
        throw 'Baseline snapshot contains an empty experience ID.'
    }
    $uniqueBaselineIds = @($baselineIds | Select-Object -Unique)
    if ($baselineIds.Count -ne $uniqueBaselineIds.Count) {
        throw 'Baseline snapshot contains duplicate experience IDs.'
    }
    $baselineDeletionAuditIds = @($baseline.deletion_audit | ForEach-Object { [string]$_.id })
    if (@($baselineDeletionAuditIds | Where-Object { [string]::IsNullOrWhiteSpace($_) }).Count -gt 0) {
        throw 'Baseline snapshot contains an empty deletion-audit ID.'
    }
    $uniqueBaselineDeletionAuditIds = @($baselineDeletionAuditIds | Select-Object -Unique)
    if ($baselineDeletionAuditIds.Count -ne $uniqueBaselineDeletionAuditIds.Count) {
        throw 'Baseline snapshot contains duplicate deletion-audit IDs.'
    }
}
$started = [DateTime]::UtcNow
$experiences = [System.Collections.Generic.List[object]]::new()
$deletionAudit = [System.Collections.Generic.List[object]]::new()
$failure = $null

function Invoke-CognitiveMemoryGet {
    param([string]$Path)
    $response = $client.GetAsync($base + $Path).GetAwaiter().GetResult()
    try {
        $raw = $response.Content.ReadAsStringAsync().GetAwaiter().GetResult()
        $parsed = $null
        if ($raw) { try { $parsed = $raw | ConvertFrom-Json -ErrorAction Stop } catch { $parsed = $null } }
        if (-not $response.IsSuccessStatusCode) {
            $message = if ($parsed.error) { [string]$parsed.error } else { $raw }
            throw "Cognitive Memory API HTTP $([int]$response.StatusCode): $message"
        }
        return $parsed
    } finally {
        $response.Dispose()
    }
}

try {
    $cursorCreated = $null
    $cursorId = $null
    $previousCursorCreated = $null
    $previousCursorId = $null
    $exportedExperienceIds = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
    $pageCount = 0
    $deletionAuditTruncated = $false
    $profileFingerprint = $null
    do {
        $pageCount++
        if ($pageCount -gt 1000) { throw 'Cognitive Memory export exceeded 1,000 pages.' }
        $query = "?limit=$PageSize"
        if ($cursorCreated -and $cursorId) {
            $query += '&after_created_at=' + [Uri]::EscapeDataString($cursorCreated)
            $query += '&after_id=' + [Uri]::EscapeDataString($cursorId)
        }
        $page = Invoke-CognitiveMemoryGet -Path ('/api/cognitive/memory/export' + $query)
        if ($page.schema_version -ne 1 -or $page.scope -ne 'cognitive_memory_source_of_truth') {
            throw 'Cognitive Memory export returned an unsupported schema or scope.'
        }
        $pageExperiences = @($page.experiences)
        foreach ($item in $pageExperiences) {
            $experienceId = [string]$item.id
            if ([string]::IsNullOrWhiteSpace($experienceId) -or -not $exportedExperienceIds.Add($experienceId)) {
                throw 'Cognitive Memory export returned an empty or duplicate experience ID; refusing an ambiguous snapshot.'
            }
            $lifecycle = @($item.lifecycle_events)
            $latestLifecycle = if ($lifecycle.Count -gt 0) { $lifecycle[0] } else { $null }
            $experiences.Add([pscustomobject]@{
                id = [string]$item.id
                category = [string]$item.category
                created_at = [string]$item.created_at
                verification_status = [string]$item.verification_status
                verified_at_unix = $item.verified_at_unix
                artifact_sha256 = [string]$item.artifact_sha256
                source_run_id = $item.source_run_id
                verification_run_id = $item.verification_run_id
                lifecycle_state = if ($latestLifecycle) { [string]$latestLifecycle.state } else { 'quarantined' }
                lifecycle_event_count = $lifecycle.Count
                lifecycle_events_truncated = [bool]$item.lifecycle_events_truncated
                latest_lifecycle_event_id = if ($latestLifecycle) { [string]$latestLifecycle.id } else { $null }
                latest_lifecycle_created_at_unix = if ($latestLifecycle) { $latestLifecycle.created_at_unix } else { $null }
            })
        }
        if ($pageCount -eq 1) {
            $deletionAuditTruncated = [bool]$page.deletion_audit_truncated
            foreach ($entry in @($page.deletion_audit)) {
                $deletionAudit.Add([pscustomobject]@{
                    id = [string]$entry.id
                    experience_id = [string]$entry.experience_id
                    category = [string]$entry.category
                    lifecycle_event_count = [int]$entry.lifecycle_event_count
                    deleted_at_unix = [int64]$entry.deleted_at_unix
                })
            }
            if ($null -ne $page.profile) {
                $profileJson = $page.profile | ConvertTo-Json -Depth 16 -Compress
                $sha = [Security.Cryptography.SHA256]::Create()
                try {
                    $profileBytes = [Text.Encoding]::UTF8.GetBytes($profileJson)
                    $profileFingerprint = ([BitConverter]::ToString($sha.ComputeHash($profileBytes))).Replace('-','').ToLowerInvariant()
                } finally { $sha.Dispose() }
            }
        }
        $hasMore = [bool]$page.has_more
        $cursorCreated = [string]$page.next_after_created_at
        $cursorId = [string]$page.next_after_id
        if ($hasMore) {
            if (-not $cursorCreated -or -not $cursorId -or $pageExperiences.Count -eq 0) {
                throw 'Cognitive Memory export reported has_more without a non-empty page and valid cursor.'
            }
            $lastExperience = $pageExperiences[$pageExperiences.Count - 1]
            if ([string]$lastExperience.created_at -cne $cursorCreated -or [string]$lastExperience.id -cne $cursorId) {
                throw 'Cognitive Memory export cursor does not identify the final experience in its page.'
            }
            if ($null -ne $previousCursorCreated) {
                $createdComparison = [string]::CompareOrdinal($cursorCreated, $previousCursorCreated)
                $idComparison = if ($createdComparison -eq 0) { [string]::CompareOrdinal($cursorId, $previousCursorId) } else { 0 }
                if ($createdComparison -lt 0 -or ($createdComparison -eq 0 -and $idComparison -le 0)) {
                    throw 'Cognitive Memory export cursor did not advance; refusing a repeated or reordered page.'
                }
            }
            $previousCursorCreated = $cursorCreated
            $previousCursorId = $cursorId
        }
    } while ($hasMore)

    $hierarchyPageCount = 0
    $hierarchyOffset = 0
    $memoryNodeList = [System.Collections.Generic.List[object]]::new()
    $categoryClusterList = [System.Collections.Generic.List[object]]::new()
    $relationList = [System.Collections.Generic.List[object]]::new()
    $memoryNodeIdsSeen = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
    $categoryClusterIdsSeen = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
    $relationIdsSeen = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
    $hierarchyTotals = $null
    $hierarchy = $null
    do {
        $hierarchyPageCount++
        if ($hierarchyPageCount -gt 1000) { throw 'Cognitive Memory hierarchy exceeded 1,000 pages.' }
        $hierarchyPage = Invoke-CognitiveMemoryGet -Path ("/api/cognitive/memory/hierarchy?limit=$PageSize&offset=$hierarchyOffset")
        if (-not $hierarchy) { $hierarchy = $hierarchyPage }
        $pagination = $hierarchyPage.pagination
        if ($null -eq $pagination -or
            $null -eq $pagination.memories -or
            $null -eq $pagination.category_clusters -or
            $null -eq $pagination.relations) {
            throw 'Cognitive Memory hierarchy did not return complete pagination metadata.'
        }
        $pageCollections = @(
            @{ name = 'memories'; items = @($hierarchyPage.memories); contract = $pagination.memories },
            @{ name = 'category_clusters'; items = @($hierarchyPage.category_clusters); contract = $pagination.category_clusters },
            @{ name = 'relations'; items = @($hierarchyPage.relations); contract = $pagination.relations }
        )
        foreach ($collection in $pageCollections) {
            $contract = $collection.contract
            if ($contract.complete -ne $true -or
                [int64]$contract.offset -ne $hierarchyOffset -or
                [int64]$contract.limit -ne $PageSize -or
                [int64]$contract.returned -ne $collection.items.Count) {
                throw "Cognitive Memory hierarchy returned an incomplete or inconsistent $($collection.name) page."
            }
        }
        $currentTotals = @(
            [int64]$pagination.memories.total,
            [int64]$pagination.category_clusters.total,
            [int64]$pagination.relations.total
        )
        if ($null -eq $hierarchyTotals) {
            $hierarchyTotals = $currentTotals
        } elseif (($currentTotals -join ',') -cne ($hierarchyTotals -join ',')) {
            throw 'Cognitive Memory hierarchy totals changed during pagination; refusing a mixed-time snapshot.'
        }
        foreach ($item in @($hierarchyPage.memories)) {
            $id = [string]$item.id
            if ([string]::IsNullOrWhiteSpace($id) -or -not $memoryNodeIdsSeen.Add($id)) {
                throw 'Cognitive Memory hierarchy returned an empty or duplicate memory-node ID.'
            }
            $memoryNodeList.Add($item)
        }
        foreach ($item in @($hierarchyPage.category_clusters)) {
            $id = [string]$item.id
            if ([string]::IsNullOrWhiteSpace($id) -or -not $categoryClusterIdsSeen.Add($id)) {
                throw 'Cognitive Memory hierarchy returned an empty or duplicate category-cluster ID.'
            }
            $categoryClusterList.Add($item)
        }
        foreach ($item in @($hierarchyPage.relations)) {
            $id = [string]$item.id
            if ([string]::IsNullOrWhiteSpace($id) -or -not $relationIdsSeen.Add($id)) {
                throw 'Cognitive Memory hierarchy returned an empty or duplicate relation ID.'
            }
            $relationList.Add($item)
        }
        $hasMore = [bool](
            $pagination.memories.has_more -or
            $pagination.category_clusters.has_more -or
            $pagination.relations.has_more
        )
        if ($hasMore) {
            $nextOffsets = @(
                $pagination.memories.next_offset,
                $pagination.category_clusters.next_offset,
                $pagination.relations.next_offset
            ) | Where-Object { $null -ne $_ } | Select-Object -Unique
            if ($nextOffsets.Count -ne 1) {
                throw 'Cognitive Memory hierarchy page cursors disagree; refusing an inconsistent projection snapshot.'
            }
            $nextOffset = [int64]$nextOffsets[0]
            if ($nextOffset -le $hierarchyOffset) {
                throw 'Cognitive Memory hierarchy pagination did not advance.'
            }
            $hierarchyOffset = $nextOffset
        }
    } while ($hasMore)

    $memoryNodes = $memoryNodeList.ToArray()
    $categoryClusters = $categoryClusterList.ToArray()
    $relations = $relationList.ToArray()
    $tierSummary = @($hierarchy.tiers | ForEach-Object {
        [pscustomobject]@{
            tier = [string]$_.tier
            node_count = [int64]$_.node_count
            mean_confidence = $_.mean_confidence
        }
    })
    $relationSummary = @($hierarchy.relation_summary | ForEach-Object {
        [pscustomobject]@{
            relation_kind = [string]$_.relation_kind
            relation_count = [int64]$_.relation_count
            mean_similarity = $_.mean_similarity
        }
    })
    $experienceIds = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
    foreach ($item in $experiences) { [void]$experienceIds.Add($item.id) }
    $activeExperienceIds = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
    foreach ($item in $experiences) {
        if ($item.lifecycle_state -eq 'active' -or $item.lifecycle_state -eq 'archived') {
            [void]$activeExperienceIds.Add($item.id)
        }
    }
    $projectedExperienceIds = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
    $memoryNodeIds = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
    $orphanProjectionCount = 0
    foreach ($node in $memoryNodes) {
        [void]$memoryNodeIds.Add([string]$node.id)
        if (-not $experienceIds.Contains([string]$node.source_experience_id)) {
            $orphanProjectionCount++
        } else {
            [void]$projectedExperienceIds.Add([string]$node.source_experience_id)
        }
    }
    $missingProjection = @($activeExperienceIds | Where-Object { -not $projectedExperienceIds.Contains($_) })
    $orphanRelationCount = @($relations | Where-Object {
        -not $memoryNodeIds.Contains([string]$_.source_node_id) -or
        -not $memoryNodeIds.Contains([string]$_.target_node_id)
    }).Count
    $lifecycleTruncatedCount = @($experiences | Where-Object { $_.lifecycle_events_truncated }).Count
    $activeExperienceCount = $activeExperienceIds.Count
    $memoryLimit = [int]$hierarchy.pagination.memories.limit
    $memoryTotal = [int64]$hierarchy.pagination.memories.total
    $categoryClusterTotal = [int64]$hierarchy.pagination.category_clusters.total
    $relationTotal = [int64]$hierarchy.pagination.relations.total
    $projectionCoverageComplete = $memoryNodes.Count -eq $memoryTotal -and
        $categoryClusters.Count -eq $categoryClusterTotal -and
        $relations.Count -eq $relationTotal

    $snapshot = [ordered]@{
        schema_version = 1
        snapshot_type = 'crai_cognitive_memory_metadata_snapshot'
        exported_at_utc = [DateTime]::UtcNow.ToString('o')
        exported_at_unix = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
        backend_base_url = $base
        experience_count = $experiences.Count
        active_or_archived_experience_count = $activeExperienceCount
        verified_experience_count = @($experiences | Where-Object { $_.verification_status -eq 'verified' }).Count
        quarantined_experience_count = @($experiences | Where-Object { $_.lifecycle_state -eq 'quarantined' }).Count
        deletion_audit_count = $deletionAudit.Count
        deletion_audit_truncated = $deletionAuditTruncated
        profile_fingerprint_sha256 = $profileFingerprint
        tier_summary = $tierSummary
        relation_summary = $relationSummary
        experiences = @($experiences)
        deletion_audit = @($deletionAudit)
        projection = @{
            memory_limit = $memoryLimit
            memory_total = $memoryTotal
            active_experience_count = $activeExperienceCount
            returned_memory_node_count = $memoryNodes.Count
            category_cluster_total = $categoryClusterTotal
            returned_category_cluster_count = $categoryClusters.Count
            relation_total = $relationTotal
            returned_relation_count = $relations.Count
            hierarchy_page_count = $hierarchyPageCount
            coverage_complete = $projectionCoverageComplete
            missing_active_experience_projection_count = $missingProjection.Count
            orphan_projection_count = $orphanProjectionCount
            orphan_relation_count = $orphanRelationCount
        }
        export = @{
            page_count = $pageCount
            lifecycle_events_truncated_count = $lifecycleTruncatedCount
            deletion_audit_truncated = $deletionAuditTruncated
        }
    }

    $comparison = $null
    $status = 'BASELINE_CREATED'
    if ($baseline) {
        $currentById = @{}
        foreach ($item in $experiences) { $currentById[$item.id] = $item }
        $deletedIds = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
        foreach ($entry in $deletionAudit) { [void]$deletedIds.Add($entry.experience_id) }
        $missingIds = @($baseline.experiences | Where-Object { -not $currentById.ContainsKey([string]$_.id) } | ForEach-Object { [string]$_.id })
        $intentionallyDeleted = @($missingIds | Where-Object { $deletedIds.Contains($_) })
        $unexpectedMissing = @($missingIds | Where-Object { -not $deletedIds.Contains($_) })
        $baselineRetainedExpected = @($baseline.experiences | Where-Object { -not $deletedIds.Contains([string]$_.id) }).Count
        $retainedCount = $baselineRetainedExpected - $unexpectedMissing.Count
        $retention = if ($baselineRetainedExpected -gt 0) { [Math]::Round($retainedCount / [double]$baselineRetainedExpected,4) } else { 1.0 }
        $lifecycleChanges = [System.Collections.Generic.List[object]]::new()
        foreach ($previous in $baseline.experiences) {
            $id = [string]$previous.id
            if ($currentById.ContainsKey($id) -and $previous.lifecycle_state -ne $currentById[$id].lifecycle_state) {
                $lifecycleChanges.Add([pscustomobject]@{
                    experience_id = $id
                    from = [string]$previous.lifecycle_state
                    to = [string]$currentById[$id].lifecycle_state
                })
            }
        }
        $baselineDeletionIds = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
        foreach ($entry in @($baseline.deletion_audit)) { [void]$baselineDeletionIds.Add([string]$entry.id) }
        $newDeletionAudit = @($deletionAudit | Where-Object { -not $baselineDeletionIds.Contains($_.id) })
        $comparison = [ordered]@{
            baseline_experience_count = @($baseline.experiences).Count
            retained_count = $retainedCount
            intentionally_deleted_count = $intentionallyDeleted.Count
            unexpected_missing_count = $unexpectedMissing.Count
            unexpected_missing_ids = $unexpectedMissing
            retention_ratio = $retention
            minimum_retention_ratio = $MinimumRetentionRatio
            lifecycle_state_changes = @($lifecycleChanges)
            new_deletion_audit_entries = $newDeletionAudit.Count
            profile_changed = ($baseline.profile_fingerprint_sha256 -ne $profileFingerprint)
        }
        $structuralIssues = $projectionCoverageComplete -and
            $missingProjection.Count -eq 0 -and
            $orphanProjectionCount -eq 0 -and
            $orphanRelationCount -eq 0 -and
            $lifecycleTruncatedCount -eq 0 -and
            -not $deletionAuditTruncated
        $status = if ($unexpectedMissing.Count -eq 0 -and $retention -ge $MinimumRetentionRatio -and $structuralIssues) { 'PASS' } else { 'FAIL' }
    } else {
        $structuralIssues = $projectionCoverageComplete -and
            $missingProjection.Count -eq 0 -and
            $orphanProjectionCount -eq 0 -and
            $orphanRelationCount -eq 0 -and
            $lifecycleTruncatedCount -eq 0 -and
            -not $deletionAuditTruncated
        if (-not $structuralIssues) { $status = 'BASELINE_INCOMPLETE' }
    }
} catch {
    $failure = $_.Exception.Message
    $status = 'FAIL'
} finally {
    $client.Dispose()
}

$snapshotDirectory = Split-Path -Parent $snapshotPath
if ($snapshotDirectory -and -not (Test-Path -LiteralPath $snapshotDirectory)) { New-Item -ItemType Directory -Path $snapshotDirectory -Force | Out-Null }
$report = [ordered]@{
    schema_version = 1
    evaluation = 'crai_cognitive_memory_longitudinal_snapshot'
    status = $status
    started_at_utc = $started.ToString('o')
    finished_at_utc = [DateTime]::UtcNow.ToString('o')
    backend_base_url = $base
    baseline_snapshot = $BaselineSnapshot
    snapshot = $snapshot
    comparison = $comparison
    failure = $failure
    privacy = @(
        'The snapshot stores memory IDs, category, lifecycle/verification metadata, tier counts, relation counts, and a profile fingerprint only.',
        'Experience situation, decision, rationale, outcome, tags, profile content, and lifecycle evidence text are not copied into the snapshot.',
        'Control tokens are never written to the snapshot or report.'
    )
    limitations = @(
        'This evaluation compares two operator-created snapshots. It does not mutate, consolidate, promote, or delete Cognitive Memory.',
        'A snapshot must be captured after a known Sync/resume cycle to evaluate that cycle. Record the associated operator run ID separately.',
        'The hierarchy API is offset-paginated. This evaluator collects every memory node, category cluster, and relation page and fails closed on incomplete pages, cursor disagreement, changing totals, inconsistent returned counts, duplicate IDs, or missing totals.',
        'The source-of-truth export is cursor-paginated. This evaluator verifies page-local cursor identity, strict cursor advancement, and globally unique experience IDs before accepting a snapshot.'
    )
}
$report | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $snapshotPath -Encoding UTF8
Write-Host "Cognitive Memory Snapshot Evaluation: $status"
Write-Host "Experiences=$($snapshot.experience_count); Active/Archived=$($snapshot.active_or_archived_experience_count); OrphanProjection=$($snapshot.projection.orphan_projection_count); MissingProjection=$($snapshot.projection.missing_active_experience_projection_count)"
Write-Host "Snapshot: $snapshotPath"
if ($failure) { Write-Error $failure }
if ($status -eq 'FAIL' -or $status -eq 'BASELINE_INCOMPLETE') { exit 2 }
