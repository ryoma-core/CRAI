import { useCallback, useEffect, useRef, useState } from 'react'
import './ProjectTracePanel.css'

type ArbitrationSummary = {
  status?: string
  automatic_actions_blocked?: boolean
  summary?: {
    total_verdicts?: number
    evidence_grounded?: number
    evidence_grounding_rate?: number
    deferral_rate?: number
    invalid_verdicts?: number
  }
}
type AgentRoleOutput = {
  arbitration?: ArbitrationSummary
  summary?: string
}
type TraceEvent = {
  id: string
  timestamp_unix: number
  kind: string
  event_type?: string
  external_event_id?: string
  asset_project_id?: string
  status?: string
  actor?: string
  source?: string
  correlation_id?: string | null
  causation_id?: string | null
  event_hash?: string
  received_at_unix?: number
  evidence_refs?: unknown
  resource_id?: string | null
  strategy?: string
  top_k?: number
  query_execution_id?: string
  title?: string
  category?: string
  situation?: string
  decision?: string
  outcome_text?: string
  verification_status?: string
  root_path?: string
  manifest_sha256?: string
  file_count?: number
  total_files?: number
  attempt_number?: number
  error_summary?: string
  role?: string
  stage?: string
  task_id?: string
  run_id?: string
  output?: AgentRoleOutput | null
  output_preview?: string
  attempt?: number
  lease_epoch?: number
  details?: unknown
  outcome?: unknown
  metadata?: unknown
  replay?: { available: boolean; reason?: string }
}
type LockOrderStatus = {
  lock_count?: number
  tracked_lock_count?: number
  observed_order_count?: number
  cycle_count?: number
  potential_deadlock_cycles?: string[][]
}
type CausalTraceResponse = {
  project_id: string
  target_event_id: string
  event_count: number
  events: Array<{
    id: string
    ledger_rowid?: number
    source: string
    event_type: string
    actor: string
    occurred_at_unix: number
    received_at_unix: number
    correlation_id?: string | null
    payload: unknown
    evidence_refs: unknown
    event_hash: string
  }>
  scan_truncated: boolean
  ancestry_incomplete: boolean
  descendants_incomplete?: boolean
  truncated: boolean
  policy: string
}
type ProjectionResponse = {
  project_id: string
  status: string
  valid: boolean
  mode?: string
  processed_events?: number
  last_rowid?: number
  head_hash?: string | null
  checkpoint_hash?: string
  recovery_reason?: string | null
  ledger_mutated?: boolean
}

type ReconciliationResponse = {
  project_id: string
  source: string
  expected_count: number
  present_count: number
  missing_count: number
  mismatched_count: number
  complete: boolean
  present_events: { external_event_id: string; event_id: string; event_hash: string; event_type?: string; payload_sha256?: string }[]
  missing_external_event_ids: string[]
  mismatched_events: Array<{
    external_event_id: string
    expected_event_type?: string | null
    actual_event_type: string
    expected_payload_sha256?: string | null
    actual_payload_sha256: string
    event_type_mismatch: boolean
    payload_mismatch: boolean
  }>
  policy: string
}

type TraceResponse = {
  project_id: string
  generated_at_unix: number
  event_count: number
  sources: string[]
  events: TraceEvent[]
  replay_contract: { mode: string; automatic_execution: boolean; reason: string }
  audit_integrity?: {
    valid: boolean
    checked_events: number
    first_invalid_event_id?: string | null
    hash_versions?: { v2_identity_and_actor_bound?: number; v1_legacy_unbound?: number }
    legacy_identity_actor_tamper_protection?: string
  }
  cross_system_integrity?: {
    status: string
    verified: boolean
    checked_events: number
    failed_event_id?: string
    reason?: string
    head_hash?: string | null
  }
  limitations: string[]
}

export default function ProjectTracePanel({
  projectId,
  onOpenAssetProject,
  canReconcileProducerEvents = false,
  canRebuildProjection = false,
}: {
  projectId: string
  onOpenAssetProject?: (assetProjectId: string, jobId: string) => void
  canReconcileProducerEvents?: boolean
  canRebuildProjection?: boolean
}) {
  // A project switch is a new panel session. Keying the stateful body resets
  // timeline expansion and playback without cascading setState calls in an effect.
  return (
    <ProjectTracePanelContent
      key={projectId}
      projectId={projectId}
      onOpenAssetProject={onOpenAssetProject}
      canReconcileProducerEvents={canReconcileProducerEvents}
      canRebuildProjection={canRebuildProjection}
    />
  )
}

