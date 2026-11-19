import { useCallback, useEffect, useState } from 'react'
import './IntelligenceWorkspace.css'

type Project = { id: string; name: string }
type Profile = { personality: Record<string, unknown>; philosophy: Record<string, unknown>; communication: Record<string, unknown>; boundaries: Record<string, unknown> }
type Experience = { id: string; category: string; situation: string; decision: string; rationale: string; outcome: string; tags: string[]; confidence: number; created_at: string }
type DomainPack = { id: string; name: string; description: string; focus: string[]; source_policy: string[]; evaluation: string[]; instructions: string }
type Grant = { id: string; capability: string; resource_scope: string; expires_at_unix: number | null; one_time: boolean; consumed_at_unix: number | null; revoked_at_unix: number | null }
type AuditEvent = { id: string; event_type: string; resource_id: string | null; actor: string; event_hash: string; created_at_unix: number }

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
  const response = await fetch(API + path, { ...init, headers })
  const data = await response.json().catch(() => null)
  if (!response.ok) throw new Error(data?.error || data?.details || 'HTTP ' + response.status)
  return data as T
}
const pretty = (value: unknown) => JSON.stringify(value ?? {}, null, 2)

export default function IntelligenceWorkspace({ projects, initialProjectId }: { projects: Project[]; initialProjectId?: string | null }) {
  const [tab, setTab] = useState<'cognitive' | 'domains' | 'security'>('cognitive')
  const [profileDraft, setProfileDraft] = useState<Record<keyof Profile, string>>({ personality: '{}', philosophy: '{}', communication: '{}', boundaries: '{}' })
  const [experiences, setExperiences] = useState<Experience[]>([])
  const [domains, setDomains] = useState<DomainPack[]>([])
  const [domainEvaluation, setDomainEvaluation] = useState<{ total: number; passed: number; failed: number; accuracy: number; results: { case: string; expected: string; actual: string; passed: boolean }[] } | null>(null)
  const [selectedDomain, setSelectedDomain] = useState('')
  const [selectedProjectOverride, setSelectedProject] = useState('')
  const selectedProject = selectedProjectOverride || initialProjectId || projects[0]?.id || ''
  const [now, setNow] = useState(0)
  const [grants, setGrants] = useState<Grant[]>([])
  const [audit, setAudit] = useState<AuditEvent[]>([])
  const [auditLoadError, setAuditLoadError] = useState('')
  const [grantCapability, setGrantCapability] = useState<'workspace.read' | 'workspace.write'>('workspace.read')
  const [grantScope, setGrantScope] = useState('project')
  const [grantTtl, setGrantTtl] = useState('3600')
  const [oneTime, setOneTime] = useState(false)
  const [experience, setExperience] = useState({ category: 'decision', situation: '', decision: '', rationale: '', outcome: '', tags: '', confidence: '0.5' })
  const [busy, setBusy] = useState(false)
  const [notice, setNotice] = useState('')
  const [error, setError] = useState('')
  const [auditCheck, setAuditCheck] = useState<{ valid: boolean; checked_events: number; first_invalid_event_id: string | null } | null>(null)

  const loadProfile = useCallback(async () => {
    const data = await request<{ profile: Profile }>('/cognitive/profile')
    return data.profile || emptyProfile
  }, [])
  const loadExperiences = useCallback(async () => {
    const data = await request<{ items: Experience[] }>('/cognitive/experiences?limit=100')
    return data.items || []
  }, [])
  const loadDomains = useCallback(async () => {
    const data = await request<{ domains: DomainPack[] }>('/domains')
    return data.domains || []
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
    void Promise.all([loadProfile(), loadExperiences(), loadDomains()])
      .then(([profile, nextExperiences, nextDomains]) => {
        if (cancelled) return
        setProfileDraft({
          personality: pretty(profile.personality),
          philosophy: pretty(profile.philosophy),
          communication: pretty(profile.communication),
          boundaries: pretty(profile.boundaries),
        })
        setExperiences(nextExperiences)
        setDomains(nextDomains)
        setSelectedDomain((current) => current || nextDomains[0]?.id || '')
      })
      .catch((err) => {
        if (!cancelled) setError(err instanceof Error ? err.message : 'Intelligence data load failed')
      })
    return () => { cancelled = true }
  }, [loadProfile, loadExperiences, loadDomains])

  useEffect(() => {
    if (tab !== 'security') return
    let cancelled = false
    const timer = window.setInterval(() => setNow(Date.now()), 60000)
    if (selectedProject) {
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
    } else {
      setGrants([])
      setAudit([])
      setAuditLoadError('')
      setAuditCheck(null)
    }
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
      setExperience({ category: 'decision', situation: '', decision: '', rationale: '', outcome: '', tags: '', confidence: '0.5' })
      setExperiences(await loadExperiences())
      setNotice('Experience Memory 기록 완료')
    } catch (err) { setError(err instanceof Error ? err.message : 'Experience save failed') }
    finally { setBusy(false) }
  }

  const createGrant = async () => {
    if (!selectedProject) { setError('먼저 Project를 선택해 줘.'); return }
    const ttl = Number(grantTtl)
    if (!Number.isInteger(ttl) || ttl < 60 || ttl > 2592000) { setError('Expiry는 60초부터 30일까지 입력해 줘.'); return }
    setBusy(true); setError(''); setNotice('')
    try {
      await request('/projects/' + selectedProject + '/permission-grants', { method: 'POST', body: JSON.stringify({
        capability: grantCapability, resource_scope: grantScope, expires_in_seconds: ttl, one_time: grantCapability === 'workspace.write' && oneTime,
      }) })
      const refreshed = await loadProjectSecurity(selectedProject)
      setGrants(refreshed.grants)
      setAudit(refreshed.audit)
      setAuditLoadError(refreshed.auditLoadError)
      setAuditCheck(null)
      setNow(Date.now())
      setNotice(grantCapability + ' 권한 발급 완료')
    } catch (err) { setError(err instanceof Error ? err.message : 'Grant creation failed') }
    finally { setBusy(false) }
  }

  const revokeGrant = async (grantId: string) => {
    if (!selectedProject || !window.confirm('이 Permission Grant를 폐기할까?')) return
    setBusy(true); setError('')
    try {
      await request('/projects/' + selectedProject + '/permission-grants/' + grantId, { method: 'DELETE' })
      const refreshed = await loadProjectSecurity(selectedProject)
      setGrants(refreshed.grants)
      setAudit(refreshed.audit)
      setAuditLoadError(refreshed.auditLoadError)
      setAuditCheck(null)
      setNow(Date.now())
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
        <div><span className="welcome-eyebrow">PERSONAL ENGINEERING AGENT</span><h1>Intelligence Core</h1><p>사고 기준, 경험 기록, 전문 분야 지침, Agent 권한을 관리해.</p></div>
        <span className="workspace-count">{domains.length} DOMAIN PACKS</span>
      </div>
      <div className="intelligence-tabs" role="tablist" aria-label="Intelligence sections">
        <button className={tab === 'cognitive' ? 'active' : ''} onClick={() => setTab('cognitive')}>Cognitive Core</button>
        <button className={tab === 'domains' ? 'active' : ''} onClick={() => setTab('domains')}>Domain Intelligence</button>
        <button className={tab === 'security' ? 'active' : ''} onClick={() => setTab('security')}>Security & Agent Control</button>
      </div>
      {notice && <div className="project-notice">{notice}</div>}
      {error && <div className="intelligence-error" role="alert">{error}</div>}

      {tab === 'cognitive' && <div className="intelligence-grid">
        <article className="intelligence-panel">
          <div className="project-management-heading">COGNITIVE PROFILE</div>
          <p className="intelligence-help">사용자가 직접 정의한 정보만 저장해. 대화 중 성격이나 가치관을 임의로 확정하지 않아. 아래 예시는 시작 템플릿이며, 저장하기 전 자유롭게 바꿔도 돼.</p>
          <button className="secondary-button" onClick={() => setProfileDraft({
            personality: pretty(emptyProfile.personality), philosophy: pretty(emptyProfile.philosophy),
            communication: pretty(emptyProfile.communication), boundaries: pretty(emptyProfile.boundaries),
          })}>Insert Starter Profile</button>
          {(Object.keys(profileDraft) as (keyof Profile)[]).map((key) => <label className="intelligence-field" key={key}>
            <span>{key[0].toUpperCase() + key.slice(1)}</span>
            <textarea spellCheck={false} value={profileDraft[key]} onChange={(event) => setProfileDraft((current) => ({ ...current, [key]: event.target.value }))} rows={5} />
          </label>)}
          <button className="new-chat-button" onClick={() => void saveProfile()} disabled={busy}>Save Cognitive Profile</button>
        </article>
        <article className="intelligence-panel">
          <div className="project-management-heading">EXPERIENCE MEMORY · {experiences.length}</div>
          <p className="intelligence-help">실제 판단 사례를 상황·결정·근거·결과로 기록해. 질문과 관련된 사례 최대 3개가 답변 컨텍스트에 참고 자료로 들어가.</p>
          <div className="intelligence-form">
            <label>Category<input value={experience.category} onChange={(e) => setExperience((v) => ({ ...v, category: e.target.value }))} maxLength={64} /></label>
            <label>Situation<textarea value={experience.situation} onChange={(e) => setExperience((v) => ({ ...v, situation: e.target.value }))} rows={3} maxLength={4096} /></label>
            <label>Decision<textarea value={experience.decision} onChange={(e) => setExperience((v) => ({ ...v, decision: e.target.value }))} rows={3} maxLength={4096} /></label>
            <label>Rationale<textarea value={experience.rationale} onChange={(e) => setExperience((v) => ({ ...v, rationale: e.target.value }))} rows={2} maxLength={4096} /></label>
            <label>Outcome<textarea value={experience.outcome} onChange={(e) => setExperience((v) => ({ ...v, outcome: e.target.value }))} rows={2} maxLength={4096} /></label>
            <label>Tags<input value={experience.tags} onChange={(e) => setExperience((v) => ({ ...v, tags: e.target.value }))} placeholder="Rust, memory, design" /></label>
            <label>Confidence (0.0 - 1.0)<input type="number" min={0} max={1} step={0.05} value={experience.confidence} onChange={(e) => setExperience((v) => ({ ...v, confidence: e.target.value }))} /></label>
            <button className="new-chat-button" onClick={() => void createExperience()} disabled={busy}>Record Experience</button>
          </div>
          <div className="intelligence-record-list">{experiences.map((item) => <article key={item.id}>
            <strong>{item.category}</strong><p>{item.situation}</p><span>Decision: {item.decision}</span>
            {item.outcome && <span>Outcome: {item.outcome}</span>}<small>{new Date(item.created_at).toLocaleString()} · confidence {item.confidence}</small>
          </article>)}{!experiences.length && <p className="intelligence-help">아직 기록된 경험이 없어.</p>}</div>
        </article>
      </div>}

      {tab === 'domains' && <div className="intelligence-grid domain-grid">
        <article className="intelligence-panel"><div className="project-management-heading">AVAILABLE DOMAIN PACKS</div>
          <button className="secondary-button" onClick={() => void evaluateDomainRouting()} disabled={busy}>Evaluate Domain Router</button>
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
          <h3>Focus Areas</h3><ul>{activeDomain.focus.map((item) => <li key={item}>{item}</li>)}</ul>
          <h3>Source Policy</h3><ul>{activeDomain.source_policy.map((item) => <li key={item}>{item}</li>)}</ul>
          <h3>Evaluation Criteria</h3><ul>{activeDomain.evaluation.map((item) => <li key={item}>{item}</li>)}</ul>
          <div className="domain-instructions">{activeDomain.instructions}</div>
        </article>}
      </div>}

      {tab === 'security' && <div className="intelligence-grid">
        <article className="intelligence-panel">
          <div className="project-management-heading">PROJECT PERMISSIONS</div>
          <label className="intelligence-field"><span>Project</span><select value={selectedProject} onChange={(event) => setSelectedProject(event.target.value)}>
            <option value="">Select a project</option>{projects.map((project) => <option key={project.id} value={project.id}>{project.name}</option>)}
          </select></label>
          {selectedProject ? <>
            <div className="intelligence-form">
              <label>Capability<select value={grantCapability} onChange={(event) => setGrantCapability(event.target.value as 'workspace.read' | 'workspace.write')}>
                <option value="workspace.read">workspace.read</option><option value="workspace.write">workspace.write</option>
              </select></label>
              <label>Resource scope<input value={grantScope} onChange={(event) => setGrantScope(event.target.value)} placeholder="project or relative/path" /></label>
              <label>Expiry seconds<input type="number" min={60} max={2592000} value={grantTtl} onChange={(event) => setGrantTtl(event.target.value)} /></label>
              <label className="intelligence-checkbox"><input type="checkbox" checked={grantCapability === 'workspace.write' && oneTime} disabled={grantCapability === 'workspace.read'} onChange={(event) => setOneTime(event.target.checked)} /> One-time grant (write only)</label>
              <p className="intelligence-help">workspace.read는 화면 초기화 중 여러 API에서 사용되므로 재사용 Grant로 발급해. One-time은 workspace.write 작업에서만 사용할 수 있어.</p>
              <p className="intelligence-help">경로 범위 Grant는 직접 단일 파일 Read/Patch API에 적용돼. ProjectEngineeringPanel의 Patch Batch(파일 1개여도 Batch)는 project 범위 Read/Write가 필요해. Scan, Graph, Task, Audit와 Snapshot Restore도 project 범위 Grant가 필요해.</p>
              <button className="new-chat-button" onClick={() => void createGrant()} disabled={busy}>Issue Permission Grant</button>
            </div>
            <div className="intelligence-record-list">{grants.map((grant) => <article key={grant.id}>
              <strong>{grant.capability}</strong><span>Scope: {grant.resource_scope} · {grant.one_time ? 'one-time' : 'reusable'}</span>
              <small>{grant.revoked_at_unix ? 'Revoked' : grant.consumed_at_unix ? 'Consumed' : grant.expires_at_unix && now > 0 && grant.expires_at_unix * 1000 < now ? 'Expired' : 'Active'}</small>
              {!grant.revoked_at_unix && <button className="danger-action" onClick={() => void revokeGrant(grant.id)} disabled={busy}>Revoke</button>}
            </article>)}{!grants.length && <p className="intelligence-help">발급된 권한이 없어. 기본 정책은 Deny야.</p>}</div>
          </> : <p className="intelligence-help">권한을 관리할 프로젝트를 선택해 줘.</p>}
        </article>
        <article className="intelligence-panel">
          <div className="project-management-heading">EXECUTION AUDIT · {audit.length}</div>
          {auditLoadError && <div className="intelligence-help">Audit is unavailable: {auditLoadError}. Issue a project-scope workspace.read grant to inspect it.</div>}
          <p className="intelligence-help">프로젝트 권한 소비와 Patch 변경 이벤트를 확인해. SHA-256 체인을 재계산해 무결성을 검증할 수 있어.</p>
          <button className="secondary-button" onClick={() => void verifyAudit()} disabled={busy || !selectedProject}>Verify Audit Chain</button>
          {auditCheck && <div className={auditCheck.valid ? 'audit-status valid' : 'audit-status invalid'}>{auditCheck.valid ? 'Valid · ' + auditCheck.checked_events + ' events' : 'Invalid · ' + auditCheck.first_invalid_event_id}</div>}
          <div className="intelligence-record-list">{audit.map((event) => <article key={event.id}>
            <strong>{event.event_type}</strong><span>{event.resource_id || 'Project'} · {event.actor}</span>
            <small>{new Date(event.created_at_unix * 1000).toLocaleString()}</small><code>{event.event_hash}</code>
          </article>)}{!audit.length && <p className="intelligence-help">아직 기록된 이벤트가 없어.</p>}</div>
          <p className="intelligence-warning">process.execute는 아직 실행 API가 없어 권한 발급 UI에 노출하지 않아. 현재 Agent는 Shell 명령을 실행하지 않아.</p>
        </article>
      </div>}
    </section>
  )
}
