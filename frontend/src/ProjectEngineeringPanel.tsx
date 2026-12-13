import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import './ProjectEngineeringPanel.css'
import ProjectTracePanel from './ProjectTracePanel'

async function api<T>(url: string, init?: RequestInit): Promise<T> {
  const headers = new Headers(init?.headers)
  headers.set('Accept', 'application/json')
  const controlToken = window.sessionStorage.getItem('crai-control-token') || ''
  if (controlToken) headers.set('x-crai-control-token', controlToken)
  if (init?.body && !(typeof FormData !== 'undefined' && init.body instanceof FormData) && !headers.has('Content-Type')) {
    headers.set('Content-Type', 'application/json')
  }
  let response: Response
  try {
    response = await fetch(url, { ...init, headers })
  } catch (error) {
    if (error instanceof DOMException && error.name === 'AbortError') throw error
    throw new Error(error instanceof Error ? `Backend 연결 실패: ${error.message}` : 'Backend 연결 실패', { cause: error })
  }
  let raw: string
  try {
    raw = await response.text()
  } catch (error) {
    throw new Error(error instanceof Error ? `Backend 응답 수신 중 연결이 끊겼습니다: ${error.message}` : 'Backend 응답 수신 중 연결이 끊겼습니다.', { cause: error })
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
  if (init?.method && init.method.toUpperCase() !== 'GET') window.dispatchEvent(new Event('crai-permissions-updated'))
  return data as T
}

type ProjectPermissionGrant = { capability: string; resource_scope: string; expires_at_unix: number | null; one_time: boolean; consumed_at_unix: number | null; revoked_at_unix: number | null }
type BatchSummary = { batch_id: string; title: string; status: string; rollback_status: string | null; file_count: number; total_bytes: number; created_at: string }
type ProjectTask = { id: string; title: string; status: string; allowed_transitions: string[]; details?: Record<string, unknown> | null; updated_at: string }
type AgentRunSummary = { run_id: string; status: string; request: string; started_at_unix: number; updated_at_unix: number; finished_at_unix: number | null; checkpoint_count?: number; round_count?: number; execution_stage?: string | null; execution_round?: number | null; execution_action_index?: number | null; resume_available?: boolean; repair_attempted?: boolean; repair_attempt_count?: number; cancel_requested?: boolean }

function agentRunRepairLabel(run: AgentRunSummary): string {
  const attempts = run.repair_attempt_count ?? (run.repair_attempted ? 1 : 0)
  if (attempts >= 3) return 'budget exhausted (3/3)'
  if (attempts > 0) return `${attempts}/3 attempts`
  if ((run.status === 'failed' || run.status === 'awaiting_approval') && run.resume_available && !run.cancel_requested) return '0/3 available'
  if (run.status === 'failed') return 'unavailable'
  return 'not applicable'
}

const sampleFiles = JSON.stringify([
  { path: 'src/example.rs', proposed_content: '// Replace this with the complete proposed file content\n' },
], null, 2)

export default function ProjectEngineeringPanel({
  projectId,
  onOpenAssetProject,
}: {
  projectId: string
  onOpenAssetProject?: (assetProjectId: string, jobId: string) => void
}) {
  const [busy, setBusy] = useState(false)
  const [permissionGrants, setPermissionGrants] = useState<ProjectPermissionGrant[]>([])
  const [permissionGrantStatus, setPermissionGrantStatus] = useState<'loading' | 'ready' | 'missing_token' | 'error'>('loading')
  const [permissionNowUnix, setPermissionNowUnix] = useState(0)
  const permissionRequestSequenceRef = useRef(0)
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
  const [agentRuns, setAgentRuns] = useState<AgentRunSummary[]>([])
  const [selectedAgentRun, setSelectedAgentRun] = useState<Record<string, unknown> | null>(null)
  const [checkResult, setCheckResult] = useState<Record<string, unknown> | null>(null)
  const [tasks, setTasks] = useState<ProjectTask[]>([])
  const [taskTitle, setTaskTitle] = useState('')
  const [taskDescription, setTaskDescription] = useState('')
  const [taskAgentRole, setTaskAgentRole] = useState<'Architect' | 'Developer' | 'Reviewer' | 'Tester'>('Developer')
  const [planGoal, setPlanGoal] = useState('')
  const [planSteps, setPlanSteps] = useState('')
  const [selectedTaskId, setSelectedTaskId] = useState('')
  const [schedulerResult, setSchedulerResult] = useState<Record<string, unknown> | null>(null)
  const [schedulerStatus, setSchedulerStatus] = useState<Record<string, unknown> | null>(null)
  const [studioState, setStudioState] = useState<{ projectId: string; status: 'loaded' | 'error'; data?: Record<string, unknown>; error?: string } | null>(null)
  const studioNext = studioState?.projectId === projectId && studioState.status === 'loaded' ? studioState.data ?? null : null
  const dagData = studioNext?.agent_task_dag as Record<string, unknown> | undefined
  const dagReadyTasks = Array.isArray(dagData?.immediately_runnable_parallel_group)
    ? dagData.immediately_runnable_parallel_group as unknown[]
    : []
  const dagWaves = Array.isArray(dagData?.topological_waves) ? dagData.topological_waves as unknown[][] : []
  const dagHasWork = dagReadyTasks.length > 0 || dagWaves.some((wave) => wave.length > 0)
  const studioBusy = studioState?.projectId !== projectId
  const studioError = studioState?.projectId === projectId && studioState.status === 'error' ? studioState.error ?? '' : ''
  const activeProjectId = useRef(projectId)
  useLayoutEffect(() => { activeProjectId.current = projectId }, [projectId])

  const projectPath = encodeURIComponent(projectId)

  const refreshPermissionGrants = useCallback(async () => {
    const sequence = ++permissionRequestSequenceRef.current
    const token = window.sessionStorage.getItem('crai-control-token') || ''
    if (!token) {
      if (sequence === permissionRequestSequenceRef.current) {
        setPermissionGrants([])
        setPermissionGrantStatus('missing_token')
      }
      return
    }
    try {
      const data = await api<{ grants: ProjectPermissionGrant[] }>('/api/projects/' + encodeURIComponent(projectId) + '/permission-grants')
      if (sequence !== permissionRequestSequenceRef.current) return
      if (!Array.isArray(data.grants)) throw new Error('Permission Grant response shape is invalid')
      setPermissionGrants(data.grants)
      setPermissionNowUnix(Math.floor(Date.now() / 1000))
      setPermissionGrantStatus('ready')
    } catch {
      if (sequence !== permissionRequestSequenceRef.current) return
      setPermissionGrants([])
      setPermissionGrantStatus('error')
    }
  }, [projectId])

  useEffect(() => {
    const initialRefresh = window.setTimeout(() => void refreshPermissionGrants(), 0)
    const timer = window.setInterval(() => void refreshPermissionGrants(), 5000)
    window.addEventListener('crai-control-token-updated', refreshPermissionGrants)
    window.addEventListener('crai-permissions-updated', refreshPermissionGrants)
    return () => {
      window.clearTimeout(initialRefresh)
      window.clearInterval(timer)
      window.removeEventListener('crai-control-token-updated', refreshPermissionGrants)
      window.removeEventListener('crai-permissions-updated', refreshPermissionGrants)
      permissionRequestSequenceRef.current += 1
    }
  }, [refreshPermissionGrants])

  const hasActiveGrant = (capability: string) => {
    const now = permissionNowUnix
    return permissionGrantStatus === 'ready' && permissionGrants.some((grant) =>
      grant.capability === capability &&
      grant.resource_scope === 'project' &&
      grant.revoked_at_unix == null &&
      (grant.expires_at_unix == null || grant.expires_at_unix > now) &&
      (!grant.one_time || grant.consumed_at_unix == null),
    )
  }
  const hasWorkspaceReadGrant = hasActiveGrant('workspace.read')
  const hasWorkspaceWriteGrant = hasActiveGrant('workspace.write')
  const hasProcessExecuteGrant = hasActiveGrant('process.execute')

  const isCurrentProject = (requestProjectId: string) => activeProjectId.current === requestProjectId
  const isAmbiguousMutationFailure = (error: unknown) => {
    const message = error instanceof Error ? error.message : String(error)
    return (error instanceof DOMException && error.name === 'AbortError')
      || message.startsWith('Backend 연결 실패:')
      || message.startsWith('Backend 응답 수신 중 연결이 끊겼습니다:')
      || message.startsWith('Backend가 유효하지 않은 JSON 응답을 반환했습니다')
  }

  const reconcileBatchAfterMutationFailure = async (requestProjectId: string, requestBatchId: string, operation: string, originalError: unknown) => {
    if (!isCurrentProject(requestProjectId)) return
    const requestPath = encodeURIComponent(requestProjectId)
    try {
      const detail = await api<{ batch_id: string; status: string; rollback_status?: string | null }>(
        `/api/projects/${requestPath}/patch-batches/${encodeURIComponent(requestBatchId)}`,
      )
      if (!isCurrentProject(requestProjectId)) return
      if (!detail || detail.batch_id !== requestBatchId || typeof detail.status !== 'string') {
        throw new Error('서버가 Patch Batch 상세 상태를 예상한 형식으로 반환하지 않았습니다.')
      }
      setBatchId(detail.batch_id)
      setBatchStatus(detail.status)
      setRollbackStatus(detail.rollback_status ?? null)
      setResult(JSON.stringify(detail, null, 2))

      let listWarning = ''
      try {
        const latestBatches = await api<{ batches: BatchSummary[] }>(`/api/projects/${requestPath}/patch-batches`)
        if (isCurrentProject(requestProjectId) && Array.isArray(latestBatches.batches)) {
          setBatches(latestBatches.batches)
        } else if (isCurrentProject(requestProjectId)) {
          listWarning = ' Patch Batch 목록 응답 형식이 올바르지 않습니다.'
        }
      } catch (listError) {
        if (!isCurrentProject(requestProjectId)) return
        listWarning = ` Patch Batch 목록 갱신은 실패했습니다: ${listError instanceof Error ? listError.message : String(listError)}.`
      }
      if (!isCurrentProject(requestProjectId)) return
      setError(`${operation} 응답을 받지 못해 상세 상태를 다시 조회했습니다. 현재 상태: ${detail.status}${detail.rollback_status ? ` / rollback: ${detail.rollback_status}` : ''}.${listWarning} 원래 요청 오류: ${originalError instanceof Error ? originalError.message : String(originalError)}`)
    } catch (reconcileError) {
      if (!isCurrentProject(requestProjectId)) return
      setError(`${operation} 응답이 불명확하고 Patch Batch 재조회도 실패했습니다. 서버 상태를 확인한 뒤 다시 시도해 주세요. 원래 오류: ${originalError instanceof Error ? originalError.message : String(originalError)}. 재조회 오류: ${reconcileError instanceof Error ? reconcileError.message : String(reconcileError)}`)
    }
  }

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

  const loadAgentRuns = useCallback(async () => {
    const data = await api<{ items: AgentRunSummary[] }>('/api/projects/' + projectPath + '/agent-runs')
    if (!data || !Array.isArray(data.items)) throw new Error('Backend Agent Run 응답 형식이 올바르지 않습니다.')
    return data.items
  }, [projectPath])

  const runCargoCheck = async () => {
    const requestProjectId = projectId
    setBusy(true); setError(''); setCheckResult(null)
    try {
      const result = await api<Record<string, unknown>>('/api/projects/' + encodeURIComponent(requestProjectId) + '/checks', { method: 'POST' })
      if (isCurrentProject(requestProjectId)) setCheckResult(result)
    } catch (err) {
      if (isCurrentProject(requestProjectId)) setError(err instanceof Error ? err.message : '허용된 cargo check 실행에 실패했습니다.')
    } finally {
      if (isCurrentProject(requestProjectId)) setBusy(false)
    }
  }

  const attachCheckToRun = async () => {
    const runId = typeof selectedAgentRun?.run_id === 'string' ? selectedAgentRun.run_id : ''
    const checkId = typeof checkResult?.check_id === 'string' ? checkResult.check_id : ''
    if (!runId || !checkId) { setError('Agent Run과 Compiler Check를 먼저 선택해 줘.'); return }
    const requestProjectId = projectId
    setBusy(true); setError('')
    try {
      await api('/api/projects/' + encodeURIComponent(requestProjectId) + '/agent-runs/' + encodeURIComponent(runId) + '/verification', {
        method: 'POST', body: JSON.stringify({ check_id: checkId }),
      })
      if (!isCurrentProject(requestProjectId)) return
      await inspectAgentRun(runId)
      setAgentRuns(await loadAgentRuns())
    } catch (err) {
      if (isCurrentProject(requestProjectId)) setError(err instanceof Error ? err.message : '검증 결과 연결에 실패했습니다.')
    } finally {
      if (isCurrentProject(requestProjectId)) setBusy(false)
    }
  }

  const resumeAgentRun = async () => {
    const runId = typeof selectedAgentRun?.run_id === 'string' ? selectedAgentRun.run_id : ''
    const resumableStatus = selectedAgentRun?.status === 'failed' || selectedAgentRun?.status === 'awaiting_approval'
    if (!runId || !resumableStatus || selectedAgentRun?.resume_available !== true || selectedAgentRun?.cancel_requested === true) {
      setError('실패 상태이거나 승인된 Toolchain Job이 완료된 Agent Run을 선택해 줘.')
      return
    }
    const requestProjectId = projectId
    setBusy(true); setError('')
    try {
      const result = await api<Record<string, unknown>>(
        '/api/projects/' + encodeURIComponent(requestProjectId) + '/agent-runs/' + encodeURIComponent(runId) + '/resume',
        { method: 'POST' },
      )
      if (!isCurrentProject(requestProjectId)) return
      setResult(JSON.stringify(result, null, 2))
      await inspectAgentRun(runId)
      setAgentRuns(await loadAgentRuns())
    } catch (err) {
      if (isCurrentProject(requestProjectId)) setError(err instanceof Error ? err.message : 'Agent Run 재개에 실패했습니다.')
    } finally {
      if (isCurrentProject(requestProjectId)) setBusy(false)
    }
  }

  const recoverStaleAgentRuns = async () => {
    const requestProjectId = projectId
    setBusy(true); setError(''); setResult('')
    try {
      const recovered = await api<{ recovered_count: number; stale_after_seconds: number; checkpoints_preserved: boolean; actions_replayed: boolean }>(
        '/api/projects/' + encodeURIComponent(requestProjectId) + '/agent-runs/recover-stale',
        { method: 'POST' },
      )
      if (!isCurrentProject(requestProjectId)) return
      setResult(JSON.stringify(recovered, null, 2))
      setAgentRuns(await loadAgentRuns())
    } catch (err) {
      if (isCurrentProject(requestProjectId)) setError(err instanceof Error ? err.message : '오래된 Agent Run 복구에 실패했습니다.')
    } finally {
      if (isCurrentProject(requestProjectId)) setBusy(false)
    }
  }

  const cancelAgentRun = async () => {
    const runId = typeof selectedAgentRun?.run_id === 'string' ? selectedAgentRun.run_id : ''
    if (!runId || selectedAgentRun?.status !== 'running' || selectedAgentRun?.cancel_requested === true) {
      setError('취소 요청을 보낼 수 있는 실행 중 Agent Run을 선택해 줘.')
      return
    }
    const requestProjectId = projectId
    setBusy(true); setError('')
    try {
      const result = await api<Record<string, unknown>>(
        '/api/projects/' + encodeURIComponent(requestProjectId) + '/agent-runs/' + encodeURIComponent(runId) + '/cancel',
        { method: 'POST' },
      )
      if (!isCurrentProject(requestProjectId)) return
      setResult(JSON.stringify(result, null, 2))
      await inspectAgentRun(runId)
      setAgentRuns(await loadAgentRuns())
    } catch (err) {
      if (isCurrentProject(requestProjectId)) setError(err instanceof Error ? err.message : 'Agent Run 취소 요청에 실패했습니다.')
    } finally {
      if (isCurrentProject(requestProjectId)) setBusy(false)
    }
  }

  const inspectAgentRun = async (runId: string) => {
    const requestProjectId = projectId
    try {
      const detail = await api<Record<string, unknown>>('/api/projects/' + encodeURIComponent(requestProjectId) + '/agent-runs/' + encodeURIComponent(runId))
      if (isCurrentProject(requestProjectId)) setSelectedAgentRun(detail)
    } catch (err) {
      if (isCurrentProject(requestProjectId)) setError(err instanceof Error ? err.message : 'Agent Run 조회에 실패했습니다.')
    }
  }

  // A mutation may already be committed when its follow-up list request fails.
  // Keep that distinction visible instead of reporting the whole action failed.
  const refreshTasksSafely = async (requestProjectId: string = projectId) => {
    try {
      const latestTasks = await loadTasks()
      if (!isCurrentProject(requestProjectId)) return
      setTasks(latestTasks)
      try {
        const latestStudio = await api<Record<string, unknown>>('/api/projects/' + encodeURIComponent(requestProjectId) + '/studio/next-step')
        if (isCurrentProject(requestProjectId)) setStudioState({ projectId: requestProjectId, status: 'loaded', data: latestStudio })
      } catch (studioRefreshError) {
        if (isCurrentProject(requestProjectId)) {
          setStudioState({ projectId: requestProjectId, status: 'error', error: studioRefreshError instanceof Error ? studioRefreshError.message : 'Studio Workflow 갱신에 실패했습니다.' })
        }
      }
    } catch (refreshError) {
      if (isCurrentProject(requestProjectId)) {
        setError(`작업은 서버에 반영됐지만 Task 목록 새로고침에 실패했습니다: ${refreshError instanceof Error ? refreshError.message : '알 수 없는 오류'}`)
      }
    }
  }

  const refreshBatchesSafely = async (requestProjectId: string = projectId) => {
    try {
      const latestBatches = await loadBatches()
      if (isCurrentProject(requestProjectId)) setBatches(latestBatches)
    } catch (refreshError) {
      if (isCurrentProject(requestProjectId)) {
        setError(`작업은 서버에 반영됐지만 Patch Batch 목록 새로고침에 실패했습니다: ${refreshError instanceof Error ? refreshError.message : '알 수 없는 오류'}`)
      }
    }
  }

  useEffect(() => {
    let cancelled = false
    void api<Record<string, unknown>>('/api/projects/' + encodeURIComponent(projectId) + '/agent-task-scheduler')
      .then((status) => { if (!cancelled) setSchedulerStatus(status) })
      .catch(() => { if (!cancelled) setSchedulerStatus(null) })
    return () => { cancelled = true }
  }, [projectId])

  useEffect(() => {
    let cancelled = false
    void api<Record<string, unknown>>('/api/projects/' + projectPath + '/studio/next-step')
      .then((data) => {
        if (!cancelled) setStudioState({ projectId, status: 'loaded', data })
      })
      .catch((err) => {
        if (!cancelled) setStudioState({ projectId, status: 'error', error: err instanceof Error ? err.message : 'Studio Workflow 상태를 불러오지 못했습니다.' })
      })
    return () => { cancelled = true }
  }, [projectId, projectPath])

  useEffect(() => {
    let cancelled = false
    void Promise.all([loadBatches(), loadTasks(), loadAgentRuns()])
      .then(([nextBatches, nextTasks, nextAgentRuns]) => {
        if (cancelled) return
        setBatches(nextBatches)
        setTasks(nextTasks)
        setAgentRuns(nextAgentRuns)
      })
      .catch((err) => {
        if (!cancelled) setError(err instanceof Error ? err.message : '프로젝트 엔지니어링 데이터를 불러오지 못했습니다.')
      })
    return () => { cancelled = true }
  }, [projectId, loadBatches, loadTasks, loadAgentRuns])

  const inspect = async (name: string, path: string) => {
    const requestProjectId = projectId
    const requestProjectPath = encodeURIComponent(requestProjectId)
    setBusy(true); setError('')
    try {
      const data = await api<unknown>('/api/projects/' + requestProjectPath + path)
      if (!isCurrentProject(requestProjectId)) return
      setResult(JSON.stringify({ operation: name, data }, null, 2))
    } catch (err) {
      if (isCurrentProject(requestProjectId)) setError(err instanceof Error ? err.message : name + ' failed')
    } finally {
      if (isCurrentProject(requestProjectId)) setBusy(false)
    }
  }

  const inspectImpact = async () => {
    if (!symbol.trim()) { setError('분석할 Symbol 이름을 입력해 줘.'); return }
    await inspect('Change impact: ' + symbol, '/impact?symbol=' + encodeURIComponent(symbol.trim()))
  }

  const createTask = async () => {
    if (!taskTitle.trim()) { setError('Task title을 입력해 줘.'); return }
    const requestProjectId = projectId
    const requestProjectPath = encodeURIComponent(requestProjectId)
    setBusy(true); setError('')
    try {
      await api('/api/projects/' + requestProjectPath + '/tasks', {
        method: 'POST', body: JSON.stringify({ title: taskTitle, details: { description: taskDescription, agent_role: taskAgentRole, priority: 3 } }),
      })
      if (!isCurrentProject(requestProjectId)) return
      setTaskTitle(''); setTaskDescription(''); setTaskAgentRole('Developer')
      await refreshTasksSafely(requestProjectId)
    } catch (err) {
      if (isCurrentProject(requestProjectId)) setError(err instanceof Error ? err.message : '작업 생성에 실패했습니다.')
    } finally {
      if (isCurrentProject(requestProjectId)) setBusy(false)
    }
  }

  const dispatchReadyTasks = async () => {
    const requestProjectId = projectId
    setBusy(true); setError(''); setSchedulerResult(null)
    try {
      const result = await api<Record<string, unknown>>(
        '/api/projects/' + encodeURIComponent(requestProjectId) + '/agent-task-scheduler/claim',
        { method: 'POST', body: JSON.stringify({ max_parallelism: 1, worker_id: 'project-engineering-ui' }) },
      )
      if (!isCurrentProject(requestProjectId)) return
      setSchedulerResult(result)
      setSchedulerStatus(await api<Record<string, unknown>>(
        '/api/projects/' + encodeURIComponent(requestProjectId) + '/agent-task-scheduler',
      ))
      await refreshTasksSafely(requestProjectId)
      setAgentRuns(await loadAgentRuns())
    } catch (err) {
      if (isCurrentProject(requestProjectId)) setError(err instanceof Error ? err.message : 'DAG Agent 실행 요청에 실패했습니다.')
    } finally {
      if (isCurrentProject(requestProjectId)) setBusy(false)
    }
  }

  const stopDagScheduler = async () => {
    const requestProjectId = projectId
    setBusy(true); setError('')
    try {
      const result = await api<Record<string, unknown>>(
        '/api/projects/' + encodeURIComponent(requestProjectId) + '/agent-task-scheduler/stop',
        { method: 'POST', body: JSON.stringify({}) },
      )
      if (!isCurrentProject(requestProjectId)) return
      setSchedulerStatus(result)
      setSchedulerResult(result)
    } catch (err) {
      if (isCurrentProject(requestProjectId)) setError(err instanceof Error ? err.message : 'DAG Scheduler 중지에 실패했습니다.')
    } finally {
      if (isCurrentProject(requestProjectId)) setBusy(false)
    }
  }

  const createPlan = async () => {
    const steps = planSteps.split('\n').map((step) => step.trim()).filter(Boolean)
    if (!planGoal.trim() || !steps.length) { setError('계획 목표와 1개 이상의 단계를 입력해 줘.'); return }
    const requestProjectId = projectId
    const requestProjectPath = encodeURIComponent(requestProjectId)
    setBusy(true); setError('')
    try {
      const result = await api<unknown>('/api/projects/' + requestProjectPath + '/plan', {
        method: 'POST', body: JSON.stringify({ goal: planGoal, steps }),
      })
      if (!isCurrentProject(requestProjectId)) return
      setResult(JSON.stringify(result, null, 2))
      setPlanGoal(''); setPlanSteps('')
      await refreshTasksSafely(requestProjectId)
    } catch (err) {
      if (isCurrentProject(requestProjectId)) setError(err instanceof Error ? err.message : '작업 계획 생성에 실패했습니다.')
    } finally {
      if (isCurrentProject(requestProjectId)) setBusy(false)
    }
  }

  const updateTask = async (task: ProjectTask, status: string) => {
    let verification_evidence: string | undefined
    if (status === 'verified') {
      const evidence = window.prompt('검증에 사용한 테스트 출력이나 증거를 입력해 줘.')
      if (!evidence?.trim()) return
      verification_evidence = evidence
    }
    const requestProjectId = projectId
    const requestProjectPath = encodeURIComponent(requestProjectId)
    setBusy(true); setError('')
    try {
      await api('/api/projects/' + requestProjectPath + '/tasks/' + encodeURIComponent(task.id), {
        method: 'PUT', body: JSON.stringify({ status, verification_evidence }),
      })
      if (!isCurrentProject(requestProjectId)) return
      await refreshTasksSafely(requestProjectId)
    } catch (err) {
      if (isCurrentProject(requestProjectId)) setError(err instanceof Error ? err.message : '작업 상태 변경에 실패했습니다.')
    } finally {
      if (isCurrentProject(requestProjectId)) setBusy(false)
    }
  }

  const scheduleTask = async (task: ProjectTask, priority: number) => {
    const rawDependencies = task.details?.depends_on
    const dependencies = Array.isArray(rawDependencies)
      ? rawDependencies.filter((value): value is string => typeof value === 'string')
      : []
    const requestProjectId = projectId
    const requestProjectPath = encodeURIComponent(requestProjectId)
    setBusy(true); setError('')
    try {
      await api('/api/projects/' + requestProjectPath + '/tasks/' + encodeURIComponent(task.id) + '/schedule', {
        method: 'PUT', body: JSON.stringify({ priority, depends_on: dependencies }),
      })
      if (!isCurrentProject(requestProjectId)) return
      await refreshTasksSafely(requestProjectId)
    } catch (err) {
      if (isCurrentProject(requestProjectId)) setError(err instanceof Error ? err.message : '작업 일정 변경에 실패했습니다.')
    } finally {
      if (isCurrentProject(requestProjectId)) setBusy(false)
    }
  }

  const loadPatchFile = async () => {
    if (!patchPath.trim()) { setError('프로젝트 기준 파일 경로를 입력해 줘.'); return }
    const requestProjectId = projectId
    const requestProjectPath = encodeURIComponent(requestProjectId)
    const requestFilePath = patchPath.trim()
    setBusy(true); setError('')
    try {
      const data = await api<{ content: string }>('/api/projects/' + requestProjectPath + '/file?path=' + encodeURIComponent(requestFilePath))
      if (!isCurrentProject(requestProjectId)) return
      setProposedContent(data.content)
      setPatchFileLoaded(true)
      setResult('현재 파일을 읽었어. 수정할 내용을 편집한 뒤 Proposal을 생성해.')
    } catch (err) {
      if (isCurrentProject(requestProjectId)) setError(err instanceof Error ? err.message : '파일을 읽지 못했습니다.')
    } finally {
      if (isCurrentProject(requestProjectId)) setBusy(false)
    }
  }

  const createSingleFileBatch = async () => {
    if (!patchPath.trim() || !patchFileLoaded) { setError('파일을 먼저 불러오고 변경 내용을 입력해 줘.'); return }
    const requestProjectId = projectId
    const requestProjectPath = encodeURIComponent(requestProjectId)
    setBusy(true); setError('')
    try {
      const data = await api<{ batch_id: string; status: string }>(`/api/projects/${requestProjectPath}/patch-batches`, {
        method: 'POST',
        body: JSON.stringify({ title: batchTitle, task_id: selectedTaskId || null, files: [{ path: patchPath.trim(), proposed_content: proposedContent }] }),
      })
      if (!isCurrentProject(requestProjectId)) return
      setBatchId(data.batch_id); setBatchStatus(data.status); setRollbackStatus(null)
      setResult(JSON.stringify(data, null, 2))
      await refreshBatchesSafely()
    } catch (err) { if (isCurrentProject(requestProjectId)) setError(err instanceof Error ? err.message : '단일 파일 패치 제안 생성에 실패했습니다.') }
    finally { if (isCurrentProject(requestProjectId)) setBusy(false) }
  }

  const createBatch = async () => {
    const requestProjectId = projectId
    const requestProjectPath = encodeURIComponent(requestProjectId)
    setBusy(true); setError('')
    try {
      let files: unknown
      try { files = JSON.parse(filesJson) } catch { throw new Error('파일 목록 JSON 형식이 올바르지 않습니다. JSON 배열 형식으로 입력해 주세요.') }
      if (!Array.isArray(files)) throw new Error('파일 목록은 JSON 배열이어야 합니다.')
      const data = await api<{ batch_id: string; status: string; file_count: number }>(`/api/projects/${requestProjectPath}/patch-batches`, {
        method: 'POST', body: JSON.stringify({ title: batchTitle, task_id: selectedTaskId || null, files }),
      })
      if (!isCurrentProject(requestProjectId)) return
      setBatchId(data.batch_id); setBatchStatus(data.status); setRollbackStatus(null)
      setResult(JSON.stringify(data, null, 2))
      await refreshBatchesSafely()
    } catch (err) { if (isCurrentProject(requestProjectId)) setError(err instanceof Error ? err.message : 'Patch Batch 생성에 실패했습니다.') }
    finally { if (isCurrentProject(requestProjectId)) setBusy(false) }
  }

  const loadBatch = async () => {
    const requestProjectId = projectId
    const requestBatchId = batchId
    if (!requestBatchId) { setError('먼저 Patch Batch를 생성해 줘.'); return }
    const requestProjectPath = encodeURIComponent(requestProjectId)
    setBusy(true); setError('')
    try {
      const data = await api<{ batch_id: string; status?: string; rollback_status?: string | null }>(`/api/projects/${requestProjectPath}/patch-batches/${encodeURIComponent(requestBatchId)}`)
      if (!isCurrentProject(requestProjectId)) return
      setBatchStatus(data.status || 'unknown')
      setRollbackStatus(data.rollback_status || null)
      setResult(JSON.stringify(data, null, 2))
    } catch (err) { if (isCurrentProject(requestProjectId)) setError(err instanceof Error ? err.message : 'Patch Batch 상세 정보를 불러오지 못했습니다.') }
    finally { if (isCurrentProject(requestProjectId)) setBusy(false) }
  }

  const approveBatch = async () => {
    const requestProjectId = projectId
    const requestBatchId = batchId
    if (!requestBatchId) { setError('패치 묶음 ID가 없어.'); return }
    const requestProjectPath = encodeURIComponent(requestProjectId)
    setBusy(true); setError('')
    try {
      const data = await api<{ status: string }>(`/api/projects/${requestProjectPath}/patch-batches/${encodeURIComponent(requestBatchId)}/approve`, { method: 'POST' })
      if (!isCurrentProject(requestProjectId)) return
      setBatchStatus(data.status)
      setResult(JSON.stringify(data, null, 2))
      await refreshBatchesSafely()
    } catch (err) {
      if (!isCurrentProject(requestProjectId)) return
      if (isAmbiguousMutationFailure(err)) await reconcileBatchAfterMutationFailure(requestProjectId, requestBatchId, 'Patch Batch 승인', err)
      else setError(err instanceof Error ? err.message : 'Patch Batch 승인에 실패했습니다.')
    } finally { if (isCurrentProject(requestProjectId)) setBusy(false) }
  }

  const rollbackBatch = async () => {
    const requestProjectId = projectId
    const requestBatchId = batchId
    if (!requestBatchId || batchStatus !== 'applied' || rollbackStatus === 'rolled_back') { setError('아직 롤백할 수 있는 Patch Batch가 아니야.'); return }
    if (!window.confirm('현재 파일이 적용 당시 Hash와 일치하는지 확인한 뒤 Batch 전체를 원본으로 복원해. 계속할까?')) return
    const requestProjectPath = encodeURIComponent(requestProjectId)
    setBusy(true); setError('')
    try {
      const data = await api<{ status: string; audit_recorded: boolean }>(`/api/projects/${requestProjectPath}/patch-batches/${encodeURIComponent(requestBatchId)}/rollback`, { method: 'POST' })
      if (!isCurrentProject(requestProjectId)) return
      setRollbackStatus(data.status)
      setResult(JSON.stringify(data, null, 2))
      await refreshBatchesSafely()
    } catch (err) {
      if (!isCurrentProject(requestProjectId)) return
      if (isAmbiguousMutationFailure(err)) await reconcileBatchAfterMutationFailure(requestProjectId, requestBatchId, 'Patch Batch 롤백', err)
      else setError(err instanceof Error ? err.message : 'Patch Batch 롤백에 실패했습니다.')
    } finally { if (isCurrentProject(requestProjectId)) setBusy(false) }
  }

  const applyBatch = async () => {
    const requestProjectId = projectId
    const requestBatchId = batchId
    if (!requestBatchId || batchStatus !== 'approved') { setError('승인된 Patch Batch만 적용할 수 있어.'); return }
    if (!window.confirm('승인된 Patch Batch가 Workspace 파일을 실제로 변경해. 적용할까?')) return
    const requestProjectPath = encodeURIComponent(requestProjectId)
    setBusy(true); setError('')
    try {
      const data = await api<{ status: string; file_count: number; audit_recorded: boolean }>(`/api/projects/${requestProjectPath}/patch-batches/${encodeURIComponent(requestBatchId)}/apply`, { method: 'POST' })
      if (!isCurrentProject(requestProjectId)) return
      setBatchStatus(data.status)
      setResult(JSON.stringify(data, null, 2))
      await refreshBatchesSafely()
    } catch (err) {
      if (!isCurrentProject(requestProjectId)) return
      if (isAmbiguousMutationFailure(err)) await reconcileBatchAfterMutationFailure(requestProjectId, requestBatchId, 'Patch Batch 적용', err)
      else setError(err instanceof Error ? err.message : 'Patch Batch 적용에 실패했습니다.')
    } finally { if (isCurrentProject(requestProjectId)) setBusy(false) }
  }

  return (
    <section className="project-engineering-panel">
      <div className="project-management-heading">엔지니어링 에이전트 · 코드 분석</div>
      {permissionGrantStatus === 'missing_token' && <div className="project-engineering-error" role="status">Intelligence Workspace의 Security에서 CRAI_CONTROL_TOKEN을 적용해야 프로젝트 권한을 조회할 수 있어. 쓰기 작업은 workspace.write Grant가 필요해.</div>}
      {permissionGrantStatus === 'error' && <div className="project-engineering-error" role="alert">프로젝트 Permission Grant를 조회하지 못했어. CRAI_CONTROL_TOKEN과 Backend 상태를 확인해 줘.</div>}
      {permissionGrantStatus === 'ready' && !hasWorkspaceReadGrant && <div className="project-engineering-error" role="status">활성 workspace.read Grant가 없어. Intelligence Workspace에서 프로젝트 범위 읽기 권한을 발급해야 Agent Run, Task, Trace 데이터를 조회할 수 있어.</div>}
      {permissionGrantStatus === 'ready' && !hasWorkspaceWriteGrant && <div className="project-engineering-error" role="status">활성 workspace.write Grant가 없어. Intelligence Workspace에서 프로젝트 범위 권한을 발급하면 쓰기 버튼이 활성화돼.</div>}
      {permissionGrantStatus === 'ready' && !hasProcessExecuteGrant && <div className="project-engineering-error" role="status">cargo check 버튼은 별도의 유효한 process.execute Grant가 있어야 활성화돼.</div>}
      <ProjectTracePanel projectId={projectId} onOpenAssetProject={onOpenAssetProject} canReconcileProducerEvents={hasWorkspaceReadGrant} canRebuildProjection={hasWorkspaceWriteGrant} />
      <section className="studio-workflow-card" aria-label="Game Studio workflow">
        <div className="studio-workflow-heading">
          <strong>STUDIO WORKFLOW</strong>
          <span>{studioBusy ? 'CHECKING' : 'PROJECT GUIDANCE'}</span>
        </div>
        {studioError && <p className="studio-workflow-error">{studioError}</p>}
        {studioNext && (
          <>
            <div className="studio-workflow-next">
              <div>
                <small>NEXT RECOMMENDED ACTION</small>
                <strong>{String((studioNext.next as Record<string, unknown> | undefined)?.action ?? 'review_project')}</strong>
                <p>{String((studioNext.next as Record<string, unknown> | undefined)?.reason ?? '')}</p>
                {Boolean(((studioNext.next as Record<string, unknown> | undefined)?.task as Record<string, unknown> | null)?.title) && (
                  <p><b>{String(((studioNext.next as Record<string, unknown>).task as Record<string, unknown>).title)}</b>
                    {' · '}{String(((studioNext.next as Record<string, unknown>).task as Record<string, unknown>).id)}
                  </p>
                )}
              </div>
              <span>{String((studioNext.next as Record<string, unknown> | undefined)?.stage ?? 'discover').toUpperCase()}</span>
            </div>
            <div className="studio-workflow-stats">
              <span>READY <b>{Number((studioNext.summary as Record<string, unknown> | undefined)?.ready_count ?? 0)}</b></span>
              <span>IN PROGRESS <b>{Number((studioNext.summary as Record<string, unknown> | undefined)?.in_progress_count ?? 0)}</b></span>
              <span>BLOCKED <b>{Number((studioNext.summary as Record<string, unknown> | undefined)?.blocked_count ?? 0)}</b></span>
              <span>NEEDS ATTENTION <b>{Number((studioNext.summary as Record<string, unknown> | undefined)?.attention_count ?? 0)}</b></span>
              <span>VERIFY <b>{Number((studioNext.summary as Record<string, unknown> | undefined)?.verification_count ?? 0)}</b></span>
              <span>FAILED <b>{Number((studioNext.summary as Record<string, unknown> | undefined)?.failed_count ?? 0)}</b></span>
              <span>UNKNOWN <b>{Number((studioNext.summary as Record<string, unknown> | undefined)?.unknown_status_count ?? 0)}</b></span>
              <span>COMPLETED <b>{Number((studioNext.summary as Record<string, unknown> | undefined)?.completed_count ?? 0)}</b></span>
            </div>
            {studioNext.latest_scan && (
              <p className="studio-workflow-scan">
                SCAN: {String((studioNext.latest_scan as Record<string, unknown>).coverage_status ?? 'unknown')}
                {' · '}{Number((studioNext.latest_scan as Record<string, unknown>).total_files ?? 0)} files
                {' · '}{Number((studioNext.latest_scan as Record<string, unknown>).scan_errors ?? 0)} errors
              </p>
            )}
            {Array.isArray(studioNext.attention_tasks) && studioNext.attention_tasks.length > 0 && (
              <div className="studio-workflow-task-list">
                {(studioNext.attention_tasks as Record<string, unknown>[]).slice(0, 5).map((task) => (
                  <div key={String(task.id)}><strong>{String(task.title)}</strong><small>{String(task.status)}</small></div>
                ))}
              </div>
            )}
            <details className="studio-workflow-details">
              <summary>Workflow stages and ready tasks</summary>
              <ol>
                {Array.isArray(studioNext.workflow_stages) && studioNext.workflow_stages.map((stage) => {
                  const item = stage as Record<string, unknown>
                  return <li key={String(item.id)}><strong>{String(item.label)}</strong><small>{String(item.id)}</small></li>
                })}
              </ol>
              {Boolean(studioNext.work_package) && (
                <div className="studio-workflow-task-list">
                  <div>
                    <strong>WORK PACKAGE</strong>
                    <small>{String((studioNext.work_package as Record<string, unknown>).intent ?? '')}</small>
                  </div>
                  {Array.isArray((studioNext.work_package as Record<string, unknown>).acceptance_criteria) &&
                    ((studioNext.work_package as Record<string, unknown>).acceptance_criteria as unknown[]).slice(0, 5).map((criterion, index) => (
                      <div key={index}><strong>ACCEPTANCE {index + 1}</strong><small>{String(criterion)}</small></div>
                    ))}
                </div>
              )}
              {Array.isArray(studioNext.execution_queue) && studioNext.execution_queue.length > 0 && (
                <div className="studio-workflow-task-list">
                  {(studioNext.execution_queue as Record<string, unknown>[]).slice(0, 8).map((task, index) => (
                    <div key={String(task.id)}>
                      <strong>{index + 1}. {String(task.title)}</strong>
                      <small>{String(task.status)} · priority {String(task.priority)} · unlocks {String(task.unblocks_count ?? 0)}</small>
                    </div>
                  ))}
                </div>
              )}
              {Boolean(studioNext.agent_task_dag) && typeof studioNext.agent_task_dag === 'object' && (
                <div className="studio-workflow-task-list">
                  <strong>Agent Task DAG · parallel execution</strong>
                  <small>Ready independent tasks start separate Agent Runs. When enabled, the persistent worker automatically dispatches later DAG waves after dependencies become verified. Patch Batch, Toolchain and Asset Jobs still require their existing approvals.</small>
                    <small>Scheduler: {schedulerStatus?.enabled === true ? 'Enabled' : 'Disabled'} · Active: {String(schedulerStatus?.active_dispatches ?? 0)} · Planned: {String(schedulerStatus?.planned_tasks ?? dagReadyTasks.length)}</small>
                    <button className="new-chat-button" onClick={() => void dispatchReadyTasks()} disabled={busy || !hasWorkspaceWriteGrant || !dagHasWork}>
                      {busy ? 'Agent 실행 중...' : 'Start / Continue DAG Scheduler'}
                    </button>
                    <button className="new-chat-button" onClick={() => void stopDagScheduler()} disabled={busy || !hasWorkspaceWriteGrant || schedulerStatus?.enabled !== true}>
                      Stop DAG Scheduler
                    </button>
                    {schedulerResult && (
                      <div>
                        <strong>Scheduler: {String(schedulerResult.scheduler ?? 'unknown')}</strong>
                        <small>Launched: {String(schedulerResult.launched_count ?? 0)} / Claimed: {String(schedulerResult.claimed_count ?? 0)}</small>
                        {Array.isArray(schedulerResult.claims) && (schedulerResult.claims as Record<string, unknown>[]).map((claim) => (
                          <small key={String(claim.dispatch_id)}>{String(claim.task_id)} · {String(claim.agent_role)} · {String(claim.dispatch_id)}</small>
                        ))}
                      </div>
                    )}
                  {Array.isArray((studioNext.agent_task_dag as Record<string, unknown>).topological_waves) &&
                    ((studioNext.agent_task_dag as Record<string, unknown>).topological_waves as unknown[][]).map((wave, index) => (
                      <div key={index}>
                        <strong>Wave {index + 1} · {wave.length} task(s)</strong>
                        <small>{wave.map((item) => {
                          const task = item as Record<string, unknown>
                          return `${String(task.task_id)} · ${String(task.agent_role)}`
                        }).join(' / ')}</small>
                      </div>
                    ))}
                  <small>Immediately runnable parallel candidates: {Array.isArray((studioNext.agent_task_dag as Record<string, unknown>).immediately_runnable_parallel_group) ? ((studioNext.agent_task_dag as Record<string, unknown>).immediately_runnable_parallel_group as unknown[]).length : 0}</small>
                  {(['invalid_task_ids', 'lifecycle_blocked_task_ids', 'cycle_or_cycle_dependent_task_ids'] as const).map((field) => {
                    const ids = (studioNext.agent_task_dag as Record<string, unknown>)[field]
                    return Array.isArray(ids) && ids.length > 0
                      ? <small key={field}>{field.replace(/_/g, ' ')}: {ids.map(String).join(', ')}</small>
                      : null
                  })}
                </div>
              )}
              {Array.isArray(studioNext.dependency_errors) && studioNext.dependency_errors.length > 0 && (
                <div className="studio-workflow-task-list">
                  {(studioNext.dependency_errors as Record<string, unknown>[]).slice(0, 5).map((issue) => (
                    <div key={String(issue.task_id)}>
                      <strong>Dependency metadata issue</strong>
                      <small>{String(issue.task_id)} · invalid JSON {issue.invalid_task_details ? 'yes' : 'no'} · missing {Array.isArray(issue.missing_dependencies) ? issue.missing_dependencies.length : 0} · duplicate {Array.isArray(issue.duplicate_dependencies) ? issue.duplicate_dependencies.length : 0}</small>
                    </div>
                  ))}
                </div>
              )}
            </details>
          </>
        )}
        {!studioNext && !studioBusy && !studioError && <p>Studio Workflow 데이터를 사용할 수 없습니다.</p>}
        <small className="studio-workflow-disclaimer">추천 전용 · 명령 실행이나 파일 변경은 하지 않습니다. CRAI Phase 0-18은 유지됩니다.</small>
      </section>
      <p className="project-engineering-help">Workspace 분석과 파일 읽기에는 workspace.read가 필요해. Patch 제안·승인·적용·롤백, Task 생성·상태 변경·예약, Agent Run 취소·재개 및 검증 첨부에는 workspace.write가 필요해. Plan 변경도 workspace.write 권한으로 보호돼. Agent가 요청한 Toolchain Job은 Asset Workspace에서 별도 승인해야 실행돼.</p>
      <details className="project-engineering-patch">
        <summary>Agent 실행 기록 · {agentRuns.length}</summary>
        <div className="project-engineering-batch-list">
          {agentRuns.map((run) => <button key={run.run_id} onClick={() => void inspectAgentRun(run.run_id)} disabled={!hasWorkspaceReadGrant}>
            <span>{run.request.slice(0, 120)}</span><b>{run.status}</b><small>{new Date(run.started_at_unix * 1000).toLocaleString()} · stage {run.execution_stage ?? 'unknown'} · round {run.execution_round ?? 0} / action {run.execution_action_index ?? 0} · rounds {run.round_count ?? 0} / checkpoints {run.checkpoint_count ?? 0} · {run.status === 'failed' && run.resume_available && !run.cancel_requested ? 'resume ready' : run.status === 'awaiting_approval' && run.resume_available ? 'waiting for approved job completion' : run.resume_available ? 'context saved' : 'resume unavailable'} · repair {agentRunRepairLabel(run)} · {run.run_id}</small>
          </button>)}
          {!agentRuns.length && <small>아직 저장된 Agent 실행 기록이 없습니다.</small>}
        </div>
        {selectedAgentRun && <>
          {selectedAgentRun.status === 'running' && selectedAgentRun.cancel_requested !== true &&
            <button onClick={() => void cancelAgentRun()} disabled={busy || !hasWorkspaceWriteGrant}>실행 중단 요청</button>}
          {(selectedAgentRun.status === 'failed' || selectedAgentRun.status === 'awaiting_approval') && selectedAgentRun.resume_available === true && selectedAgentRun.cancel_requested !== true &&
            <button onClick={() => void resumeAgentRun()} disabled={busy || !hasWorkspaceWriteGrant}>{selectedAgentRun.status === 'awaiting_approval' ? '승인된 Patch/Toolchain Job 이후 Agent Run 이어서 실행' : '중단된 Agent Run 이어서 실행'}</button>}
          <pre className="project-engineering-result">{JSON.stringify(selectedAgentRun, null, 2)}</pre>
        </>}
        <button onClick={() => void loadAgentRuns().then(setAgentRuns).catch((err) => setError(err instanceof Error ? err.message : 'Agent Run 목록을 불러오지 못했습니다.'))} disabled={busy || !hasWorkspaceReadGrant}>실행 기록 새로고침</button>
        <button onClick={() => void recoverStaleAgentRuns()} disabled={busy || !hasWorkspaceWriteGrant}>65분 이상 멈춘 Agent Run 복구</button>
        <small>명시적으로 복구를 요청해. 완료된 Checkpoint는 보존하고 미완료 Action은 자동 재실행하지 않아. workspace.write 권한이 필요해.</small>
        <div className="project-engineering-actions">
          <button onClick={() => void runCargoCheck()} disabled={busy || !hasProcessExecuteGrant}>허용된 cargo check 실행</button>
          <small>주의: cargo check는 Cargo build.rs와 proc-macro를 실행할 수 있어. 별도의 process.execute 권한이 필요하며 현재 허용 명령은 cargo check 하나야.</small>
          <button onClick={() => void attachCheckToRun()} disabled={busy || !hasWorkspaceWriteGrant || !selectedAgentRun || !checkResult?.check_id}>검증 결과를 선택한 Run에 연결</button>
        </div>
        {checkResult && <pre className="project-engineering-result">{JSON.stringify(checkResult, null, 2)}</pre>}
      </details>
      <details className="project-engineering-patch" open>
        <summary>프로젝트 작업 및 계획 · {tasks.length}</summary>
        <div className="project-engineering-task-create">
          <label>새 작업 제목<input value={taskTitle} onChange={(event) => setTaskTitle(event.target.value)} maxLength={200} /></label>
          <label>설명<textarea value={taskDescription} onChange={(event) => setTaskDescription(event.target.value)} rows={2} maxLength={4096} /></label>
          <label>담당 Agent<select value={taskAgentRole} onChange={(event) => setTaskAgentRole(event.target.value as typeof taskAgentRole)}><option value="Architect">Architect</option><option value="Developer">Developer</option><option value="Reviewer">Reviewer</option><option value="Tester">Tester</option></select></label>
          <button onClick={() => void createTask()} disabled={busy || !hasWorkspaceWriteGrant || !taskTitle.trim()}>작업 만들기</button>
        </div>
        <div className="project-engineering-task-create">
          <label>계획 목표<input value={planGoal} onChange={(event) => setPlanGoal(event.target.value)} maxLength={4096} /></label>
          <label>계획 단계 · 한 줄에 하나씩<textarea value={planSteps} onChange={(event) => setPlanSteps(event.target.value)} rows={4} /></label>
          <button onClick={() => void createPlan()} disabled={busy || !hasWorkspaceWriteGrant || !planGoal.trim() || !planSteps.trim()}>작업 계획 생성</button>
        </div>
        <div className="project-engineering-task-list">{tasks.map((task) => <article key={task.id}>
          <strong>{task.title}</strong><small>{task.status} · Agent {String(task.details?.agent_role ?? 'Developer')} · {task.id}</small>
          {typeof task.details?.description === 'string' && <p>{task.details.description}</p>}
          <div className="project-engineering-task-controls">
            <select value="" onChange={(event) => { if (event.target.value) void updateTask(task, event.target.value) }} disabled={busy || !hasWorkspaceWriteGrant}>
              <option value="">상태 변경</option>
              {(task.allowed_transitions || []).map((status) => <option key={status} value={status}>{status}</option>)}
            </select>
            <select value={Number(task.details?.priority || 3)} onChange={(event) => void scheduleTask(task, Number(event.target.value))} disabled={busy || !hasWorkspaceWriteGrant}>
              <option value={1}>우선순위 1 · 가장 높음</option><option value={2}>우선순위 2</option><option value={3}>우선순위 3</option><option value={4}>우선순위 4</option><option value={5}>우선순위 5 · 가장 낮음</option>
            </select>
            <button onClick={() => setSelectedTaskId(task.id)} className={selectedTaskId === task.id ? 'selected' : ''}>패치 묶음 연결</button>
          </div>
        </article>)}{!tasks.length && <small>등록된 작업이 없습니다.</small>}</div>
      </details>
      <div className="project-engineering-actions">
        <button onClick={() => void inspect('Project manifest', '/manifest')} disabled={busy || !hasWorkspaceReadGrant}>프로젝트 구성 정보</button>
        <button onClick={() => void inspect('Semantic analysis', '/semantic')} disabled={busy || !hasWorkspaceReadGrant}>의미 분석</button>
        <button onClick={() => void inspect('Symbol graph', '/symbol-graph')} disabled={busy || !hasWorkspaceReadGrant}>심볼 그래프</button>
        <button onClick={() => void inspect('Call graph', '/call-graph?depth=2&limit=500')} disabled={busy || !hasWorkspaceReadGrant}>호출 그래프</button>
        <button onClick={() => void inspect('의존성', '/dependencies')} disabled={busy || !hasWorkspaceReadGrant}>의존성</button>
      </div>
      <div className="project-engineering-impact">
        <input value={symbol} onChange={(event) => setSymbol(event.target.value)} placeholder="영향을 분석할 심볼 이름" />
        <button onClick={() => void inspectImpact()} disabled={busy || !hasWorkspaceReadGrant || !symbol.trim()}>영향 분석</button>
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
          <button onClick={() => void loadPatchFile()} disabled={busy || !hasWorkspaceReadGrant || !patchPath.trim()}>현재 파일 불러오기</button>
          <label>변경할 전체 파일 내용<textarea value={proposedContent} onChange={(event) => setProposedContent(event.target.value)} rows={12} spellCheck={false} /></label>
          <button onClick={() => void createSingleFileBatch()} disabled={busy || !hasWorkspaceWriteGrant || !patchPath.trim() || !patchFileLoaded}>단일 파일 변경안 만들기</button>
        </div>
        <label>고급 설정 · 다중 파일 JSON<textarea value={filesJson} onChange={(event) => setFilesJson(event.target.value)} rows={10} spellCheck={false} /></label>
        <div className="project-engineering-actions">
          <button onClick={() => void createBatch()} disabled={busy || !hasWorkspaceWriteGrant}>변경안 만들기</button>
          <button onClick={() => void loadBatch()} disabled={busy || !hasWorkspaceReadGrant || !batchId}>상태 새로고침</button>
          <button onClick={() => void approveBatch()} disabled={busy || !hasWorkspaceWriteGrant || !batchId || batchStatus !== 'proposed'}>승인</button>
          <button className="project-engineering-apply" onClick={() => void applyBatch()} disabled={busy || !hasWorkspaceWriteGrant || !batchId || batchStatus !== 'approved'}>변경 적용</button>
          <button onClick={() => void rollbackBatch()} disabled={busy || !hasWorkspaceWriteGrant || !batchId || batchStatus !== 'applied' || rollbackStatus === 'rolled_back'}>변경 되돌리기</button>
        </div>
        {batchId && <div className="project-engineering-batch-state"><span>Batch</span><code>{batchId}</code><strong>{batchStatus || 'unknown'}</strong></div>}
      </details>
      {error && <div className="project-engineering-error">{error}</div>}
      {result && <pre className="project-engineering-result">{result}</pre>}
    </section>
  )
}