function ProjectTracePanelContent({
  projectId,
  onOpenAssetProject,
  canReconcileProducerEvents,
  canRebuildProjection,
}: {
  projectId: string
  onOpenAssetProject?: (assetProjectId: string, jobId: string) => void
  canReconcileProducerEvents: boolean
  canRebuildProjection: boolean
}) {
  const [trace, setTrace] = useState<TraceResponse | null>(null)
  const [causalTrace, setCausalTrace] = useState<CausalTraceResponse | null>(null)
  const [causalTraceBusyProjectId, setCausalTraceBusyProjectId] = useState<string | null>(null)
  const [lockStatus, setLockStatus] = useState<LockOrderStatus | null>(null)
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)
  const [reconcileBusy, setReconcileBusy] = useState(false)
  const [reconcileSource, setReconcileSource] = useState('blender')
  const [reconcileIdsText, setReconcileIdsText] = useState('')
  const [reconcileEventsText, setReconcileEventsText] = useState('')
  const [reconciliation, setReconciliation] = useState<ReconciliationResponse | null>(null)
  const [projection, setProjection] = useState<ProjectionResponse | null>(null)
  const [projectionError, setProjectionError] = useState('')
  const [projectionBusy, setProjectionBusy] = useState(false)
  const [filter, setFilter] = useState('all')
  const [correlationFilter, setCorrelationFilter] = useState('')
  const [expanded, setExpanded] = useState<string | null>(null)
  const [replayIndex, setReplayIndex] = useState<number | null>(null)
  const [replayPlaying, setReplayPlaying] = useState(false)
  // Sequence guards prevent slower responses from an older refresh/project from
  // overwriting newer state when requests overlap or the selected project changes.
  const traceRequestSequence = useRef(0)
  const causalRequestSequence = useRef(0)

  // Record only explicit UI actions. The ledger stores evidence, never replayable commands.
  const recordUiEvent = useCallback(async (eventType: string, payload: Record<string, unknown>) => {
    if (!projectId) return
    try {
      const controlToken = window.sessionStorage.getItem('crai-control-token') || ''
      const headers = new Headers({ 'Content-Type': 'application/json', Accept: 'application/json' })
      if (controlToken) headers.set('x-crai-control-token', controlToken)
      await fetch(`/api/projects/${encodeURIComponent(projectId)}/events`, {
        method: 'POST',
        headers,
        keepalive: true,
        body: JSON.stringify({
          source: 'ui',
          event_type: eventType,
          external_event_id: `project-trace:${eventType}:${crypto.randomUUID()}`,
          correlation_id: projectId,
          actor: 'ui:project-trace-panel',
          payload: { component: 'ProjectTracePanel', ...payload },
        }),
      })
    } catch {
      // Observability must never make timeline navigation unavailable.
    }
  }, [projectId])

  const refreshProjection = useCallback(async (signal?: AbortSignal) => {
    if (!projectId) return
    const token = window.sessionStorage.getItem('crai-control-token') || ''
    const headers = new Headers({ Accept: 'application/json' })
    if (token) headers.set('x-crai-control-token', token)
    const response = await fetch(`/api/projects/${encodeURIComponent(projectId)}/events/projection`, { headers, cache: 'no-store', signal })
    const body = await response.json().catch(() => null)
    if (!response.ok) throw new Error(body?.error || 'Projection checkpoint HTTP ' + response.status)
    if (body?.project_id !== projectId) throw new Error('Projection response does not match the selected project')
    setProjection(body as ProjectionResponse)
    setProjectionError('')
  }, [projectId])

  const rebuildProjection = async () => {
    if (!projectId) return
    setProjectionBusy(true)
    setError('')
    try {
      const token = window.sessionStorage.getItem('crai-control-token') || ''
      const headers = new Headers({ Accept: 'application/json' })
      if (token) headers.set('x-crai-control-token', token)
      const response = await fetch(`/api/projects/${encodeURIComponent(projectId)}/events/projection/rebuild`, { method: 'POST', headers })
      const body = await response.json().catch(() => null)
      if (!response.ok) throw new Error(body?.error || 'Projection rebuild HTTP ' + response.status)
      if (body?.project_id !== projectId || body?.ledger_mutated !== false) throw new Error('Projection rebuild response failed project/immutability validation')
      setProjection(body as ProjectionResponse)
      void recordUiEvent('ui.project_trace.projection_rebuilt', { mode: body.mode, processed_events: body.processed_events, last_rowid: body.last_rowid })
    } catch (cause) {
      setProjectionError(cause instanceof Error ? cause.message : 'Projection rebuild failed')
    } finally {
      setProjectionBusy(false)
    }
  }

  const reconcileProducerEvents = async () => {
    const expectedIds = reconcileIdsText.split(/\r?\n/).map((value) => value.trim()).filter(Boolean)
    let expectedEvents: Array<{ external_event_id: string; event_type?: string; payload_sha256?: string }> = []
    if (reconcileEventsText.trim()) {
      try {
        const parsed: unknown = JSON.parse(reconcileEventsText)
        if (!Array.isArray(parsed) || parsed.length < 1 || parsed.length > 500) {
          throw new Error('expected_events는 1개 이상 500개 이하의 JSON 배열이어야 합니다.')
        }
        expectedEvents = parsed.map((item, index) => {
          if (!item || typeof item !== 'object' || Array.isArray(item)) {
            throw new Error(`expected_events[${index}]는 객체여야 합니다.`)
          }
          const value = item as Record<string, unknown>
          const external_event_id = typeof value.external_event_id === 'string' ? value.external_event_id.trim() : ''
          const event_type = typeof value.event_type === 'string' ? value.event_type.trim() : undefined
          const payload_sha256 = typeof value.payload_sha256 === 'string' ? value.payload_sha256.trim().toLowerCase() : undefined
          if (!external_event_id || external_event_id.length > 128) {
            throw new Error(`expected_events[${index}].external_event_id가 비어 있거나 128자를 초과합니다.`)
          }
          if (event_type !== undefined && (!event_type || event_type.length > 128 || !/^[A-Za-z0-9._:-]+$/.test(event_type))) {
            throw new Error(`expected_events[${index}].event_type 형식이 올바르지 않습니다.`)
          }
          if (payload_sha256 !== undefined && !/^[a-f0-9]{64}$/.test(payload_sha256)) {
            throw new Error(`expected_events[${index}].payload_sha256는 SHA-256 16진수 64자여야 합니다.`)
          }
          return { external_event_id, ...(event_type ? { event_type } : {}), ...(payload_sha256 ? { payload_sha256 } : {}) }
        })
      } catch (cause) {
        setError(cause instanceof Error ? cause.message : 'Expected event JSON 형식이 올바르지 않습니다.')
        return
      }
      if (new Set(expectedEvents.map((event) => event.external_event_id)).size !== expectedEvents.length) {
        setError('Expected event JSON에 중복 external_event_id가 있습니다.')
        return
      }
    } else {
      if (expectedIds.length === 0 || expectedIds.length > 500) {
        setError('Producer Event ID는 1개 이상 500개 이하로 입력해 주세요.')
        return
      }
      if (new Set(expectedIds).size !== expectedIds.length) {
        setError('중복 Event ID가 있습니다. 중복을 제거해 주세요.')
        return
      }
    }
    setReconcileBusy(true)
    setError('')
    try {
      const controlToken = window.sessionStorage.getItem('crai-control-token') || ''
      const headers = new Headers({ 'Content-Type': 'application/json', Accept: 'application/json' })
      if (controlToken) headers.set('x-crai-control-token', controlToken)
      const response = await fetch('/api/projects/' + encodeURIComponent(projectId) + '/events/reconcile', {
        method: 'POST',
        headers,
        body: JSON.stringify(expectedEvents.length > 0
          ? { source: reconcileSource, expected_events: expectedEvents }
          : { source: reconcileSource, expected_external_event_ids: expectedIds }),
      })
      const body = await response.json().catch(() => null)
      if (!response.ok) throw new Error(body?.error || 'Producer reconciliation HTTP ' + response.status)
      const result = body as ReconciliationResponse
      if (result.project_id !== projectId || result.source !== reconcileSource) {
        throw new Error('Producer reconciliation response does not match the requested project/source.')
      }
      setReconciliation(result)
      setError('')
      void recordUiEvent('ui.project_trace.producer_reconciliation_completed', {
        source: result.source,
        expected_count: result.expected_count,
        present_count: result.present_count,
        missing_count: result.missing_count,
        mismatched_count: result.mismatched_count,
        complete: result.complete,
      })
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : 'Producer event reconciliation failed')
    } finally {
      setReconcileBusy(false)
    }
  }

  const loadCausalTrace = useCallback(async (eventId: string) => {
    if (!projectId || !eventId) return
    const requestSequence = ++causalRequestSequence.current
    const requestedProjectId = projectId
    setCausalTraceBusyProjectId(requestedProjectId)
    setError('')
    try {
      const controlToken = window.sessionStorage.getItem('crai-control-token') || ''
      const headers = new Headers({ Accept: 'application/json' })
      if (controlToken) headers.set('x-crai-control-token', controlToken)
      const response = await fetch(
        `/api/projects/${encodeURIComponent(projectId)}/events/${encodeURIComponent(eventId)}/trace`,
        { headers, cache: 'no-store' },
      )
      const raw = await response.text()
      let body: unknown
      try { body = raw ? JSON.parse(raw) : null } catch { throw new Error('Causal trace API returned invalid JSON') }
      if (!response.ok) {
        const message = body && typeof body === 'object' && 'error' in body
          ? String((body as { error: unknown }).error)
          : `HTTP ${response.status}`
        throw new Error(message)
      }
      const causalBody = body as CausalTraceResponse
      if (causalBody.project_id !== requestedProjectId || causalBody.target_event_id !== eventId) {
        throw new Error('Causal trace response does not match the requested project/event')
      }
      if (requestSequence !== causalRequestSequence.current) return
      setCausalTrace(causalBody)
      void recordUiEvent('ui.project_trace.causal_trace_opened', {
        target_event_id: eventId,
        event_count: (body as CausalTraceResponse).event_count,
      })
    } catch (cause) {
      if (requestSequence === causalRequestSequence.current) {
        setError(cause instanceof Error ? cause.message : 'Causal trace load failed')
      }
    } finally {
      if (requestSequence === causalRequestSequence.current) setCausalTraceBusyProjectId(null)
    }
  }, [projectId, recordUiEvent])

  const refresh = useCallback(async () => {
    if (!projectId) return
    const requestSequence = ++traceRequestSequence.current
    const requestedProjectId = projectId
    setBusy(true)
    setError('')
    try {
      const controlToken = window.sessionStorage.getItem('crai-control-token') || ''
      const headers = new Headers({ Accept: 'application/json' })
      if (controlToken) headers.set('x-crai-control-token', controlToken)
      const response = await fetch(`/api/projects/${encodeURIComponent(projectId)}/trace`, {
        headers,
        cache: 'no-store',
      })
      const raw = await response.text()
      let body: unknown
      try { body = raw ? JSON.parse(raw) : null } catch { throw new Error('Trace API returned invalid JSON') }
      if (!response.ok) {
        const message = body && typeof body === 'object' && 'error' in body
          ? String((body as { error: unknown }).error)
          : `HTTP ${response.status}`
        throw new Error(message)
      }
      const traceBody = body as TraceResponse
      if (traceBody.project_id !== requestedProjectId) {
        throw new Error('Trace response does not match the requested project')
      }
      if (requestSequence !== traceRequestSequence.current) return
      setTrace(traceBody)
      try {
        const lockResponse = await fetch('/api/runtime/locks/status', {
          headers,
          cache: 'no-store',
        })
        if (requestSequence !== traceRequestSequence.current) return
        if (lockResponse.ok) setLockStatus(await lockResponse.json() as LockOrderStatus)
        else setLockStatus(null)
      } catch {
        if (requestSequence === traceRequestSequence.current) setLockStatus(null)
      }
    } catch (cause) {
      if (requestSequence === traceRequestSequence.current) {
        setError(cause instanceof Error ? cause.message : 'Trace load failed')
      }
    } finally {
      if (requestSequence === traceRequestSequence.current) setBusy(false)
    }
  }, [projectId])

  useEffect(() => {
    const controller = new AbortController()
    const task = window.setTimeout(() => {
      void refreshProjection(controller.signal).catch((cause) => {
        if (controller.signal.aborted) return
        setProjection(null)
        setProjectionError(cause instanceof Error ? cause.message : 'Projection checkpoint load failed')
      })
    }, 0)
    return () => {
      controller.abort()
      window.clearTimeout(task)
    }
  }, [refreshProjection])

  useEffect(() => {
    // Invalidate in-flight work immediately when switching projects.
    traceRequestSequence.current += 1
    causalRequestSequence.current += 1
    // Stale responses are hidden by their project IDs; avoid synchronous state resets in this effect.
    const task = window.setTimeout(() => { void refresh() }, 0)
    return () => window.clearTimeout(task)
  }, [refresh])

  const events = (trace?.events ?? []).filter((event) => {
    const correlation = correlationFilter.trim().toLowerCase()
    if (correlation) {
      const identifiers = [
        event.correlation_id,
        event.query_execution_id,
        event.resource_id,
        event.run_id,
        event.task_id,
      ]
      if (!identifiers.some((value) => value?.toLowerCase().includes(correlation))) return false
    }
    if (filter === 'all' || event.kind === filter || event.source === filter) return true
    const type = event.event_type ?? ''
    if (filter === 'runtime') return type.startsWith('runtime.')
    if (filter === 'memory') return type.startsWith('cognitive.memory.') || type.startsWith('memory.')
    if (filter === 'knowledge') return type.startsWith('knowledge.') || type.startsWith('query.')
    if (filter === 'security') return type.startsWith('security.') || type.startsWith('permission.')
    if (filter === 'policy') return type.startsWith('policy.')
    if (filter === 'agent') return event.kind === 'agent_run' || event.kind === 'agent_role' || event.kind === 'agent_dispatch'
    return false
  })
  // The API returns newest-first for the event list. Evidence playback moves
  // oldest-first so the user can follow the recorded sequence chronologically.
  const replayEvents = [...events].reverse()

  useEffect(() => {
    if (!replayPlaying || replayIndex === null || replayEvents.length === 0
      || replayIndex >= replayEvents.length - 1) return
    const timer = window.setInterval(() => {
      setReplayIndex((index) => index === null
        ? 0
        : Math.min(index + 1, replayEvents.length - 1))
    }, 900)
    return () => window.clearInterval(timer)
  }, [replayPlaying, replayIndex, replayEvents.length])

  const replayAtEnd = replayIndex !== null && replayIndex >= replayEvents.length - 1
  const replayIsPlaying = replayPlaying && !replayAtEnd

  return (
    <section className="project-trace-panel" aria-label="Unified execution trace">
      <div className="project-trace-heading">
        <div>
          <span>UNIFIED EXECUTION TRACE</span>
          <h3>실행 이벤트 타임라인</h3>
          <p>Audit, Agent, Asset, Blender, Game, UI, Runtime, Query, Retrieval, Workspace, Patch, Repair, Snapshot, Memory 증거를 하나의 시간순으로 확인합니다.</p>
        </div>
        <button type="button" onClick={() => { void recordUiEvent('ui.project_trace.refresh_requested', { visible_event_count: events.length }); void refresh() }} disabled={busy}>{busy ? '불러오는 중…' : '새로고침'}</button>
      </div>
      {error && <div className="project-engineering-error">{error}</div>}
      {trace?.project_id === projectId && (
        <>
          <div className="project-trace-summary">
            <strong>{events.length.toLocaleString()} / {trace.event_count.toLocaleString()} events</strong>
            <span>{trace.sources.join(' · ')}</span>
            <span>Replay · {trace.replay_contract.mode}</span>
            <span>Audit Chain · {trace.audit_integrity ? (trace.audit_integrity.valid ? 'VALID' : 'INVALID') : 'UNKNOWN'} ({trace.audit_integrity?.checked_events ?? 0}) · V2 {trace.audit_integrity?.hash_versions?.v2_identity_and_actor_bound ?? 0} · Legacy {trace.audit_integrity?.hash_versions?.v1_legacy_unbound ?? 0}</span>
            <span>External Ledger · {trace.cross_system_integrity ? (trace.cross_system_integrity.verified ? 'VALID' : 'INVALID') : 'UNKNOWN'} ({trace.cross_system_integrity?.checked_events ?? 0})</span>
            <span>Live Locks · {lockStatus?.tracked_lock_count ?? lockStatus?.lock_count ?? 0} · Orders {lockStatus?.observed_order_count ?? 0} · Potential Cycles {lockStatus?.cycle_count ?? 0}</span>
          </div>
          <section className="project-trace-reconciliation" aria-label="Cross-system projection checkpoint">
            <div>
              <strong>CROSS-SYSTEM PROJECTION CHECKPOINT</strong>
              <p>Ledger 이벤트에서 파생 집계를 증분 재구축합니다. 원본 Ledger 이벤트는 수정하거나 재실행하지 않습니다.</p>
            </div>
            <div className="project-trace-reconciliation-controls">
              <span>{projection?.status === 'ready' && projection.valid ? `VALID · rowid ${projection.last_rowid ?? 0}` : projection?.status ?? 'UNKNOWN'}{projection?.mode ? ` · ${projection.mode}` : ''}{projection?.processed_events !== undefined ? ` · +${projection.processed_events} events` : ''}</span>
              <button type="button" onClick={() => void refreshProjection().catch((cause) => setProjectionError(cause instanceof Error ? cause.message : 'Projection load failed'))} disabled={projectionBusy}>상태 조회</button>
              <button type="button" onClick={() => void rebuildProjection()} disabled={projectionBusy || !canRebuildProjection || !window.sessionStorage.getItem('crai-control-token')}>{projectionBusy ? '재구축 중…' : '증분 재구축'}</button>
            </div>
            {projectionError && <div className="project-engineering-error" role="alert">Projection: {projectionError}</div>}
            {projection?.checkpoint_hash && <div className="project-trace-reconciliation-result">
              <span>Checkpoint SHA-256 · {projection.checkpoint_hash}</span>
              <span>Ledger head · {projection.head_hash || 'EMPTY'}</span>
              {projection.recovery_reason && <span>Recovery · {projection.recovery_reason}</span>}
            </div>}
          </section>
          <section className="project-trace-reconciliation" aria-label="Producer event reconciliation">
            <div>
              <strong>PRODUCER EVENT RECONCILIATION</strong>
              <p>외부 Producer가 기대하는 Event ID를 Ledger와 대조합니다. 조회 API는 기존 이벤트를 변경하지 않으며, UI 실행 이력은 별도 감사 이벤트로 기록될 수 있습니다.</p>
            </div>
            <div className="project-trace-reconciliation-controls">
              <select aria-label="Event producer source" value={reconcileSource} onChange={(event) => { setReconcileSource(event.target.value); setReconciliation(null) }}>
                {['blender', 'game', 'ui', 'runtime', 'asset', 'agent', 'knowledge', 'policy'].map((source) => <option key={source} value={source}>{source}</option>)}
              </select>
              <textarea
                aria-label="Expected external event IDs"
                placeholder={'한 줄에 하나씩 Event ID 입력\n예: export-2026-12-01-00042'}
                value={reconcileIdsText}
                onChange={(event) => { setReconcileIdsText(event.target.value); setReconciliation(null) }}
                rows={3}
              />
              <textarea
                aria-label="Expected producer events with optional integrity expectations"
                placeholder={'선택 사항: 더 강한 대조를 위한 JSON 배열\n[{"external_event_id":"job-42","event_type":"asset.completed","payload_sha256":"64자리 SHA-256"}]'}
                value={reconcileEventsText}
                onChange={(event) => { setReconcileEventsText(event.target.value); setReconciliation(null) }}
                rows={3}
              />
              <small>JSON을 입력하면 ID 목록 대신 event_type 및 payload_sha256까지 검증합니다. SHA-256은 Ledger의 payload + evidence_refs fingerprint와 일치해야 합니다.</small>
              <button type="button" onClick={() => void reconcileProducerEvents()} disabled={reconcileBusy || !canReconcileProducerEvents || !window.sessionStorage.getItem('crai-control-token') || (!reconcileIdsText.trim() && !reconcileEventsText.trim())}>
                {reconcileBusy ? '대조 중…' : 'Ledger 대조'}
              </button>
            </div>
            {reconciliation && (
              <div className="project-trace-reconciliation-result">
                <strong>{reconciliation.complete ? 'COMPLETE' : 'INCOMPLETE'} · {reconciliation.present_count}/{reconciliation.expected_count}</strong>
                <span>누락 {reconciliation.missing_count}개 · 불일치 {reconciliation.mismatched_count}개 · {reconciliation.policy}</span>
                {reconciliation.missing_external_event_ids.length > 0 && (
                  <pre>{'MISSING\n' + reconciliation.missing_external_event_ids.join('\n')}</pre>
                )}
                {reconciliation.mismatched_events.length > 0 && (
                  <pre>{'MISMATCHED\n' + reconciliation.mismatched_events.map((event) => [
                    event.external_event_id,
                    event.event_type_mismatch ? `event_type: expected=${event.expected_event_type ?? '(any)'} actual=${event.actual_event_type}` : '',
                    event.payload_mismatch ? `payload_sha256: expected=${event.expected_payload_sha256 ?? '(any)'} actual=${event.actual_payload_sha256}` : '',
                  ].filter(Boolean).join(' · ')).join('\n')}</pre>
                )}
              </div>
            )}
          </section>
          <div className="project-trace-filters">
            <input
              aria-label="Correlation ID filter"
              placeholder="QueryExecution / correlation ID"
              value={correlationFilter}
              onChange={(event) => { setCorrelationFilter(event.target.value); setReplayIndex(null); setReplayPlaying(false) }}
            />
            {['all', 'audit', 'runtime', 'memory', 'knowledge', 'security', 'agent', 'agent_run', 'agent_role', 'agent_dispatch', 'asset_job', 'asset_promotion', 'cross_system_event', 'policy', 'blender', 'game', 'ui', 'query_execution', 'retrieval_run', 'patch_batch', 'workspace_scan', 'project_snapshot', 'repair_attempt', 'repair_run', 'cognitive_experience'].map((kind) => (
              <button key={kind} type="button" className={filter === kind ? 'active' : ''} onClick={() => { void recordUiEvent('ui.project_trace.filter_changed', { filter: kind }); setFilter(kind); setReplayIndex(null); setReplayPlaying(false) }}>
                {kind === 'all' ? 'ALL' : kind.replace('_', ' ').toUpperCase()}
              </button>
            ))}
          </div>
          {replayIndex !== null && replayEvents[replayIndex] && (
            <div className="project-trace-replay">
              <div>
                <strong>READ-ONLY EVIDENCE PLAYBACK · {replayIndex + 1} / {replayEvents.length}</strong>
                <span>{replayEvents[replayIndex].kind.replace('_', ' ')} · {new Date(replayEvents[replayIndex].timestamp_unix * 1000).toLocaleString()}</span>
              </div>
              <input
                aria-label="Evidence playback position"
                type="range"
                min={0}
                max={Math.max(0, replayEvents.length - 1)}
                value={replayIndex}
                onChange={(event) => { setReplayPlaying(false); setReplayIndex(Number(event.target.value)) }}
              />
              <pre>{JSON.stringify(replayEvents[replayIndex], null, 2)}</pre>
              <div>
                <button type="button" onClick={() => setReplayIndex(0)}>처음부터</button>
                <button type="button" onClick={() => {
                  if (replayIsPlaying) {
                    void recordUiEvent('ui.project_trace.playback_paused', { position: replayIndex, event_kind: replayEvents[replayIndex]?.kind })
                    setReplayPlaying(false)
                  } else {
                    if (replayAtEnd) setReplayIndex(0)
                    void recordUiEvent('ui.project_trace.playback_started', { position: replayAtEnd ? 0 : replayIndex, event_kind: replayEvents[replayAtEnd ? 0 : replayIndex]?.kind, event_count: replayEvents.length })
                    setReplayPlaying(true)
                  }
                }} disabled={replayEvents.length < 2}>
                  {replayIsPlaying ? '일시정지' : '재생'}
                </button>
                <button type="button" onClick={() => { setReplayPlaying(false); setReplayIndex(Math.max(0, replayIndex - 1)) }} disabled={replayIndex === 0}>이전 이벤트</button>
                <button type="button" onClick={() => { setReplayPlaying(false); setReplayIndex(Math.min(replayEvents.length - 1, replayIndex + 1)) }} disabled={replayIndex >= replayEvents.length - 1}>다음 이벤트</button>
                <button type="button" onClick={() => { setReplayPlaying(false); setReplayIndex(null) }}>타임라인 닫기</button>
              </div>
              <span>이 재생은 저장된 증거 이벤트만 시간순으로 보여주며 명령 실행이나 프로젝트 변경은 수행하지 않습니다.</span>
            </div>
          )}
          {causalTrace?.project_id === projectId && <div className="project-trace-replay">
            <div>
              <strong>CAUSAL EVENT NEIGHBORHOOD · {causalTrace.event_count} EVENTS</strong>
              <button type="button" onClick={() => setCausalTrace(null)}>닫기</button>
            </div>
            <small>Target · {causalTrace.target_event_id} · {causalTrace.policy}</small>
            {(causalTrace.truncated || causalTrace.ancestry_incomplete) && <small>
              일부 인과관계가 조회 한도 또는 보존된 이벤트 범위를 벗어났습니다.
              {causalTrace.scan_truncated ? ' Scan limit reached.' : ''}
              {causalTrace.ancestry_incomplete ? ' Parent chain is incomplete, unavailable, cyclic, or beyond the depth limit.' : ''}
              {causalTrace.descendants_incomplete ? ' Descendant expansion reached its depth or event limit.' : ''}
            </small>}
            {causalTrace.events.map((event) => <article key={event.id}>
              <strong>{event.event_type}</strong>
              <span>{event.source} · {event.actor} · {new Date(event.received_at_unix * 1000).toLocaleString()}</span>
              <small>{event.id} · {event.correlation_id ?? 'no correlation id'}</small>
            </article>)}
          </div>}
          {!!lockStatus?.potential_deadlock_cycles?.length && <div className="project-trace-replay">
            <strong>Potential Lock-order Cycles</strong>
            {lockStatus.potential_deadlock_cycles.map((cycle, index) => <div key={index}>{cycle.join(' → ')}</div>)}
          </div>}
          <div className="project-trace-events">
            {events.map((event) => (
              <article
                className="project-trace-event"
                key={event.kind + ':' + event.id}
                data-trace-event-id={event.id}
                data-trace-event-kind={event.kind}
              >
                <div className="project-trace-event-marker" />
                <div className="project-trace-event-main">
                  <div className="project-trace-event-meta">
                    <span>{event.kind.replace('_', ' ')}</span>
                    <time>{new Date(event.timestamp_unix * 1000).toLocaleString()}</time>
                  </div>
                  <strong>{event.event_type ?? event.title ?? event.status ?? event.strategy ?? event.id}</strong>
                  <small>{event.source ? `Source · ${event.source}` : ''}{event.actor ? ` · Actor · ${event.actor}` : ''}{event.role ? ` · Role · ${event.role}` : ''}{event.stage ? ` · Stage · ${event.stage}` : ''}{event.correlation_id ? ` · Correlation · ${event.correlation_id}` : ''}{event.causation_id ? ` · Caused by · ${event.causation_id}` : ''}{!event.source && !event.actor && !event.role && !event.stage && !event.correlation_id && !event.causation_id ? (event.task_id ?? event.resource_id ?? event.query_execution_id ?? event.id) : ''}</small>
                  {event.causation_id && trace?.events.some(parent => parent.id === event.causation_id && parent.kind === 'cross_system_event') && <div className="project-trace-event-actions">
                    <button type="button" onClick={() => { setFilter('all'); setCorrelationFilter(''); setExpanded(event.causation_id ?? null) }}>
                      원인 이벤트 보기
                    </button>
                  </div>}
                  {event.output?.arbitration && <small>
                    Arbitration · {event.output.arbitration.status ?? 'unknown'} · grounded {((event.output.arbitration.summary?.evidence_grounding_rate ?? 0) * 100).toFixed(0)}% · deferred {((event.output.arbitration.summary?.deferral_rate ?? 0) * 100).toFixed(0)}% · blocked {event.output.arbitration.automatic_actions_blocked ? 'yes' : 'no'}
                  </small>}
                  {event.kind === 'cross_system_event' && <div className="project-trace-event-actions">
                    <button type="button" disabled={causalTraceBusyProjectId === projectId} onClick={() => { void loadCausalTrace(event.id) }}>
                      {causalTraceBusyProjectId === projectId ? '인과관계 조회 중…' : '인과관계 추적'}
                    </button>
                  </div>}
                  {event.kind === 'asset_job' && event.asset_project_id && onOpenAssetProject && <div className="project-trace-event-actions">
                    <button type="button" onClick={() => onOpenAssetProject(event.asset_project_id!, event.id)}>
                      Asset Studio에서 작업 열기
                    </button>
                  </div>}
                  <div className="project-trace-event-actions">
                    <button type="button" onClick={() => { const opening = expanded !== event.id; if (opening) void recordUiEvent('ui.project_trace.event_inspected', { event_kind: event.kind, event_id: event.id }); setExpanded(opening ? event.id : null) }}>
                      {expanded === event.id ? '상세 닫기' : '상세 보기'}
                    </button>
                    <button type="button" onClick={() => { const index = replayEvents.findIndex((item) => item.id === event.id && item.kind === event.kind); void recordUiEvent('ui.project_trace.event_selected_for_playback', { event_kind: event.kind, event_id: event.id, position: index }); setReplayPlaying(false); setReplayIndex(index) }}>
                      이 이벤트부터 보기
                    </button>
                  </div>
                  {expanded === event.id && <pre>{JSON.stringify(event, null, 2)}</pre>}
                </div>
              </article>
            ))}
            {events.length === 0 && <p className="project-trace-empty">선택한 종류의 이벤트가 없습니다.</p>}
          </div>
          <p className="project-trace-limit">{trace.replay_contract.reason}</p>
        </>
      )}
    </section>
  )
}
