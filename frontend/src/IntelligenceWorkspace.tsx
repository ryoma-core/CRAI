import { useCallback, useEffect, useState } from 'react'
import './IntelligenceWorkspace.css'

type Project = { id: string; name: string }
type ResourceSample = Record<string, unknown> & {
  id?: string
  observed_at_unix?: number
  cpu_percent?: number
  memory_percent?: number
  free_memory_mb?: number
  gpu_memory_percent?: number | null
  process_cpu_percent?: number | null
  process_memory_mb?: number | null
  agent_running?: number | null
  agent_queued?: number | null
  llm_ttft_ms?: number | null
  llm_inference_latency_ms?: number | null
  llm_tokens_per_second?: number | null
  llm_queue_wait_ms?: number | null
  diagnosis?: { status?: string; bottlenecks?: { component?: string; severity?: string; evidence?: unknown }[]; recommended_actions?: string[] }
  agent_attribution?: Record<string, unknown> | null
}
type ResourceStatus = {
  latest_sample: ResourceSample | null
  bottleneck_diagnosis?: ResourceSample['diagnosis']
  host_pressure_severity?: string
  host_effective_llm_admission_limit?: number
  runtime_admission?: { max_in_flight?: number; adaptive_max_in_flight?: number; available_slots?: number; active_requests?: number; queued_requests?: number }
  llm_telemetry?: { request_latency_ms?: number | null; inference_latency_ms?: number | null; ttft_ms?: number | null; tokens_per_second?: number | null; completion_tokens?: number | null; age_seconds?: number }
  recovery_verification?: { status?: string; verified?: boolean; configured_llm_admission_limit?: number; runtime_effective_llm_admission_limit?: number }
  orchestration?: { recommended_parallelism?: number; decision?: string; applied_actions?: string[] }
}
const metric = (value: unknown, unit = '') =>
  typeof value === 'number' && Number.isFinite(value) ? value.toLocaleString(undefined, { maximumFractionDigits: 1 }) + unit : 'UNKNOWN'
type Profile = { personality: Record<string, unknown>; philosophy: Record<string, unknown>; communication: Record<string, unknown>; boundaries: Record<string, unknown> }
type Experience = { id: string; category: string; situation: string; decision: string; rationale: string; outcome: string; tags: string[]; confidence: number; created_at: string }
type DomainPack = { id: string; name: string; description: string; focus: string[]; source_policy: string[]; evaluation: string[]; instructions: string }
type Grant = { id: string; capability: string; resource_scope: string; expires_at_unix: number | null; one_time: boolean; consumed_at_unix: number | null; revoked_at_unix: number | null }
type AuditEvent = { id: string; event_type: string; resource_id: string | null; actor: string; event_hash: string; created_at_unix: number }
type MemoryExportLifecycleEvent = { evidence_truncated?: boolean }
type MemoryExportExperience = Record<string, unknown> & {
  lifecycle_events_truncated?: boolean
  lifecycle_events?: MemoryExportLifecycleEvent[]
}
type MemoryExportPage = {
  profile: Profile | null
  experiences: MemoryExportExperience[]
  next_after_created_at: string | null
  next_after_id: string | null
  has_more: boolean
  deletion_audit: Record<string, unknown>[]
  deletion_audit_truncated: boolean
}
type MemoryHierarchyPage = {
  total: number
  limit: number
  offset: number
  returned: number
  complete: boolean
  has_more: boolean
  next_offset: number | null
}
type MemoryHierarchy = {
  tiers: { tier: string; node_count: number; mean_confidence: number | null; latest_update_unix: number | null }[]
  tier_roots: { id: string; tier: string }[]
  category_clusters: { id: string; parent_id: string | null; tier: string; category: string; confidence: number; summary: Record<string, unknown> }[]
  memories: { id: string; tier: string; category: string; confidence: number; outcome_class: string; content: { retention?: { score?: number } } }[]
  relations: { id: string; relation_kind: string; similarity: number; source_category: string; target_category: string; algorithm_version: string }[]
  relation_summary: { relation_kind: string; relation_count: number; mean_similarity: number | null }[]
  pagination: {
    limit: number
    offset: number
    memories: MemoryHierarchyPage
    category_clusters: MemoryHierarchyPage
    relations: MemoryHierarchyPage
  }
}
type GraphTraversal = {
  path_count: number
  depth_limit: number
  paths: {
    seed_entity: string
    target_entity_id: string
    depth: number
    nodes: string[]
    confidence_bottleneck: number
    mean_relation_confidence: number
    relations: { predicate: string; subject: string; object: string; source_claim_status: string; source_url?: string | null }[]
  }[]
  policy: string
}


const API = '/api'
const emptyProfile: Profile = {
  personality: { preferred_explanation_depth: 'deep', verbosity: 'medium', learning_style: 'mechanism-first' },
  philosophy: { decision_priorities: ['correctness', 'evidence', 'safety', 'maintainability'], risk_tolerance: 'conservative' },
  communication: { language: 'ko-KR', tone: 'direct', technical_terms: 'preserve-original' },
  boundaries: { require_approval_for_file_writes: true, allow_shell_execution: false, require_test_evidence_before_verified: true },
}

async function request<T>(path: string, init?: RequestInit): Promise<T> {
  const headers = new Headers(init?.headers)
  if (init?.body) headers.set('Content-Type', 'application/json')
  if (path.includes('/permission-grants') || path.includes('/execution-audit') || path.includes('/cognitive/memory/export')) {
    const token = window.sessionStorage.getItem('crai-control-token') || ''
    if (token) headers.set('x-crai-control-token', token)
  }
  const response = await fetch(API + path, { ...init, headers })
  const data = await response.json().catch(() => null)
  if (!response.ok) throw new Error(data?.error || data?.details || 'HTTP ' + response.status)
  return data as T
}
const pretty = (value: unknown) => JSON.stringify(value ?? {}, null, 2)
const currentTimeMs = () => Date.now()

