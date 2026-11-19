import { useCallback, useEffect, useState } from 'react'
import './ProjectEngineeringPanel.css'

async function api<T>(url: string, init?: RequestInit): Promise<T> {
  const headers = new Headers(init?.headers)
  headers.set('Accept', 'application/json')
  if (init?.body && !(typeof FormData !== 'undefined' && init.body instanceof FormData) && !headers.has('Content-Type')) {
    headers.set('Content-Type', 'application/json')
  }
  let response: Response
  try {
    response = await fetch(url, { ...init, headers })
  } catch (error) {
    if (error instanceof DOMException && error.name === 'AbortError') throw error
    throw new Error(error instanceof Error ? `Backend 연결 실패: ${error.message}` : 'Backend 연결 실패')
  }
  let raw: string
  try {
    raw = await response.text()
  } catch (error) {
    throw new Error(error instanceof Error ? `Backend 응답 수신 중 연결이 끊겼습니다: ${error.message}` : 'Backend 응답 수신 중 연결이 끊겼습니다.')
  }
  let data: unknown = null
  if (raw.trim()) {
    try { data = JSON.parse(raw) } catch { data = raw }
  }
  if (!response.ok) {
    const body = data && typeof data === 'object' ? data as { error?: unknown; details?: unknown; message?: unknown } : null
    const message = [body?.error, body?.details, body?.message].find((value) => typeof value === 'string' && value.trim())
    throw new Error(typeof message === 'string' ? message : typeof data === 'string' ? data.slice(0, 500) : `HTTP ${response.status} ${response.statusText}`.trim())
  }
  if (raw.trim() && typeof data === 'string') throw new Error(`Backend가 유효하지 않은 JSON 응답을 반환했습니다 (HTTP ${response.status}).`)
  return data as T
}

type BatchSummary = { batch_id: string; title: string; status: string; rollback_status: string | null; file_count: number; total_bytes: number; created_at: string }
type ProjectTask = { id: string; title: string; status: string; details?: Record<string, unknown> | null; updated_at: string }

const sampleFiles = JSON.stringify([
  { path: 'src/example.rs', proposed_content: '// Replace this with the complete proposed file content\n' },
], null, 2)

