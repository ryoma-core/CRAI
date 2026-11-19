import { useCallback, useEffect, useState } from 'react'
import './ProjectEngineeringPanel.css'

async function api<T>(url: string, init?: RequestInit): Promise<T> {
  const response = await fetch(url, {
    ...init,
    headers: { ...(init?.body ? { 'Content-Type': 'application/json' } : {}), ...init?.headers },
  })
  const data = await response.json().catch(() => null)
  if (!response.ok) throw new Error(data?.error || data?.details || 'HTTP ' + response.status)
  return data as T
}

type BatchSummary = { batch_id: string; title: string; status: string; file_count: number; total_bytes: number; created_at: string }

const sampleFiles = JSON.stringify([
  { path: 'src/example.rs', proposed_content: '// Replace this with the complete proposed file content\n' },
], null, 2)

export default function ProjectEngineeringPanel({ projectId }: { projectId: string }) {
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const [result, setResult] = useState('')
  const [symbol, setSymbol] = useState('')
  const [batchTitle, setBatchTitle] = useState('Engineering Agent patch batch')
  const [filesJson, setFilesJson] = useState(sampleFiles)
  const [batchId, setBatchId] = useState('')
  const [batchStatus, setBatchStatus] = useState('')
  const [batches, setBatches] = useState<BatchSummary[]>([])

  const loadBatches = useCallback(async () => {
    try {
      const data = await api<{ batches: BatchSummary[] }>('/api/projects/' + projectId + '/patch-batches')
      setBatches(data.batches || [])
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Patch Batch list failed')
    }
  }, [projectId])

  useEffect(() => { void loadBatches() }, [loadBatches])

  const inspect = async (name: string, path: string) => {
    setBusy(true); setError('')
    try {
      const data = await api<unknown>('/api/projects/' + projectId + path)
      setResult(JSON.stringify({ operation: name, data }, null, 2))
    } catch (err) {
      setError(err instanceof Error ? err.message : name + ' failed')
    } finally { setBusy(false) }
  }

  const inspectImpact = async () => {
    if (!symbol.trim()) { setError('분석할 Symbol 이름을 입력해 줘.'); return }
    await inspect('Change impact: ' + symbol, '/impact?symbol=' + encodeURIComponent(symbol.trim()))
  }

  const createBatch = async () => {
    setBusy(true); setError('')
    try {
      const files = JSON.parse(filesJson)
      if (!Array.isArray(files)) throw new Error('Files must be a JSON array')
      const data = await api<{ batch_id: string; status: string; file_count: number }>('/api/projects/' + projectId + '/patch-batches', {
        method: 'POST', body: JSON.stringify({ title: batchTitle, files }),
      })
      setBatchId(data.batch_id)
      setBatchStatus(data.status)
      setResult(JSON.stringify(data, null, 2))
      await loadBatches()
    } catch (err) { setError(err instanceof Error ? err.message : 'Patch Batch creation failed') }
    finally { setBusy(false) }
  }

  const loadBatch = async () => {
    if (!batchId) { setError('먼저 Patch Batch를 생성해 줘.'); return }
    setBusy(true); setError('')
    try {
      const data = await api<{ status?: string }>('/api/projects/' + projectId + '/patch-batches/' + batchId)
      setBatchStatus(data.status || 'unknown')
      setResult(JSON.stringify(data, null, 2))
    } catch (err) { setError(err instanceof Error ? err.message : 'Batch load failed') }
    finally { setBusy(false) }
  }

  const approveBatch = async () => {
    if (!batchId) { setError('Patch Batch ID가 없어.'); return }
    setBusy(true); setError('')
    try {
      const data = await api<{ status: string }>('/api/projects/' + projectId + '/patch-batches/' + batchId + '/approve', { method: 'POST' })
      setBatchStatus(data.status)
      setResult(JSON.stringify(data, null, 2))
      await loadBatches()
    } catch (err) { setError(err instanceof Error ? err.message : 'Batch approval failed') }
    finally { setBusy(false) }
  }

  const applyBatch = async () => {
    if (!batchId || batchStatus !== 'approved') { setError('승인된 Patch Batch만 적용할 수 있어.'); return }
    if (!window.confirm('승인된 Patch Batch가 Workspace 파일을 실제로 변경해. 적용할까?')) return
    setBusy(true); setError('')
    try {
      const data = await api<unknown>('/api/projects/' + projectId + '/patch-batches/' + batchId + '/apply', { method: 'POST' })
      setBatchStatus('applied')
      setResult(JSON.stringify(data, null, 2))
      await loadBatches()
    } catch (err) { setError(err instanceof Error ? err.message : 'Batch apply failed') }
    finally { setBusy(false) }
  }

  return (
    <section className="project-engineering-panel">
      <div className="project-management-heading">ENGINEERING AGENT · CODE INTELLIGENCE</div>
      <p className="project-engineering-help">Workspace 분석 결과를 확인하고, 다중 파일 Patch를 제안·검토·승인·적용해. 분석과 Patch 제안에는 workspace.read, 실제 적용에는 workspace.write 권한이 필요해.</p>
      <div className="project-engineering-actions">
        <button onClick={() => void inspect('Project manifest', '/manifest')} disabled={busy}>Manifest</button>
        <button onClick={() => void inspect('Semantic analysis', '/semantic')} disabled={busy}>Semantic Analysis</button>
        <button onClick={() => void inspect('Symbol graph', '/symbol-graph')} disabled={busy}>Symbol Graph</button>
        <button onClick={() => void inspect('Call graph', '/call-graph?depth=2&limit=500')} disabled={busy}>Call Graph</button>
        <button onClick={() => void inspect('Dependencies', '/dependencies')} disabled={busy}>Dependencies</button>
      </div>
      <div className="project-engineering-impact">
        <input value={symbol} onChange={(event) => setSymbol(event.target.value)} placeholder="Symbol name for change impact" />
        <button onClick={() => void inspectImpact()} disabled={busy || !symbol.trim()}>Analyze Impact</button>
      </div>
      <div className="project-engineering-batch-list">
        <strong>Recent Patch Batches · {batches.length}</strong>
        {batches.map((batch) => <button key={batch.batch_id} onClick={() => { setBatchId(batch.batch_id); setBatchStatus(batch.status); setResult('') }}>
          <span>{batch.title}</span><b>{batch.status}</b><small>{batch.file_count} files · {new Date(batch.created_at).toLocaleString()}</small>
        </button>)}
        {!batches.length && <small>No Patch Batch has been created.</small>}
      </div>
      <details className="project-engineering-patch">
        <summary>Multi-file Patch Batch</summary>
        <p>각 항목에는 project-relative path와 변경 후 전체 파일 내용을 넣어 줘. 최대 20개 파일, 전체 5 MiB 제한이 적용돼.</p>
        <label>Batch title<input value={batchTitle} onChange={(event) => setBatchTitle(event.target.value)} maxLength={160} /></label>
        <label>Files JSON<textarea value={filesJson} onChange={(event) => setFilesJson(event.target.value)} rows={10} spellCheck={false} /></label>
        <div className="project-engineering-actions">
          <button onClick={() => void createBatch()} disabled={busy}>Create Proposal</button>
          <button onClick={() => void loadBatch()} disabled={busy || !batchId}>Refresh Batch</button>
          <button onClick={() => void approveBatch()} disabled={busy || !batchId || batchStatus !== 'proposed'}>Approve</button>
          <button className="project-engineering-apply" onClick={() => void applyBatch()} disabled={busy || !batchId || batchStatus !== 'approved'}>Apply Changes</button>
        </div>
        {batchId && <div className="project-engineering-batch-state"><span>Batch</span><code>{batchId}</code><strong>{batchStatus || 'unknown'}</strong></div>}
      </details>
      {error && <div className="project-engineering-error">{error}</div>}
      {result && <pre className="project-engineering-result">{result}</pre>}
    </section>
  )
}
