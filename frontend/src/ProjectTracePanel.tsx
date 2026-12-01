import { useCallback, useEffect, useState } from 'react'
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
  status?: string
  actor?: string
  source?: string
  correlation_id?: string | null
  event_hash?: string
  received_at_unix?: number
  evidence_refs?: unknown
  resource_id?: string | null
  strategy?: string
  top_k?: number
  query_execution_id?: string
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

export default function ProjectTracePanel({ projectId }: { projectId: string }) {
  const [trace, setTrace] = useState<TraceResponse | null>(null)
  const [lockStatus, setLockStatus] = useState<LockOrderStatus | null>(null)
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)
  const [filter, setFilter] = useState('all')
  const [expanded, setExpanded] = useState<string | null>(null)
  const [replayIndex, setReplayIndex] = useState<number | null>(null)

  const refresh = useCallback(async () => {
    if (!projectId) return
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
      setTrace(body as TraceResponse)
      try {
        const lockResponse = await fetch('/api/runtime/locks/status', {
          headers,
          cache: 'no-store',
        })
        if (lockResponse.ok) setLockStatus(await lockResponse.json() as LockOrderStatus)
        else setLockStatus(null)
      } catch {
        setLockStatus(null)
      }
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : 'Trace load failed')
    } finally {
      setBusy(false)
    }
  }, [projectId])

  useEffect(() => {
    const task = window.setTimeout(() => { void refresh() }, 0)
    return () => window.clearTimeout(task)
  }, [refresh])

  const events = (trace?.events ?? []).filter((event) => {
    if (filter === 'all' || event.kind === filter || event.source === filter) return true
    const type = event.event_type ?? ''
    if (filter === 'runtime') return type.startsWith('runtime.')
    if (filter === 'memory') return type.startsWith('cognitive.memory.') || type.startsWith('memory.')
    if (filter === 'knowledge') return type.startsWith('knowledge.')
    if (filter === 'security') return type.startsWith('security.') || type.startsWith('permission.')
    if (filter === 'agent') return event.kind === 'agent_run' || event.kind === 'agent_role' || event.kind === 'agent_dispatch'
    return false
  })
  return (
    <section className="project-trace-panel" aria-label="Unified execution trace">
      <div className="project-trace-heading">
        <div>
          <span>UNIFIED EXECUTION TRACE</span>
          <h3>실행 이벤트 타임라인</h3>
          <p>Audit, Agent, Asset, Blender, Game, UI, Runtime, Query Planner, Retrieval 증거를 하나의 시간순으로 확인합니다.</p>
        </div>
        <button type="button" onClick={() => void refresh()} disabled={busy}>{busy ? '불러오는 중…' : '새로고침'}</button>
      </div>
      {error && <div className="project-engineering-error">{error}</div>}
      {trace && (
        <>
          <div className="project-trace-summary">
            <strong>{trace.event_count.toLocaleString()} events</strong>
            <span>{trace.sources.join(' · ')}</span>
            <span>Replay · {trace.replay_contract.mode}</span>
            <span>Audit Chain · {trace.audit_integrity ? (trace.audit_integrity.valid ? 'VALID' : 'INVALID') : 'UNKNOWN'} ({trace.audit_integrity?.checked_events ?? 0}) · V2 {trace.audit_integrity?.hash_versions?.v2_identity_and_actor_bound ?? 0} · Legacy {trace.audit_integrity?.hash_versions?.v1_legacy_unbound ?? 0}</span>
            <span>External Ledger · {trace.cross_system_integrity ? (trace.cross_system_integrity.verified ? 'VALID' : 'INVALID') : 'UNKNOWN'} ({trace.cross_system_integrity?.checked_events ?? 0})</span>
            <span>Live Locks · {lockStatus?.tracked_lock_count ?? lockStatus?.lock_count ?? 0} · Orders {lockStatus?.observed_order_count ?? 0} · Potential Cycles {lockStatus?.cycle_count ?? 0}</span>
          </div>
          <div className="project-trace-filters">
            {['all', 'audit', 'runtime', 'memory', 'knowledge', 'security', 'agent', 'agent_run', 'agent_role', 'agent_dispatch', 'asset_job', 'asset_promotion', 'cross_system_event', 'blender', 'game', 'ui', 'query_execution', 'retrieval_run'].map((kind) => (
              <button key={kind} type="button" className={filter === kind ? 'active' : ''} onClick={() => { setFilter(kind); setReplayIndex(null) }}>
                {kind === 'all' ? 'ALL' : kind.replace('_', ' ').toUpperCase()}
              </button>
            ))}
          </div>
          {replayIndex !== null && events[replayIndex] && (
            <div className="project-trace-replay">
              <div>
                <strong>TRACE TIMELINE · {replayIndex + 1} / {events.length}</strong>
                <span>{events[replayIndex].kind.replace('_', ' ')} · {new Date(events[replayIndex].timestamp_unix * 1000).toLocaleString()}</span>
              </div>
              <pre>{JSON.stringify(events[replayIndex], null, 2)}</pre>
              <div>
                <button type="button" onClick={() => setReplayIndex(Math.max(0, replayIndex - 1))} disabled={replayIndex === 0}>이전 이벤트</button>
                <button type="button" onClick={() => setReplayIndex(Math.min(events.length - 1, replayIndex + 1))} disabled={replayIndex >= events.length - 1}>다음 이벤트</button>
                <button type="button" onClick={() => setReplayIndex(null)}>타임라인 닫기</button>
              </div>
            </div>
          )}
          {!!lockStatus?.potential_deadlock_cycles?.length && <div className="project-trace-replay">
            <strong>Potential Lock-order Cycles</strong>
            {lockStatus.potential_deadlock_cycles.map((cycle, index) => <div key={index}>{cycle.join(' → ')}</div>)}
          </div>}
          <div className="project-trace-events">
            {events.map((event) => (
              <article className="project-trace-event" key={event.kind + ':' + event.id}>
                <div className="project-trace-event-marker" />
                <div className="project-trace-event-main">
                  <div className="project-trace-event-meta">
                    <span>{event.kind.replace('_', ' ')}</span>
                    <time>{new Date(event.timestamp_unix * 1000).toLocaleString()}</time>
                  </div>
                  <strong>{event.event_type ?? event.status ?? event.strategy ?? event.id}</strong>
                  <small>{event.source ? `Source · ${event.source}` : ''}{event.actor ? ` · Actor · ${event.actor}` : ''}{event.role ? ` · Role · ${event.role}` : ''}{event.stage ? ` · Stage · ${event.stage}` : ''}{event.correlation_id ? ` · Correlation · ${event.correlation_id}` : ''}{!event.source && !event.actor && !event.role && !event.stage && !event.correlation_id ? (event.task_id ?? event.resource_id ?? event.query_execution_id ?? event.id) : ''}</small>
                  {event.output?.arbitration && <small>
                    Arbitration · {event.output.arbitration.status ?? 'unknown'} · grounded {((event.output.arbitration.summary?.evidence_grounding_rate ?? 0) * 100).toFixed(0)}% · deferred {((event.output.arbitration.summary?.deferral_rate ?? 0) * 100).toFixed(0)}% · blocked {event.output.arbitration.automatic_actions_blocked ? 'yes' : 'no'}
                  </small>}
                  <div className="project-trace-event-actions">
                    <button type="button" onClick={() => setExpanded(expanded === event.id ? null : event.id)}>
                      {expanded === event.id ? '상세 닫기' : '상세 보기'}
                    </button>
                    <button type="button" onClick={() => setReplayIndex(events.findIndex((item) => item.id === event.id && item.kind === event.kind))}>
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