export default function ProjectEngineeringPanel({ projectId }: { projectId: string }) {
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const [result, setResult] = useState('')
  const [symbol, setSymbol] = useState('')
  const [batchTitle, setBatchTitle] = useState('Engineering Agent patch batch')
  const [patchPath, setPatchPath] = useState('')
  const [patchFileLoaded, setPatchFileLoaded] = useState(false)
  const [proposedContent, setProposedContent] = useState('')
  const [filesJson, setFilesJson] = useState(sampleFiles)
  const [batchId, setBatchId] = useState('')
  const [batchStatus, setBatchStatus] = useState('')
  const [rollbackStatus, setRollbackStatus] = useState<string | null>(null)
  const [batches, setBatches] = useState<BatchSummary[]>([])
  const [tasks, setTasks] = useState<ProjectTask[]>([])
  const [taskTitle, setTaskTitle] = useState('')
  const [task설명, setTask설명] = useState('')
  const [planGoal, setPlanGoal] = useState('')
  const [planSteps, setPlanSteps] = useState('')
  const [selectedTaskId, setSelectedTaskId] = useState('')

  const projectPath = encodeURIComponent(projectId)

  const loadBatches = useCallback(async () => {
    const data = await api<{ batches: BatchSummary[] }>('/api/projects/' + projectPath + '/patch-batches')
    if (!data || !Array.isArray(data.batches)) throw new Error('Backend Patch Batch 응답 형식이 올바르지 않습니다.')
    return data.batches
  }, [projectPath])

  const loadTasks = useCallback(async () => {
    const data = await api<{ items: ProjectTask[] }>('/api/projects/' + projectPath + '/tasks')
    if (!data || !Array.isArray(data.items)) throw new Error('Backend Task 응답 형식이 올바르지 않습니다.')
    return data.items
  }, [projectPath])

  // A mutation may already be committed when its follow-up list request fails.
  // Keep that distinction visible instead of reporting the whole action failed.
  const refreshTasksSafely = async () => {
    try {
      setTasks(await loadTasks())
    } catch (refreshError) {
      setError(`작업은 서버에 반영됐지만 Task 목록 새로고침에 실패했습니다: ${refreshError instanceof Error ? refreshError.message : '알 수 없는 오류'}`)
    }
  }

  const refreshBatchesSafely = async () => {
    try {
      setBatches(await loadBatches())
    } catch (refreshError) {
      setError(`작업은 서버에 반영됐지만 Patch Batch 목록 새로고침에 실패했습니다: ${refreshError instanceof Error ? refreshError.message : '알 수 없는 오류'}`)
    }
  }

  useEffect(() => {
    let cancelled = false
    setError('')
    setResult('')
    setBatchId('')
    setBatchStatus('')
    setRollbackStatus(null)
    setSelectedTaskId('')
    setBatches([])
    setTasks([])
    void Promise.all([loadBatches(), loadTasks()])
      .then(([nextBatches, nextTasks]) => {
        if (cancelled) return
        setBatches(nextBatches)
        setTasks(nextTasks)
      })
      .catch((err) => {
        if (!cancelled) setError(err instanceof Error ? err.message : 'Project engineering data load failed')
      })
    return () => { cancelled = true }
  }, [projectId, loadBatches, loadTasks])

  const inspect = async (name: string, path: string) => {
    setBusy(true); setError('')
    try {
      const data = await api<unknown>('/api/projects/' + projectPath + path)
      setResult(JSON.stringify({ operation: name, data }, null, 2))
    } catch (err) {
      setError(err instanceof Error ? err.message : name + ' failed')
    } finally { setBusy(false) }
  }

  const inspectImpact = async () => {
    if (!symbol.trim()) { setError('분석할 Symbol 이름을 입력해 줘.'); return }
    await inspect('Change impact: ' + symbol, '/impact?symbol=' + encodeURIComponent(symbol.trim()))
  }

  const createTask = async () => {
    if (!taskTitle.trim()) { setError('Task title을 입력해 줘.'); return }
    setBusy(true); setError('')
    try {
      await api('/api/projects/' + projectPath + '/tasks', {
        method: 'POST', body: JSON.stringify({ title: taskTitle, details: { description: task설명 } }),
      })
      setTaskTitle(''); setTask설명('')
      await refreshTasksSafely()
    } catch (err) { setError(err instanceof Error ? err.message : 'Task creation failed') }
    finally { setBusy(false) }
  }

  const createPlan = async () => {
    const steps = planSteps.split('\n').map((step) => step.trim()).filter(Boolean)
    if (!planGoal.trim() || !steps.length) { setError('계획 목표과 1개 이상의 step을 입력해 줘.'); return }
    setBusy(true); setError('')
    try {
      const result = await api<unknown>('/api/projects/' + projectPath + '/plan', {
        method: 'POST', body: JSON.stringify({ goal: planGoal, steps }),
      })
      setResult(JSON.stringify(result, null, 2))
      setPlanGoal(''); setPlanSteps('')
      await refreshTasksSafely()
    } catch (err) { setError(err instanceof Error ? err.message : 'Plan creation failed') }
    finally { setBusy(false) }
  }

  const allowedTransitions: Record<string, string[]> = {
    planned: ['in_progress', 'blocked', 'cancelled'],
    in_progress: ['blocked', 'failed', 'implemented', 'cancelled'],
    blocked: ['in_progress', 'cancelled'],
    failed: ['in_progress', 'cancelled'],
    implemented: ['awaiting_user_verification', 'in_progress', 'blocked'],
    awaiting_user_verification: ['verified', 'implemented', 'blocked'],
    verified: ['completed', 'implemented'],
    completed: [],
    cancelled: [],
  }

  const updateTask = async (task: ProjectTask, status: string) => {
    let verification_evidence: string | undefined
    if (status === 'verified') {
      const evidence = window.prompt('검증에 사용한 테스트 출력이나 증거를 입력해 줘.')
      if (!evidence?.trim()) return
      verification_evidence = evidence
    }
    setBusy(true); setError('')
    try {
      await api('/api/projects/' + projectPath + '/tasks/' + encodeURIComponent(task.id), {
        method: 'PUT', body: JSON.stringify({ status, verification_evidence }),
      })
      await refreshTasksSafely()
    } catch (err) { setError(err instanceof Error ? err.message : 'Task update failed') }
    finally { setBusy(false) }
  }

  const scheduleTask = async (task: ProjectTask, priority: number) => {
    const raw의존성 = task.details?.depends_on
    const dependencies = Array.isArray(raw의존성)
      ? raw의존성.filter((value): value is string => typeof value === 'string')
      : []
    setBusy(true); setError('')
    try {
      await api('/api/projects/' + projectPath + '/tasks/' + encodeURIComponent(task.id) + '/schedule', {
        method: 'PUT', body: JSON.stringify({ priority, depends_on: dependencies }),
      })
      await refreshTasksSafely()
    } catch (err) { setError(err instanceof Error ? err.message : 'Task scheduling failed') }
    finally { setBusy(false) }
  }

  const loadPatchFile = async () => {
    if (!patchPath.trim()) { setError('프로젝트 기준 파일 경로를 입력해 줘.'); return }
    setBusy(true); setError('')
    try {
      const data = await api<{ content: string }>('/api/projects/' + projectPath + '/file?path=' + encodeURIComponent(patchPath.trim()))
      setProposedContent(data.content)
      setPatchFileLoaded(true)
      setResult('현재 파일을 읽었어. 수정할 내용을 편집한 뒤 Proposal을 생성해.')
    } catch (err) { setError(err instanceof Error ? err.message : 'File read failed') }
    finally { setBusy(false) }
  }

  const createSingleFileBatch = async () => {
    if (!patchPath.trim() || !patchFileLoaded) { setError('파일을 먼저 불러오고 변경 내용을 입력해 줘.'); return }
    setBusy(true); setError('')
    try {
      const data = await api<{ batch_id: string; status: string }>('/api/projects/' + projectPath + '/patch-batches', {
        method: 'POST',
        body: JSON.stringify({ title: batchTitle, task_id: selectedTaskId || null, files: [{ path: patchPath.trim(), proposed_content: proposedContent }] }),
      })
      setBatchId(data.batch_id); setBatchStatus(data.status); setRollbackStatus(null)
      setResult(JSON.stringify(data, null, 2))
      await refreshBatchesSafely()
    } catch (err) { setError(err instanceof Error ? err.message : 'Single-file proposal failed') }
    finally { setBusy(false) }
  }

  const createBatch = async () => {
    setBusy(true); setError('')
    try {
      const files = JSON.parse(filesJson)
      if (!Array.isArray(files)) throw new Error('Files must be a JSON array')
      const data = await api<{ batch_id: string; status: string; file_count: number }>('/api/projects/' + projectPath + '/patch-batches', {
        method: 'POST', body: JSON.stringify({ title: batchTitle, task_id: selectedTaskId || null, files }),
      })
      setBatchId(data.batch_id)
      setBatchStatus(data.status)
      setResult(JSON.stringify(data, null, 2))
      await refreshBatchesSafely()
    } catch (err) { setError(err instanceof Error ? err.message : 'Patch Batch creation failed') }
    finally { setBusy(false) }
  }

  const loadBatch = async () => {
    if (!batchId) { setError('먼저 Patch Batch를 생성해 줘.'); return }
    setBusy(true); setError('')
    try {
      const data = await api<{ status?: string; rollback_status?: string | null }>('/api/projects/' + projectPath + '/patch-batches/' + encodeURIComponent(batchId))
      setBatchStatus(data.status || 'unknown')
      setRollbackStatus(data.rollback_status || null)
      setResult(JSON.stringify(data, null, 2))
    } catch (err) { setError(err instanceof Error ? err.message : 'Batch load failed') }
    finally { setBusy(false) }
  }

  const approveBatch = async () => {
    if (!batchId) { setError('패치 묶음 ID가 없어.'); return }
    setBusy(true); setError('')
    try {
      const data = await api<{ status: string }>('/api/projects/' + projectPath + '/patch-batches/' + encodeURIComponent(batchId) + '/approve', { method: 'POST' })
      setBatchStatus(data.status)
      setResult(JSON.stringify(data, null, 2))
      await refreshBatchesSafely()
    } catch (err) { setError(err instanceof Error ? err.message : 'Batch approval failed') }
    finally { setBusy(false) }
  }

  const rollbackBatch = async () => {
    if (!batchId || batchStatus !== 'applied' || rollbackStatus === 'rolled_back') {
      setError('아직 롤백할 수 있는 Patch Batch가 아니야.')
      return
    }
    if (!window.confirm('현재 파일이 적용 당시 Hash와 일치하는지 확인한 뒤 Batch 전체를 원본으로 복원해. 계속할까?')) return
    setBusy(true); setError('')
    try {
      const data = await api<{ status: string; audit_recorded: boolean }>('/api/projects/' + projectPath + '/patch-batches/' + encodeURIComponent(batchId) + '/rollback', { method: 'POST' })
      setRollbackStatus(data.status)
      setResult(JSON.stringify(data, null, 2))
      await refreshBatchesSafely()
    } catch (err) { setError(err instanceof Error ? err.message : 'Batch rollback failed') }
    finally { setBusy(false) }
  }

  const applyBatch = async () => {
    if (!batchId || batchStatus !== 'approved') { setError('승인된 Patch Batch만 적용할 수 있어.'); return }
    if (!window.confirm('승인된 Patch Batch가 Workspace 파일을 실제로 변경해. 적용할까?')) return
    setBusy(true); setError('')
    try {
      const data = await api<unknown>('/api/projects/' + projectPath + '/patch-batches/' + encodeURIComponent(batchId) + '/apply', { method: 'POST' })
      setBatchStatus('applied')
      setResult(JSON.stringify(data, null, 2))
      await refreshBatchesSafely()
    } catch (err) { setError(err instanceof Error ? err.message : 'Batch apply failed') }
    finally { setBusy(false) }
  }

  return (
    <section className="project-engineering-panel">
      <div className="project-management-heading">엔지니어링 에이전트 · 코드 분석</div>
      <p className="project-engineering-help">Workspace 분석 결과를 확인하고, 다중 파일 Patch를 제안·검토·승인·적용해. 분석과 Patch 제안에는 workspace.read, Patch 승인·적용·롤백과 Task 생성·상태 변경에는 workspace.write가 필요해. Plan은 read/write 모두 필요해.</p>
      <details className="project-engineering-patch" open>
        <summary>프로젝트 작업 및 계획 · {tasks.length}</summary>
        <div className="project-engineering-task-create">
          <label>새 작업 제목<input value={taskTitle} onChange={(event) => setTaskTitle(event.target.value)} maxLength={200} /></label>
          <label>설명<textarea value={task설명} onChange={(event) => setTask설명(event.target.value)} rows={2} maxLength={4096} /></label>
          <button onClick={() => void createTask()} disabled={busy || !taskTitle.trim()}>작업 만들기</button>
        </div>
        <div className="project-engineering-task-create">
          <label>계획 목표<input value={planGoal} onChange={(event) => setPlanGoal(event.target.value)} maxLength={4096} /></label>
          <label>계획 단계 · 한 줄에 하나씩<textarea value={planSteps} onChange={(event) => setPlanSteps(event.target.value)} rows={4} /></label>
          <button onClick={() => void createPlan()} disabled={busy || !planGoal.trim() || !planSteps.trim()}>작업 계획 생성</button>
        </div>
        <div className="project-engineering-task-list">{tasks.map((task) => <article key={task.id}>
          <strong>{task.title}</strong><small>{task.status} · {task.id}</small>
          {typeof task.details?.description === 'string' && <p>{task.details.description}</p>}
          <div className="project-engineering-task-controls">
            <select value="" onChange={(event) => { if (event.target.value) void updateTask(task, event.target.value) }} disabled={busy}>
              <option value="">상태 변경</option>
              {(allowedTransitions[task.status] || []).map((status) => <option key={status} value={status}>{status}</option>)}
            </select>
            <select value={Number(task.details?.priority || 3)} onChange={(event) => void scheduleTask(task, Number(event.target.value))} disabled={busy}>
              <option value={1}>우선순위 1 · 가장 높음</option><option value={2}>우선순위 2</option><option value={3}>우선순위 3</option><option value={4}>우선순위 4</option><option value={5}>우선순위 5 · 가장 낮음</option>
            </select>
            <button onClick={() => setSelectedTaskId(task.id)} className={selectedTaskId === task.id ? 'selected' : ''}>패치 묶음 연결</button>
          </div>
        </article>)}{!tasks.length && <small>등록된 작업이 없습니다.</small>}</div>
      </details>
      <div className="project-engineering-actions">
        <button onClick={() => void inspect('Project manifest', '/manifest')} disabled={busy}>프로젝트 구성 정보</button>
        <button onClick={() => void inspect('Semantic analysis', '/semantic')} disabled={busy}>의미 분석</button>
        <button onClick={() => void inspect('Symbol graph', '/symbol-graph')} disabled={busy}>심볼 그래프</button>
        <button onClick={() => void inspect('Call graph', '/call-graph?depth=2&limit=500')} disabled={busy}>호출 그래프</button>
        <button onClick={() => void inspect('의존성', '/dependencies')} disabled={busy}>의존성</button>
      </div>
      <div className="project-engineering-impact">
        <input value={symbol} onChange={(event) => setSymbol(event.target.value)} placeholder="영향을 분석할 심볼 이름" />
        <button onClick={() => void inspectImpact()} disabled={busy || !symbol.trim()}>영향 분석</button>
      </div>
      <div className="project-engineering-batch-list">
        <strong>최근 패치 묶음 · {batches.length}</strong>
        {batches.map((batch) => <button key={batch.batch_id} onClick={() => { setBatchId(batch.batch_id); setBatchStatus(batch.status); setRollbackStatus(batch.rollback_status); setResult('') }}>
          <span>{batch.title}</span><b>{batch.status}</b><small>{batch.file_count} files · {new Date(batch.created_at).toLocaleString()}</small>
        </button>)}
        {!batches.length && <small>생성된 패치 묶음이 없습니다.</small>}
      </div>
      <details className="project-engineering-patch">
        <summary>다중 파일 패치 묶음</summary>
        <p>각 항목에는 project-relative path와 변경 후 전체 파일 내용을 넣어 줘. 최대 20개 파일, 전체 5 MiB 제한이 적용돼.</p>
        <label>패치 묶음 이름<input value={batchTitle} onChange={(event) => setBatchTitle(event.target.value)} maxLength={160} /></label>
        <label>연결할 작업<select value={selectedTaskId} onChange={(event) => setSelectedTaskId(event.target.value)}>
          <option value="">작업 연결 안 함</option>{tasks.map((task) => <option key={task.id} value={task.id}>{task.title} · {task.status}</option>)}
        </select></label>
        <div className="project-engineering-single-file">
          <label>프로젝트 기준 파일 경로<input value={patchPath} onChange={(event) => { setPatchPath(event.target.value); setPatchFileLoaded(false) }} placeholder="src/main.rs" /></label>
          <button onClick={() => void loadPatchFile()} disabled={busy || !patchPath.trim()}>현재 파일 불러오기</button>
          <label>변경할 전체 파일 내용<textarea value={proposedContent} onChange={(event) => setProposedContent(event.target.value)} rows={12} spellCheck={false} /></label>
          <button onClick={() => void createSingleFileBatch()} disabled={busy || !patchPath.trim() || !patchFileLoaded}>단일 파일 변경안 만들기</button>
        </div>
        <label>고급 설정 · 다중 파일 JSON<textarea value={filesJson} onChange={(event) => setFilesJson(event.target.value)} rows={10} spellCheck={false} /></label>
        <div className="project-engineering-actions">
          <button onClick={() => void createBatch()} disabled={busy}>변경안 만들기</button>
          <button onClick={() => void loadBatch()} disabled={busy || !batchId}>상태 새로고침</button>
          <button onClick={() => void approveBatch()} disabled={busy || !batchId || batchStatus !== 'proposed'}>승인</button>
          <button className="project-engineering-apply" onClick={() => void applyBatch()} disabled={busy || !batchId || batchStatus !== 'approved'}>변경 적용</button>
          <button onClick={() => void rollbackBatch()} disabled={busy || !batchId || batchStatus !== 'applied' || rollbackStatus === 'rolled_back'}>변경 되돌리기</button>
        </div>
        {batchId && <div className="project-engineering-batch-state"><span>Batch</span><code>{batchId}</code><strong>{batchStatus || 'unknown'}</strong></div>}
      </details>
      {error && <div className="project-engineering-error">{error}</div>}
      {result && <pre className="project-engineering-result">{result}</pre>}
    </section>
  )
}