export default function IntelligenceWorkspace({ projects, initialProjectId }: { projects: Project[]; initialProjectId?: string | null }) {
  const [tab, setTab] = useState<'cognitive' | 'domains' | 'security' | 'resources'>('cognitive')
  const [profileDraft, setProfileDraft] = useState<Record<keyof Profile, string>>({ personality: '{}', philosophy: '{}', communication: '{}', boundaries: '{}' })
  const [experiences, setExperiences] = useState<Experience[]>([])
  const [memoryHierarchy, setMemoryHierarchy] = useState<MemoryHierarchy | null>(null)
  const [memoryHierarchyOffset, setMemoryHierarchyOffset] = useState(0)
  const [graphQuery, setGraphQuery] = useState('')
  const [graphDepth, setGraphDepth] = useState('2')
  const [graphTraversal, setGraphTraversal] = useState<GraphTraversal | null>(null)
  const [domains, setDomains] = useState<DomainPack[]>([])
  const [domainEvaluation, setDomainEvaluation] = useState<{ total: number; passed: number; failed: number; accuracy: number; results: { case: string; expected: string; actual: string; passed: boolean }[] } | null>(null)
  const [selectedDomain, setSelectedDomain] = useState('')
  const [selectedProjectOverride, setSelectedProject] = useState('')
  const selectedProject = selectedProjectOverride || initialProjectId || projects[0]?.id || ''
  const [now, setNow] = useState(0)
  const [grants, setGrants] = useState<Grant[]>([])
  const [audit, setAudit] = useState<AuditEvent[]>([])
  const [auditLoadError, setAuditLoadError] = useState('')
  const [resourceStatus, setResourceStatus] = useState<ResourceStatus | null>(null)
  const [resourceSamples, setResourceSamples] = useState<ResourceSample[]>([])
  const [resourceError, setResourceError] = useState('')
  const [grantPermission, setGrantPermission] = useState<'workspace.read' | 'workspace.write' | 'process.execute'>('workspace.read')
  const [codeExecutionAcknowledged, setCodeExecutionAcknowledged] = useState(false)
  const [grantScope, setGrantScope] = useState('project')
  const [grantTtl, setGrantTtl] = useState('3600')
  const [oneTime, setOneTime] = useState(false)
  const hasActiveProjectGrant = (capability: string) => now > 0 && grants.some((grant) =>
    grant.capability === capability &&
    grant.resource_scope === 'project' &&
    grant.revoked_at_unix == null &&
    (grant.expires_at_unix == null || grant.expires_at_unix * 1000 > now) &&
    (!grant.one_time || grant.consumed_at_unix == null),
  )
  const hasWorkspaceReadGrant = hasActiveProjectGrant('workspace.read')
  const [experience, setExperience] = useState({ category: 'engineering/general', situation: '', decision: '', rationale: '', outcome: '', tags: '', confidence: '0.5' })
  const [busy, setBusy] = useState(false)
  const [notice, setNotice] = useState('')
  const [error, setError] = useState('')
  const [auditCheck, setAuditCheck] = useState<{ valid: boolean; checked_events: number; first_invalid_event_id: string | null } | null>(null)
  const [controlTokenDraft, setControlTokenDraft] = useState(() => window.sessionStorage.getItem('crai-control-token') || '')
  const [controlTokenActive, setControlTokenActive] = useState(() => Boolean(window.sessionStorage.getItem('crai-control-token')))

  useEffect(() => {
    const syncControlToken = () => setControlTokenActive(Boolean(window.sessionStorage.getItem('crai-control-token')))
    window.addEventListener('crai-control-token-updated', syncControlToken)
    return () => window.removeEventListener('crai-control-token-updated', syncControlToken)
  }, [])

  const loadProfile = useCallback(async () => {
    const data = await request<{ profile: Profile }>('/cognitive/profile')
    return data.profile || emptyProfile
  }, [])
  const loadExperiences = useCallback(async () => {
    const data = await request<{ items: Experience[] }>('/cognitive/experiences?limit=100')
    return data.items || []
  }, [])
  const loadMemoryHierarchy = useCallback(async (offset = 0) => {
    const query = new URLSearchParams({ limit: '200', offset: String(offset) })
    return request<MemoryHierarchy>('/cognitive/memory/hierarchy?' + query.toString())
  }, [])

  const traverseKnowledgeGraph = async () => {
    if (graphQuery.trim().length < 2) {
      setError('Graph 검색어는 두 글자 이상 입력해 주세요.')
      return
    }
    setBusy(true)
    setError('')
    setNotice('')
    try {
      const query = new URLSearchParams({ q: graphQuery.trim(), depth: graphDepth, limit: '50' })
      const result = await request<GraphTraversal>('/knowledge/graph/traverse?' + query.toString())
      setGraphTraversal(result)
      setNotice(`Knowledge Graph traversal · ${result.path_count} paths · depth ${result.depth_limit}`)
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Knowledge Graph traversal failed')
    } finally {
      setBusy(false)
    }
  }
  const loadDomains = useCallback(async () => {
    const data = await request<{ domains: DomainPack[] }>('/domains')
    return data.domains || []
  }, [])
  const loadResourceDashboard = useCallback(async (projectId: string) => {
    if (!projectId) throw new Error('Resource Intelligence를 조회할 Project를 선택해 주세요.')
    const [status, history] = await Promise.all([
      request<ResourceStatus>('/projects/' + encodeURIComponent(projectId) + '/resource-status'),
      request<{ samples: ResourceSample[] }>('/projects/' + encodeURIComponent(projectId) + '/resource-samples'),
    ])
    return { status, samples: history.samples || [] }
  }, [])

  const loadProjectSecurity = useCallback(async (projectId: string) => {
    if (!projectId) {
      return { grants: [] as Grant[], audit: [] as AuditEvent[], auditLoadError: '' }
    }
    const grantResult = await request<{ grants: Grant[] }>('/projects/' + projectId + '/permission-grants')
    let auditEvents: AuditEvent[] = []
    let auditError = ''
    try {
      const auditResult = await request<{ events: AuditEvent[] }>('/projects/' + projectId + '/execution-audit')
      auditEvents = auditResult.events || []
    } catch (err) {
      auditError = err instanceof Error ? err.message : 'Audit requires workspace.read'
    }
    return { grants: grantResult.grants || [], audit: auditEvents, auditLoadError: auditError }
  }, [])

  useEffect(() => {
    let cancelled = false
    void Promise.all([loadProfile(), loadExperiences(), loadDomains(), loadMemoryHierarchy()])
      .then(([profile, nextExperiences, nextDomains, nextMemoryHierarchy]) => {
        if (cancelled) return
        setProfileDraft({
          personality: pretty(profile.personality),
          philosophy: pretty(profile.philosophy),
          communication: pretty(profile.communication),
          boundaries: pretty(profile.boundaries),
        })
        setExperiences(nextExperiences)
        setMemoryHierarchy(nextMemoryHierarchy)
        setDomains(nextDomains)
        setSelectedDomain((current) => current || nextDomains[0]?.id || '')
      })
      .catch((err) => {
        if (!cancelled) setError(err instanceof Error ? err.message : 'Intelligence data load failed')
      })
    return () => { cancelled = true }
  }, [loadProfile, loadExperiences, loadDomains, loadMemoryHierarchy])

  useEffect(() => {
    if (tab !== 'resources') return
    let cancelled = false
    const refresh = () => {
      void loadResourceDashboard(selectedProject)
        .then(({ status, samples }) => {
          if (cancelled) return
          setResourceStatus(status)
          setResourceSamples(samples)
          setResourceError('')
        })
        .catch((err) => {
          if (!cancelled) setResourceError(err instanceof Error ? err.message : 'Resource telemetry load failed')
        })
    }
    refresh()
    const timer = window.setInterval(refresh, 15000)
    return () => {
      cancelled = true
      window.clearInterval(timer)
    }
  }, [tab, selectedProject, loadResourceDashboard])

  useEffect(() => {
    if (tab !== 'security') return
    let cancelled = false
    const timer = window.setInterval(() => setNow(Date.now()), 60000)

    void loadProjectSecurity(selectedProject)
      .then((result) => {
        if (cancelled) return
        setGrants(result.grants)
        setAudit(result.audit)
        setAuditLoadError(result.auditLoadError)
        setAuditCheck(null)
        setNow(Date.now())
      })
      .catch((err) => {
        if (!cancelled) setError(err instanceof Error ? err.message : 'Security data load failed')
      })

    return () => {
      cancelled = true
      window.clearInterval(timer)
    }
  }, [tab, selectedProject, loadProjectSecurity])

  const saveProfile = async () => {
    setBusy(true); setError(''); setNotice('')
    try {
      const parsed = Object.fromEntries((Object.keys(profileDraft) as (keyof Profile)[]).map((key) => {
        const value = JSON.parse(profileDraft[key])
        if (!value || Array.isArray(value) || typeof value !== 'object') throw new Error(key + ' must be a JSON object')
        return [key, value]
      })) as Profile
      await request('/cognitive/profile', { method: 'PUT', body: JSON.stringify(parsed) })
      setNotice('Cognitive Profile 저장 완료')
    } catch (err) { setError(err instanceof Error ? err.message : 'Profile save failed') }
    finally { setBusy(false) }
  }

  const createExperience = async () => {
    if (!experience.situation.trim() || !experience.decision.trim()) { setError('상황과 판단 결과를 입력해야 해.'); return }
    setBusy(true); setError(''); setNotice('')
    try {
      await request('/cognitive/experiences', { method: 'POST', body: JSON.stringify({
        category: experience.category, situation: experience.situation, decision: experience.decision,
        rationale: experience.rationale, outcome: experience.outcome,
        tags: experience.tags.split(',').map((tag) => tag.trim()).filter(Boolean), confidence: Number(experience.confidence),
      }) })
      setExperience({ category: 'engineering/general', situation: '', decision: '', rationale: '', outcome: '', tags: '', confidence: '0.5' })
      setExperiences(await loadExperiences())
      setNotice('Experience Memory 기록 완료')
    } catch (err) { setError(err instanceof Error ? err.message : 'Experience save failed') }
    finally { setBusy(false) }
  }

  const exportMemory = async () => {
    setBusy(true); setError(''); setNotice('')
    try {
      const experiences: MemoryExportExperience[] = []
      let profile: Profile | null = null
      let deletionAudit: Record<string, unknown>[] = []
      let deletionAuditTruncated = false
      let afterCreatedAt: string | null = null
      let afterId: string | null = null
      let pageCount = 0
      while (true) {
        pageCount += 1
        if (pageCount > 1000) throw new Error('Memory export exceeded the 1,000-page safety limit.')
        const query = new URLSearchParams({ limit: '50' })
        if (afterCreatedAt && afterId) {
          query.set('after_created_at', afterCreatedAt)
          query.set('after_id', afterId)
        }
        const page = await request<MemoryExportPage>('/cognitive/memory/export?' + query.toString())
        if (pageCount === 1) {
          profile = page.profile
          deletionAudit = page.deletion_audit || []
          deletionAuditTruncated = page.deletion_audit_truncated
        }
        experiences.push(...(page.experiences || []))
        if (!page.has_more) break
        if (!page.next_after_created_at || !page.next_after_id) {
          throw new Error('Memory export returned an incomplete pagination cursor.')
        }
        if (page.next_after_created_at === afterCreatedAt && page.next_after_id === afterId) {
          throw new Error('Memory export cursor did not advance.')
        }
        afterCreatedAt = page.next_after_created_at
        afterId = page.next_after_id
      }

      const lifecycleTruncatedCount = experiences.filter((experience) => experience.lifecycle_events_truncated === true).length
      const evidenceTruncatedCount = experiences.reduce((count, experience) => count + (experience.lifecycle_events || []).filter((event) => event.evidence_truncated === true).length, 0)
      const payload = {
        schema_version: 1,
        exported_at_utc: new Date().toISOString(),
        scope: 'cognitive_memory_source_of_truth',
        profile,
        experience_count: experiences.length,
        experiences,
        deletion_audit: deletionAudit,
        deletion_audit_truncated: deletionAuditTruncated,
        truncation_summary: { experiences_with_lifecycle_history_truncated: lifecycleTruncatedCount, evidence_payloads_truncated: evidenceTruncatedCount },
        export_pages: pageCount,
      }
      const blob = new Blob([JSON.stringify(payload, null, 2)], { type: 'application/json;charset=utf-8' })
      const objectUrl = URL.createObjectURL(blob)
      const anchor = document.createElement('a')
      anchor.href = objectUrl
      anchor.download = 'crai-cognitive-memory-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json'
      document.body.appendChild(anchor)
      anchor.click()
      anchor.remove()
      window.setTimeout(() => URL.revokeObjectURL(objectUrl), 1000)
      const truncationWarnings = []
      if (deletionAuditTruncated) truncationWarnings.push('삭제 감사 기록은 최근 1,000건만 포함')
      if (lifecycleTruncatedCount > 0) truncationWarnings.push(lifecycleTruncatedCount + '개 경험의 Lifecycle History가 최근 50건으로 제한됨')
      if (evidenceTruncatedCount > 0) truncationWarnings.push(evidenceTruncatedCount + '개 Evidence JSON이 4KB로 제한됨')
      setNotice('Cognitive Memory ' + experiences.length + '개 Export 완료' + (truncationWarnings.length ? ' · 제한 사항: ' + truncationWarnings.join('; ') : ''))
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Cognitive Memory export failed')
    } finally { setBusy(false) }
  }

  const consolidateMemory = async () => {
    setBusy(true); setError(''); setNotice('')
    try {
      const result = await request<{ consolidated: number; similarity_pairs_created: number; tiers: Record<string, number> }>(
        '/cognitive/memory/consolidate',
        { method: 'POST', body: JSON.stringify({ limit: 500 }) },
      )
      const hierarchy = await loadMemoryHierarchy(0)
      setMemoryHierarchy(hierarchy)
      setMemoryHierarchyOffset(0)
      setNotice(`메모리 ${result.consolidated}개 통합, 유사 경험 쌍 ${result.similarity_pairs_created}개 생성`)
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Memory consolidation failed')
    } finally { setBusy(false) }
  }

  const loadMoreMemoryHierarchy = async () => {
    if (!memoryHierarchy || busy) return
    const pages = [
      memoryHierarchy.pagination.memories,
      memoryHierarchy.pagination.category_clusters,
      memoryHierarchy.pagination.relations,
    ]
    if (!pages.some((page) => page.has_more)) return
    const nextOffset = memoryHierarchyOffset + memoryHierarchy.pagination.limit
    setBusy(true)
    setError('')
    try {
      const nextPage = await loadMemoryHierarchy(nextOffset)
      if (nextPage.pagination.offset !== nextOffset ||
          !nextPage.pagination.memories.complete ||
          !nextPage.pagination.category_clusters.complete ||
          !nextPage.pagination.relations.complete) {
        throw new Error('Memory hierarchy returned an incomplete or inconsistent page.')
      }
      setMemoryHierarchy((current) => {
        if (!current) return nextPage
        const mergeById = <T extends { id: string },>(left: T[], right: T[]) => {
          const seen = new Set(left.map((item) => item.id))
          return [...left, ...right.filter((item) => !seen.has(item.id))]
        }
        return {
          ...nextPage,
          tier_roots: current.tier_roots,
          tiers: nextPage.tiers,
          relation_summary: nextPage.relation_summary,
          memories: mergeById(current.memories, nextPage.memories),
          category_clusters: mergeById(current.category_clusters, nextPage.category_clusters),
          relations: mergeById(current.relations, nextPage.relations),
        }
      })
      setMemoryHierarchyOffset(nextOffset)
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Memory hierarchy pagination failed')
    } finally {
      setBusy(false)
    }
  }

  const createGrant = async () => {
    if (!selectedProject) { setError('먼저 Project를 선택해 줘.'); return }
    const ttl = Number(grantTtl)
    const maxTtl = grantPermission === 'process.execute' ? 3600 : 2592000
    if (!Number.isInteger(ttl) || ttl < 60 || ttl > maxTtl) {
      setError(grantPermission === 'process.execute' ? 'process.execute는 60초부터 1시간까지만 허용해.' : 'Expiry는 60초부터 30일까지 입력해 줘.')
      return
    }
    if (grantPermission === 'process.execute' && !codeExecutionAcknowledged) {
      setError('process.execute 발급 전 코드 실행 위험을 확인하고 동의해야 해.')
      return
    }
    setBusy(true); setError(''); setNotice('')
    try {
      await request('/projects/' + selectedProject + '/permission-grants', { method: 'POST', body: JSON.stringify({
        capability: grantPermission,
        resource_scope: grantPermission === 'process.execute' ? 'project' : grantScope,
        expires_in_seconds: ttl,
        one_time: grantPermission === 'process.execute' || (grantPermission === 'workspace.write' && oneTime),
        code_execution_acknowledged: grantPermission === 'process.execute' ? codeExecutionAcknowledged : undefined,
      }) })
      window.dispatchEvent(new Event('crai-permissions-updated'))
      const refreshed = await loadProjectSecurity(selectedProject)
      setGrants(refreshed.grants)
      setAudit(refreshed.audit)
      setAuditLoadError(refreshed.auditLoadError)
      setAuditCheck(null)
      setNow(Date.now())
      setNotice(grantPermission + ' 권한 발급 완료')
    } catch (err) { setError(err instanceof Error ? err.message : 'Grant creation failed') }
    finally { setBusy(false) }
  }

  const revokeGrant = async (grantId: string) => {
    if (!selectedProject || !window.confirm('이 Permission Grant를 폐기할까?')) return
    setBusy(true); setError('')
    try {
      await request('/projects/' + selectedProject + '/permission-grants/' + grantId, { method: 'DELETE' })
      window.dispatchEvent(new Event('crai-permissions-updated'))
      const refreshed = await loadProjectSecurity(selectedProject)
      setGrants(refreshed.grants)
      setAudit(refreshed.audit)
      setAuditLoadError(refreshed.auditLoadError)
      setAuditCheck(null)
      setNow(currentTimeMs())
      setNotice('Permission Grant 폐기 완료')
    } catch (err) { setError(err instanceof Error ? err.message : 'Grant revoke failed') }
    finally { setBusy(false) }
  }

  const verifyAudit = async () => {
    if (!selectedProject) return
    setBusy(true); setError('')
    try {
      const result = await request<{ valid: boolean; checked_events: number; first_invalid_event_id: string | null }>('/projects/' + selectedProject + '/execution-audit/verify')
      setAuditCheck(result)
      setNotice(result.valid ? 'Audit chain 정상: ' + result.checked_events + '개 이벤트 검증' : 'Audit chain 손상 감지: ' + result.first_invalid_event_id)
    } catch (err) { setError(err instanceof Error ? err.message : 'Audit verification failed') }
    finally { setBusy(false) }
  }

  const evaluateDomainRouting = async () => {
    setBusy(true); setError('')
    try {
      const result = await request<{ total: number; passed: number; failed: number; accuracy: number; results: { case: string; expected: string; actual: string; passed: boolean }[] }>('/domains/evaluation')
      setDomainEvaluation(result)
    } catch (err) { setError(err instanceof Error ? err.message : 'Domain routing evaluation failed') }
    finally { setBusy(false) }
  }

  const activeDomain = domains.find((domain) => domain.id === selectedDomain)

  return (
    <section className="workspace-page intelligence-page">
      <div className="workspace-page-heading">
        <div><span className="welcome-eyebrow">개인 엔지니어링 에이전트</span><h1>인텔리전스 코어</h1><p>사고 기준, 경험 기록, 전문 분야 지침과 Agent 권한을 관리합니다.</p></div>
        <span className="workspace-count">{domains.length} 전문 분야 팩</span>
      </div>
      <div className="intelligence-tabs" role="tablist" aria-label="인텔리전스 메뉴">
        <button className={tab === 'cognitive' ? 'active' : ''} onClick={() => setTab('cognitive')}>인지 코어</button>
        <button className={tab === 'domains' ? 'active' : ''} onClick={() => setTab('domains')}>전문 분야 지능</button>
        <button className={tab === 'security' ? 'active' : ''} onClick={() => setTab('security')}>보안 및 에이전트 제어</button>
        <button className={tab === 'resources' ? 'active' : ''} onClick={() => setTab('resources')}>리소스 인텔리전스</button>
      </div>
      {notice && <div className="project-notice">{notice}</div>}
      {error && <div className="intelligence-error" role="alert">{error}</div>}

      {tab === 'cognitive' && <div className="intelligence-grid">
        <article className="intelligence-panel">
          <div className="project-management-heading">인지 프로필</div>
          <p className="intelligence-help">사용자가 직접 정의한 정보만 저장해. 대화 중 성격이나 가치관을 임의로 확정하지 않아. 아래 예시는 시작 템플릿이며, 저장하기 전 자유롭게 바꿔도 돼.</p>
          <button className="secondary-button" onClick={() => setProfileDraft({
            personality: pretty(emptyProfile.personality), philosophy: pretty(emptyProfile.philosophy),
            communication: pretty(emptyProfile.communication), boundaries: pretty(emptyProfile.boundaries),
          })}>기본 프로필 불러오기</button>
          {(Object.keys(profileDraft) as (keyof Profile)[]).map((key) => <label className="intelligence-field" key={key}>
            <span>{key[0].toUpperCase() + key.slice(1)}</span>
            <textarea spellCheck={false} value={profileDraft[key]} onChange={(event) => setProfileDraft((current) => ({ ...current, [key]: event.target.value }))} rows={5} />
          </label>)}
          <button className="new-chat-button" onClick={() => void saveProfile()} disabled={busy}>인지 프로필 저장</button>
        </article>
        <article className="intelligence-panel">
          <div className="project-management-heading">경험 메모리 · {experiences.length}</div>
          <p className="intelligence-help">실제 판단 사례를 상황·결정·근거·결과로 기록해. 질문과 관련된 사례 최대 3개가 답변 컨텍스트에 참고 자료로 들어가.</p>
          <div className="intelligence-form">
            <label>분류 (domain/category/subcategory)<input value={experience.category} onChange={(e) => setExperience((v) => ({ ...v, category: e.target.value }))} placeholder="rust/windows-internals · game-development/bevy/character-controller" maxLength={64} /></label>
            <label>상황<textarea value={experience.situation} onChange={(e) => setExperience((v) => ({ ...v, situation: e.target.value }))} rows={3} maxLength={4096} /></label>
            <label>판단<textarea value={experience.decision} onChange={(e) => setExperience((v) => ({ ...v, decision: e.target.value }))} rows={3} maxLength={4096} /></label>
            <label>판단 근거<textarea value={experience.rationale} onChange={(e) => setExperience((v) => ({ ...v, rationale: e.target.value }))} rows={2} maxLength={4096} /></label>
            <label>결과<textarea value={experience.outcome} onChange={(e) => setExperience((v) => ({ ...v, outcome: e.target.value }))} rows={2} maxLength={4096} /></label>
            <label>태그<input value={experience.tags} onChange={(e) => setExperience((v) => ({ ...v, tags: e.target.value }))} placeholder="Rust, memory, design" /></label>
            <label>신뢰도 (0.0 ~ 1.0)<input type="number" min={0} max={1} step={0.05} value={experience.confidence} onChange={(e) => setExperience((v) => ({ ...v, confidence: e.target.value }))} /></label>
            <button className="new-chat-button" onClick={() => void createExperience()} disabled={busy}>경험 기록</button>
          </div>
          <div className="intelligence-record-list">{experiences.map((item) => <article key={item.id}>
            <strong>{item.category}</strong><p>{item.situation}</p><span>판단: {item.decision}</span>
            {item.outcome && <span>결과: {item.outcome}</span>}<small>{new Date(item.created_at).toLocaleString()} · confidence {item.confidence}</small>
          </article>)}{!experiences.length && <p className="intelligence-help">아직 기록된 경험이 없습니다.</p>}</div>
        </article>
        <article className="intelligence-panel">
          <div className="project-management-heading">Knowledge Graph · Multi-hop Traversal</div>
          <p className="intelligence-help">Entity 이름이나 별칭으로 시작점을 찾고, 검증 상태와 유효 기간을 통과한 관계를 최대 3단계까지 탐색해. 각 경로는 원본 Claim과 출처를 유지해.</p>
          <label>Entity / 검색어<input value={graphQuery} onChange={(event) => setGraphQuery(event.target.value)} maxLength={512} placeholder="예: Active Directory" /></label>
          <label>Traversal depth<select value={graphDepth} onChange={(event) => setGraphDepth(event.target.value)}>
            <option value="1">1 hop</option><option value="2">2 hops</option><option value="3">3 hops</option>
          </select></label>
          <button className="new-chat-button" onClick={() => void traverseKnowledgeGraph()} disabled={busy || graphQuery.trim().length < 2}>Graph 탐색</button>
          {graphTraversal && <div className="intelligence-record-list">
            {graphTraversal.paths.map((path, index) => <article key={path.target_entity_id + '-' + index}>
              <strong>{path.nodes.join(' → ')}</strong>
              <span>Confidence bottleneck {(path.confidence_bottleneck * 100).toFixed(1)}% · mean {(path.mean_relation_confidence * 100).toFixed(1)}%</span>
              {path.relations.map((relation, relationIndex) => <span key={relationIndex}>
                {relation.subject} · {relation.predicate} · {relation.object} · {relation.source_claim_status}
                {relation.source_url && /^https?:\/\//i.test(relation.source_url) && <a href={relation.source_url} target="_blank" rel="noreferrer"> source</a>}
              </span>)}
            </article>)}
            {!graphTraversal.paths.length && <p className="intelligence-help">조건에 맞는 연결 경로가 없습니다.</p>}
          </div>}
          {graphTraversal && <small>{graphTraversal.policy}</small>}
        </article>
        <article className="intelligence-panel">
          <div className="project-management-heading">계층형 Cognitive Memory</div>
          <p className="intelligence-help">검증된 경험은 Semantic/Procedural로 승격하고, 관련 경험은 원본 증거를 합치지 않은 관계 링크로 연결해. Retention 점수는 우선순위 메타데이터이며 검증 상태를 바꾸지 않아.</p>
          <div className="intelligence-action-row"><button className="new-chat-button" onClick={() => void consolidateMemory()} disabled={busy}>메모리 통합 실행</button><button className="secondary-button" onClick={() => void exportMemory()} disabled={busy || !controlTokenActive}>메모리 Export</button></div>
          <div className="intelligence-record-list">
            {(memoryHierarchy?.tiers ?? []).map((tier) => <article key={tier.tier}>
              <strong>{tier.tier} · {tier.node_count}</strong>
              <span>평균 신뢰도 {tier.mean_confidence == null ? 'N/A' : tier.mean_confidence.toFixed(2)}</span>
            </article>)}
            {(memoryHierarchy?.relation_summary ?? []).map((relation) => <article key={relation.relation_kind}>
              <strong>{relation.relation_kind} · {relation.relation_count}</strong>
              <span>평균 유사도 {relation.mean_similarity == null ? 'N/A' : relation.mean_similarity.toFixed(2)}</span>
            </article>)}
            {!memoryHierarchy?.tiers?.length && <p className="intelligence-help">아직 통합된 메모리 계층이 없습니다.</p>}
          </div>
          <div className="intelligence-record-list">
            {(memoryHierarchy?.relations ?? []).slice(0, 20).map((relation) => <article key={relation.id}>
              <strong>{relation.source_category} ↔ {relation.target_category}</strong>
              <span>{relation.relation_kind} · similarity {relation.similarity.toFixed(2)}</span>
              <small>{relation.algorithm_version}</small>
            </article>)}
          </div>
          {memoryHierarchy && <div className="intelligence-action-row">
            <span className="intelligence-help">
              Memory {memoryHierarchy.memories.length}/{memoryHierarchy.pagination.memories.total} ·
              Relations {memoryHierarchy.relations.length}/{memoryHierarchy.pagination.relations.total} ·
              Categories {memoryHierarchy.category_clusters.length}/{memoryHierarchy.pagination.category_clusters.total}
            </span>
            {([
              memoryHierarchy.pagination.memories,
              memoryHierarchy.pagination.category_clusters,
              memoryHierarchy.pagination.relations,
            ].some((page) => page.has_more)) && <button className="secondary-button" onClick={() => void loadMoreMemoryHierarchy()} disabled={busy}>
              메모리 계층 더 불러오기
            </button>}
          </div>}
        </article>
      </div>}

      {tab === 'domains' && <div className="intelligence-grid domain-grid">
        <article className="intelligence-panel"><div className="project-management-heading">AVAILABLE 전문 분야 팩</div>
          <button className="secondary-button" onClick={() => void evaluateDomainRouting()} disabled={busy}>전문 분야 라우터 평가</button>
          {domainEvaluation && <div className="intelligence-help">Router smoke: {domainEvaluation.passed}/{domainEvaluation.total} passed · {(domainEvaluation.accuracy * 100).toFixed(1)}%</div>}
          {domainEvaluation && <div className="intelligence-record-list">{domainEvaluation.results.map((item) => <article key={item.case}>
            <strong>{item.case} · {item.passed ? 'PASS' : 'FAIL'}</strong><span>Expected: {item.expected}</span><span>Actual: {item.actual}</span>
          </article>)}</div>}
          <div className="domain-list">{domains.map((domain) => <button key={domain.id} className={selectedDomain === domain.id ? 'active' : ''} onClick={() => setSelectedDomain(domain.id)}>
            <strong>{domain.name}</strong><span>{domain.description}</span>
          </button>)}</div>
        </article>
        {activeDomain && <article className="intelligence-panel">
          <div className="project-management-heading">{activeDomain.name.toUpperCase()}</div><p>{activeDomain.description}</p>
          <h3>중점 분야</h3><ul>{activeDomain.focus.map((item) => <li key={item}>{item}</li>)}</ul>
          <h3>출처 정책</h3><ul>{activeDomain.source_policy.map((item) => <li key={item}>{item}</li>)}</ul>
          <h3>평가 기준</h3><ul>{activeDomain.evaluation.map((item) => <li key={item}>{item}</li>)}</ul>
          <div className="domain-instructions">{activeDomain.instructions}</div>
        </article>}
      </div>}

      {tab === 'resources' && <div className="resource-dashboard">
        <div className="resource-dashboard-heading">
          <div>
            <div className="project-management-heading">LIVE RESOURCE TELEMETRY · 15s REFRESH</div>
            <p className="intelligence-help">실측 telemetry, 병목 진단, 실제 적용된 제어를 분리해 표시합니다. UNKNOWN은 측정되지 않은 값이며 0으로 간주하지 않습니다.</p>
          </div>
          <label className="resource-project-select">
            <span>Project</span>
            <select value={selectedProject} onChange={(event) => setSelectedProject(event.target.value)}>
              {projects.map((project) => <option key={project.id} value={project.id}>{project.name}</option>)}
            </select>
          </label>
        </div>
        {resourceError && <div className="intelligence-error" role="alert">{resourceError}</div>}
        {(() => {
          const latest = resourceStatus?.latest_sample
          const diagnosis = resourceStatus?.bottleneck_diagnosis || latest?.diagnosis
          const llmTelemetry = resourceStatus?.llm_telemetry
          const metrics: { label: string; value: string }[] = [
            { label: 'Host CPU', value: metric(latest?.cpu_percent, '%') },
            { label: 'Host RAM', value: metric(latest?.memory_percent, '%') },
            { label: 'Free RAM', value: metric(latest?.free_memory_mb, ' MiB') },
            { label: 'GPU VRAM', value: metric(latest?.gpu_memory_percent, '%') },
            { label: 'Process CPU', value: metric(latest?.process_cpu_percent, '%') },
            { label: 'Process RAM', value: metric(latest?.process_memory_mb, ' MiB') },
            { label: 'LLM request latency', value: metric(llmTelemetry?.request_latency_ms ?? latest?.llm_request_latency_ms, ' ms') },
            { label: 'LLM TTFT', value: metric(llmTelemetry?.ttft_ms ?? latest?.llm_ttft_ms, ' ms') },
            { label: 'Inference latency', value: metric(llmTelemetry?.inference_latency_ms ?? latest?.llm_inference_latency_ms, ' ms') },
            { label: 'Tokens / sec', value: metric(llmTelemetry?.tokens_per_second ?? latest?.llm_tokens_per_second) },
            { label: 'LLM queue wait', value: metric(latest?.llm_queue_wait_ms, ' ms') },
            { label: 'Agent running', value: metric(latest?.agent_running) },
            { label: 'Agent queued', value: metric(latest?.agent_queued) },
          ]
          return <>
            <div className="resource-metric-grid">
              {metrics.map((item) => <article className="resource-metric-card" key={item.label}>
                <span>{item.label}</span><strong>{item.value}</strong>
              </article>)}
            </div>
            <div className="intelligence-grid resource-detail-grid">
              <article className="intelligence-panel">
                <div className="project-management-heading">BOTTLENECK DIAGNOSIS</div>
                <div className={'resource-severity ' + (diagnosis?.status || 'unknown')}>{diagnosis?.status || 'unknown'}</div>
                {diagnosis?.bottlenecks?.length
                  ? <div className="intelligence-record-list">{diagnosis.bottlenecks.map((item, index) => <article key={String(item.component || 'finding') + '-' + index}>
                    <strong>{item.component || 'Unknown component'} · {item.severity || 'unknown'}</strong>
                    <code>{pretty(item.evidence)}</code>
                  </article>)}</div>
                  : <p className="intelligence-help">현재 확인된 병목이 없거나 telemetry가 충분하지 않습니다.</p>}
                <div className="project-management-heading">RECOMMENDED ACTIONS</div>
                {(diagnosis?.recommended_actions || []).length
                  ? <ul>{diagnosis?.recommended_actions?.map((action) => <li key={action}>{action}</li>)}</ul>
                  : <p className="intelligence-help">권장 조치 없음</p>}
              </article>
              <article className="intelligence-panel">
                <div className="project-management-heading">ORCHESTRATION · APPLIED STATE</div>
                <div className="resource-detail-row"><span>Host pressure</span><strong>{resourceStatus?.host_pressure_severity || 'unknown'}</strong></div>
                <div className="resource-detail-row"><span>LLM admission cap</span><strong>{metric(resourceStatus?.host_effective_llm_admission_limit)}</strong></div>
                <div className="resource-detail-row"><span>Runtime adaptive cap</span><strong>{metric(resourceStatus?.runtime_admission?.adaptive_max_in_flight)}</strong></div>
                <div className="resource-detail-row"><span>Recovery verification</span><strong>{resourceStatus?.recovery_verification?.status || 'unknown'}</strong></div>
                <div className="resource-detail-row"><span>DAG parallelism</span><strong>{metric(resourceStatus?.orchestration?.recommended_parallelism)}</strong></div>
                <div className="resource-detail-row"><span>Admission active</span><strong>{metric(resourceStatus?.runtime_admission?.active_requests)}</strong></div>
                <div className="resource-detail-row"><span>Admission queued</span><strong>{metric(resourceStatus?.runtime_admission?.queued_requests)}</strong></div>
                <div className="project-management-heading">APPLIED ACTIONS</div>
                {(resourceStatus?.orchestration?.applied_actions || []).length
                  ? <ul>{resourceStatus?.orchestration?.applied_actions?.map((action) => <li key={action}>{action}</li>)}</ul>
                  : <p className="intelligence-help">실제로 적용된 자동 조치 없음</p>}
                {latest?.agent_attribution && <>
                  <div className="project-management-heading">AGENT RESOURCE ATTRIBUTION</div>
                  <pre className="resource-attribution">{pretty(latest.agent_attribution)}</pre>
                </>}
              </article>
            </div>
            <article className="intelligence-panel resource-history-panel">
              <div className="project-management-heading">RESOURCE HISTORY · {resourceSamples.length} SAMPLES</div>
              {resourceSamples.length === 0 ? <p className="intelligence-help">수집된 Resource Sample이 없습니다.</p> :
                <div className="resource-history-list">{resourceSamples.slice(-20).reverse().map((sample, index) => <div className="resource-history-row" key={String(sample.id || index)}>
                  <span>{typeof sample.observed_at_unix === 'number' ? new Date(sample.observed_at_unix * 1000).toLocaleTimeString() : 'Unknown time'}</span>
                  <span>CPU {metric(sample.cpu_percent, '%')}</span>
                  <span>RAM {metric(sample.memory_percent, '%')}</span>
                  <span>VRAM {metric(sample.gpu_memory_percent, '%')}</span>
                  <strong>{sample.diagnosis?.status || 'unknown'}</strong>
                </div>)}</div>}
            </article>
          </>
        })()}
      </div>}

      {tab === 'security' && <div className="intelligence-grid">
        <article className="intelligence-panel">
          <div className="project-management-heading">관리자 인증</div>
          <p className="intelligence-help">Grant 발급·폐기와 감사 로그 조회는 CRAI_CONTROL_TOKEN으로 보호돼. 토큰은 현재 브라우저 탭 세션에만 저장되며 서버나 영구 저장소로 보내지 않아.</p>
          <label className="intelligence-field"><span>Control Token</span><input type="password" autoComplete="off" value={controlTokenDraft} onChange={(event) => setControlTokenDraft(event.target.value)} placeholder="CRAI_CONTROL_TOKEN" /></label>
          <div className="intelligence-actions">
            <button className="secondary-button" disabled={!controlTokenDraft.trim()} onClick={async () => {
              window.sessionStorage.setItem('crai-control-token', controlTokenDraft.trim())
              setControlTokenActive(Boolean(controlTokenDraft.trim()))
              window.dispatchEvent(new Event('crai-control-token-updated'))
              setNotice('관리자 인증 토큰을 현재 세션에 적용했어.')
              setError('')
              if (selectedProject) {
                try {
                  const refreshed = await loadProjectSecurity(selectedProject)
                  setGrants(refreshed.grants); setAudit(refreshed.audit); setAuditLoadError(refreshed.auditLoadError)
                } catch (err) { setError(err instanceof Error ? err.message : 'Security data load failed') }
              }
            }}>세션에 적용</button>
            <button className="secondary-button" onClick={() => { window.sessionStorage.removeItem('crai-control-token'); setControlTokenActive(false); window.dispatchEvent(new Event('crai-control-token-updated')); setControlTokenDraft(''); setGrants([]); setAudit([]); setNotice('관리자 인증 토큰을 세션에서 제거했어.') }}>토큰 제거</button>
          </div>
          <div className="project-management-heading">프로젝트 권한</div>
          <label className="intelligence-field"><span>Project</span><select value={selectedProject} disabled={busy} onChange={(event) => { setSelectedProject(event.target.value); setCodeExecutionAcknowledged(false) }}>
            <option value="">프로젝트 선택</option>{projects.map((project) => <option key={project.id} value={project.id}>{project.name}</option>)}
          </select></label>
          {selectedProject ? <>
            <div className="intelligence-form">
              <label>권한 종류<select value={grantPermission} onChange={(event) => {
                const next = event.target.value as 'workspace.read' | 'workspace.write' | 'process.execute'
                setGrantPermission(next)
                if (next === 'process.execute') {
                  setGrantScope('project')
                  setGrantTtl('300')
                  setOneTime(true)
                  setCodeExecutionAcknowledged(false)
                } else {
                  setOneTime(false)
                  setCodeExecutionAcknowledged(false)
                }
              }}>
                <option value="workspace.read">workspace.read</option>
                <option value="workspace.write">workspace.write</option>
                <option value="process.execute">process.execute · cargo check only</option>
              </select></label>
              <label>리소스 범위<input value={grantPermission === 'process.execute' ? 'project' : grantScope} disabled={grantPermission === 'process.execute'} onChange={(event) => setGrantScope(event.target.value)} placeholder="project or relative/path" /></label>
              <label>만료 시간(초)<input type="number" min={60} max={grantPermission === 'process.execute' ? 3600 : 2592000} value={grantTtl} onChange={(event) => setGrantTtl(event.target.value)} /></label>
              <label className="intelligence-checkbox"><input type="checkbox" checked={grantPermission === 'process.execute' || (grantPermission === 'workspace.write' && oneTime)} disabled={grantPermission !== 'workspace.write'} onChange={(event) => setOneTime(event.target.checked)} /> 일회성 권한 (process.execute는 항상 일회성)</label>
              {grantPermission === 'process.execute' ? <>
                <div className="intelligence-warning">코드 실행 위험: cargo check는 프로젝트의 build.rs, proc-macro, Cargo 설정에 지정된 빌드 도구를 Backend 서버 계정 권한으로 실행할 수 있어. Shell이나 임의 명령은 허용하지 않고, 이 Grant는 프로젝트 전체의 cargo check 한 번에만 사용돼.</div>
                <label className="intelligence-checkbox"><input type="checkbox" checked={codeExecutionAcknowledged} onChange={(event) => setCodeExecutionAcknowledged(event.target.checked)} /> 위 코드 실행 위험을 이해했고 1회 실행을 허용함</label>
              </> : <>
                <p className="intelligence-help">workspace.read는 화면 초기화 중 여러 API에서 사용되므로 재사용 Grant로 발급해. workspace.write는 필요하면 일회성으로 제한할 수 있어.</p>
                <p className="intelligence-help">경로 범위 Grant는 직접 단일 파일 Read/Patch API에 적용돼. ProjectEngineeringPanel의 Patch Batch(파일 1개여도 Batch)는 project 범위 Read/Write가 필요해. Scan, Graph, Task, Audit와 Snapshot Restore도 project 범위 Grant가 필요해.</p>
              </>}
              <button className="new-chat-button" onClick={() => void createGrant()} disabled={busy || !controlTokenActive || !selectedProject || (grantPermission === 'process.execute' && !codeExecutionAcknowledged)}>권한 발급</button>
            </div>
            <div className="intelligence-record-list">{grants.map((grant) => <article key={grant.id}>
              <strong>{grant.capability}</strong><span>Scope: {grant.resource_scope} · {grant.one_time ? 'one-time' : 'reusable'}</span>
              <small>{grant.revoked_at_unix ? '권한 폐기됨' : grant.consumed_at_unix ? 'Consumed' : grant.expires_at_unix && now > 0 && grant.expires_at_unix * 1000 < now ? 'Expired' : 'Active'}</small>
              {!grant.revoked_at_unix && <button className="danger-action" onClick={() => void revokeGrant(grant.id)} disabled={busy || !controlTokenActive}>권한 폐기</button>}
            </article>)}{!grants.length && <p className="intelligence-help">발급된 권한이 없습니다. 기본 정책은 Deny입니다.</p>}</div>
          </> : <p className="intelligence-help">권한을 관리할 프로젝트를 선택해 줘.</p>}
        </article>
        <article className="intelligence-panel">
          <div className="project-management-heading">실행 감사 로그 · {audit.length}</div>
          {auditLoadError && <div className="intelligence-help">Audit is unavailable: {auditLoadError}. Issue a project-scope workspace.read grant to inspect it.</div>}
          <p className="intelligence-help">프로젝트 권한 소비와 Patch 변경 이벤트를 확인해. SHA-256 체인을 재계산해 무결성을 검증할 수 있어.</p>
          <button className="secondary-button" onClick={() => void verifyAudit()} disabled={busy || !selectedProject || !controlTokenActive || !hasWorkspaceReadGrant}>감사 체인 검증</button>
          {auditCheck && <div className={auditCheck.valid ? 'audit-status valid' : 'audit-status invalid'}>{auditCheck.valid ? 'Valid · ' + auditCheck.checked_events + ' events' : 'Invalid · ' + auditCheck.first_invalid_event_id}</div>}
          <div className="intelligence-record-list">{audit.map((event) => <article key={event.id}>
            <strong>{event.event_type}</strong><span>{event.resource_id || 'Project'} · {event.actor}</span>
            <small>{new Date(event.created_at_unix * 1000).toLocaleString()}</small><code>{event.event_hash}</code>
          </article>)}{!audit.length && <p className="intelligence-help">아직 기록된 이벤트가 없습니다.</p>}</div>
          <p className="intelligence-help">실행 권한은 별도 동의가 필요하며, process.execute는 위에서 발급한 일회성 Grant로 제한된 cargo check만 허용해. 임의 Shell 실행 API는 제공하지 않아.</p>
        </article>
      </div>}
    </section>
  )
}
