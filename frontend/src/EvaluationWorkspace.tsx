import { useCallback, useEffect, useState } from 'react'

type DatasetSummary = { file_name: string; version: string; case_count: number }
type ReportSummary = {
  file_name: string
  run_id: string
  dataset_version: string
  retrieval_mode: string
  created_at_unix: number
  metrics: { recall_at_k: number; precision_at_k: number; mean_reciprocal_rank: number; ndcg_at_k: number }
}
type DatasetCase = { id: string; question: string; expected_sources: string[] }

const API = '/api'

export default function EvaluationWorkspace() {
  const [datasets, setDatasets] = useState<DatasetSummary[]>([])
  const [reports, setReports] = useState<ReportSummary[]>([])
  const [fileName, setFileName] = useState('golden-engineering-v1.json')
  const [version, setVersion] = useState('1.0.0')
  const [casesText, setCasesText] = useState('[\n  {\n    "id": "kerberos-ticket",\n    "question": "Kerberos ticket authentication",\n    "expected_sources": ["Windows/ActiveDirectory/kerberos.md"]\n  }\n]')
  const [topK, setTopK] = useState(5)
  const [mode, setMode] = useState('planned_hybrid')
  const [baseline, setBaseline] = useState('')
  const [candidate, setCandidate] = useState('')
  const [notice, setNotice] = useState('')
  const [busy, setBusy] = useState(false)

  const load = useCallback(async () => {
    const [datasetResponse, reportResponse] = await Promise.all([
      fetch(`${API}/evaluation/datasets`, { cache: 'no-store' }),
      fetch(`${API}/evaluation/reports`, { cache: 'no-store' }),
    ])
    const datasetData = await datasetResponse.json()
    const reportData = await reportResponse.json()
    if (!datasetResponse.ok) throw new Error(datasetData.details || datasetData.error || 'Dataset 목록 조회 실패')
    if (!reportResponse.ok) throw new Error(reportData.details || reportData.error || 'Report 목록 조회 실패')
    return {
      datasets: Array.isArray(datasetData.datasets) ? datasetData.datasets as DatasetSummary[] : [],
      reports: Array.isArray(reportData.reports) ? reportData.reports as ReportSummary[] : [],
    }
  }, [])

  useEffect(() => {
    let cancelled = false
    void load()
      .then(({ datasets: nextDatasets, reports: nextReports }) => {
        if (cancelled) return
        setDatasets(nextDatasets)
        setReports(nextReports)
      })
      .catch((error) => {
        if (!cancelled) setNotice(error instanceof Error ? error.message : 'Evaluation 데이터를 불러오지 못했습니다.')
      })
    return () => { cancelled = true }
  }, [load])

  const run = async (action: () => Promise<void>) => {
    if (busy) return
    setBusy(true)
    setNotice('')
    try {
      await action()
      const refreshed = await load()
      setDatasets(refreshed.datasets)
      setReports(refreshed.reports)
    }
    catch (error) { setNotice(error instanceof Error ? error.message : 'Evaluation 작업 실패') }
    finally { setBusy(false) }
  }

  const createDataset = () => run(async () => {
    let cases: DatasetCase[]
    try { cases = JSON.parse(casesText) as DatasetCase[] }
    catch { throw new Error('Cases JSON 형식이 올바르지 않습니다.') }
    const response = await fetch(`${API}/evaluation/datasets`, {
      method: 'POST', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ file_name: fileName, dataset: { version, cases } }),
    })
    const data = await response.json()
    if (!response.ok) throw new Error(data.details || data.error || 'Dataset 생성 실패')
    setNotice(`Golden Dataset 생성 완료 · ${data.case_count} cases · SHA-256 ${data.fingerprint}`)
  })

  const runEvaluation = (datasetFile: string) => run(async () => {
    const response = await fetch(`${API}/evaluation/run`, {
      method: 'POST', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ dataset_file: datasetFile, top_k: topK, retrieval_mode: mode }),
    })
    const data = await response.json()
    if (!response.ok) throw new Error(data.details || data.error || 'Evaluation 실행 실패')
    setNotice(`평가 완료 · Recall@${topK}: ${Number(data.report?.metrics?.recall_at_k ?? 0).toFixed(3)} · MRR: ${Number(data.report?.metrics?.mean_reciprocal_rank ?? 0).toFixed(3)}`)
  })

  const compare = () => run(async () => {
    if (!baseline || !candidate) throw new Error('Baseline과 Candidate Report를 선택해 주세요.')
    const response = await fetch(`${API}/evaluation/compare`, {
      method: 'POST', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ baseline_file: baseline, candidate_file: candidate }),
    })
    const data = await response.json()
    if (!response.ok) throw new Error(data.details || data.error || 'Report 비교 실패')
    setNotice(JSON.stringify(data, null, 2))
  })

  return (
    <section className="workspace-page evaluation-page">
      <div className="workspace-page-heading">
        <div><span className="welcome-eyebrow">RETRIEVAL QUALITY · REGRESSION</span><h1>Evaluation Harness</h1><p>Golden Dataset을 관리하고 검색 모드별 품질과 회귀를 비교해.</p></div>
        <button className="secondary-button" onClick={() => void run(async () => { const refreshed = await load(); setDatasets(refreshed.datasets); setReports(refreshed.reports); setNotice('Evaluation 목록을 새로고침했습니다.') })} disabled={busy}>Refresh</button>
      </div>
      {notice && <pre className="knowledge-notice" role="status">{notice}</pre>}
      <div className="knowledge-grid">
        <section className="evaluation-panel evaluation-dataset-panel">
          <h2>Golden Dataset</h2>
          <div className="evaluation-fields">
            <label className="evaluation-field"><span>File name</span><input value={fileName} onChange={(event) => setFileName(event.target.value)} /></label>
            <label className="evaluation-field"><span>Version</span><input value={version} onChange={(event) => setVersion(event.target.value)} /></label>
            <label className="evaluation-field evaluation-json-field"><span>Cases JSON</span><textarea rows={12} value={casesText} onChange={(event) => setCasesText(event.target.value)} spellCheck={false} /></label>
          </div>
          <button className="new-chat-button evaluation-create-button" onClick={() => void createDataset()} disabled={busy || !fileName.trim() || !version.trim()}>Create immutable dataset</button>
          <h3>Datasets · {datasets.length}</h3>
          {datasets.map((dataset) => <article className="knowledge-result" key={dataset.file_name}>
            <strong>{dataset.file_name}</strong><span>v{dataset.version} · {dataset.case_count} cases</span>
            <div className="project-card-actions"><button onClick={() => runEvaluation(dataset.file_name)} disabled={busy}>Run evaluation</button></div>
          </article>)}
          {datasets.length === 0 && <p>No datasets found.</p>}
        </section>
        <section className="evaluation-panel evaluation-runs-panel">
          <h2>Evaluation Runs</h2>
          <label>Retrieval mode<select value={mode} onChange={(event) => setMode(event.target.value)}><option value="bm25">BM25-only</option><option value="vector_only">Vector-only</option><option value="hybrid">Hybrid</option><option value="planned_hybrid">Planned Hybrid</option></select></label>
          <label>Top K<input type="number" min={1} max={100} value={topK} onChange={(event) => setTopK(Math.max(1, Math.min(100, Number(event.target.value) || 1)))} /></label>
          <h3>Reports · {reports.length}</h3>
          {reports.map((report) => <article className="knowledge-result" key={report.file_name}>
            <strong>{report.file_name}</strong><span>{report.dataset_version} · {report.retrieval_mode} · {new Date(report.created_at_unix * 1000).toLocaleString()}</span>
            <div className="project-diff-stats"><span>Recall {report.metrics.recall_at_k.toFixed(3)}</span><span>Precision {report.metrics.precision_at_k.toFixed(3)}</span><span>MRR {report.metrics.mean_reciprocal_rank.toFixed(3)}</span><span>nDCG {report.metrics.ndcg_at_k.toFixed(3)}</span></div>
          </article>)}
          <h3>Compare reports</h3>
          <label>Baseline<select value={baseline} onChange={(event) => setBaseline(event.target.value)}><option value="">Select baseline</option>{reports.map((report) => <option key={report.file_name} value={report.file_name}>{report.file_name}</option>)}</select></label>
          <label>Candidate<select value={candidate} onChange={(event) => setCandidate(event.target.value)}><option value="">Select candidate</option>{reports.map((report) => <option key={report.file_name} value={report.file_name}>{report.file_name}</option>)}</select></label>
          <button className="secondary-button" onClick={() => void compare()} disabled={busy || !baseline || !candidate || baseline === candidate}>Compare & detect regression</button>
        </section>
      </div>
    </section>
  )
}
