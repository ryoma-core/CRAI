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
  const [fileName, setFileName] = useState('engineering-relevance-v1.json')
  const [version, setVersion] = useState('1.0.0')
  const [casesText, setCasesText] = useState('[\n  {\n    "id": "kerberos-ticket",\n    "question": "Kerberos ticket authentication",\n    "expected_sources": ["Windows/ActiveDirectory/kerberos.md"]\n  }\n]')
  const [topK, setTopK] = useState(5)
  const [mode, setMode] = useState('planned_hybrid')
  const [baseline, setBaseline] = useState('')
  const [candidate, setCandidate] = useState('')
  const [notice, setNotice] = useState('')
  const [busy, setBusy] = useState(false)
  const [annStatus, setAnnStatus] = useState<Record<string, unknown> | null>(null)
  const [annDatasetId, setAnnDatasetId] = useState('')
  const [annReport, setAnnReport] = useState<Record<string, unknown> | null>(null)
  const [annQueryId, setAnnQueryId] = useState('')
  const [annQueryIds, setAnnQueryIds] = useState<string[]>([])
  const [annRelevantIds, setAnnRelevantIds] = useState('')
  const [annRationale, setAnnRationale] = useState('')
  const [arbitrationReport, setArbitrationReport] = useState<{
    total: number; passed: number; failed: number; accuracy: number;
    results: { case: string; expected_pass: boolean; passed: boolean; actual: boolean; detail: unknown }[]
  } | null>(null)
  const [arbitrationHistory, setArbitrationHistory] = useState<{
    rows_examined: number
    history_limit: number
    history_truncated: boolean
    arbitration_samples: number
    status_counts: { validated: number; invalid: number; missing: number }
    verdict_counts: { total: number; accepted: number; rejected: number; deferred: number; invalid: number }
    evidence: { evaluated: number; grounded: number; grounding_rate: number }
    rates: { deferral_rate: number; decision_coverage_rate: number; invalid_verdict_rate: number }
    interpretation: string
  } | null>(null)
  const [arbitrationProjectId, setArbitrationProjectId] = useState('')
  const [arbitrationRunId, setArbitrationRunId] = useState('')
  const [arbitrationFindingId, setArbitrationFindingId] = useState('')
  const [arbitrationExpected, setArbitrationExpected] = useState('accept')
  const [arbitrationLabeler, setArbitrationLabeler] = useState('')
  const [arbitrationRationale, setArbitrationRationale] = useState('')
  const [arbitrationEvidenceRefs, setArbitrationEvidenceRefs] = useState('')
  const [arbitrationQuality, setArbitrationQuality] = useState<{
    label_count: number; agreement_count: number; disagreement_count: number;
    agreement_rate: number; calibrated_model_quality: boolean; interpretation: string
  } | null>(null)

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

  const loadAnnStatus = useCallback(async () => {
    const response = await fetch(`${API}/evaluation/ann/status`, { cache: 'no-store' })
    const data = await response.json()
    if (!response.ok) throw new Error(data.error || 'ANN 상태 조회 실패')
    return data as Record<string, unknown>
  }, [])

  useEffect(() => {
    let cancelled = false
    void loadAnnStatus()
      .then((data) => {
        if (!cancelled) setAnnStatus(data)
      })
      .catch(() => undefined)
    return () => { cancelled = true }
  }, [loadAnnStatus])

  const runAnnAction = (action: () => Promise<void>) => run(async () => {
    await action()
    setAnnStatus(await loadAnnStatus())
  })

  const bootstrapAnn = () => runAnnAction(async () => {
    const response = await fetch(`${API}/evaluation/ann/bootstrap-query-set`, { method: 'POST' })
    const data = await response.json()
    if (!response.ok) throw new Error(data.error || 'ANN Query Set 생성 실패')
    setAnnDatasetId(String(data.dataset_id || ''))
    setAnnQueryIds(Array.isArray(data.query_ids) ? data.query_ids as string[] : [])
    setNotice(`40개 synthetic query 생성 완료 · ${String(data.dataset_id)} · 아직 relevance label은 없습니다.`)
  })

  const buildAnn = () => runAnnAction(async () => {
    const response = await fetch(`${API}/evaluation/ann/build`, { method: 'POST' })
    const data = await response.json()
    if (!response.ok) throw new Error(data.error || 'HNSW Artifact 생성 실패')
    setNotice(`HNSW Artifact 생성 완료 · ${JSON.stringify(data.artifact)}`)
  })

  const labelAnnQuery = () => runAnnAction(async () => {
    if (!annDatasetId.trim() || !annQueryId.trim() || !annRationale.trim()) throw new Error('Dataset ID, Query ID, rationale를 입력해 주세요.')
    const relevant_chunk_ids = annRelevantIds.split(/\r?\n/).map(value => value.trim()).filter(Boolean)
    if (relevant_chunk_ids.length === 0) throw new Error('관련 Chunk ID를 한 줄에 하나씩 입력해 주세요.')
    const response = await fetch(`${API}/evaluation/ann/labels`, {
      method: 'POST', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ dataset_id: annDatasetId.trim(), query_id: annQueryId.trim(), relevant_chunk_ids, rationale: annRationale.trim() }),
    })
    const data = await response.json()
    if (!response.ok) throw new Error(data.error || 'Relevance label 저장 실패')
    setAnnDatasetId(String(data.dataset_id))
    setAnnQueryIds(Array.isArray(data.query_ids) ? data.query_ids as string[] : annQueryIds)
    setAnnQueryId('')
    setAnnRelevantIds('')
    setAnnRationale('')
    setNotice(`Human-reviewed Query Set 새 버전 생성 · ${String(data.dataset_id)}`)
  })

  const runAnn = () => runAnnAction(async () => {
    if (!annDatasetId.trim()) throw new Error('Query Set ID를 입력해 주세요.')
    const response = await fetch(`${API}/evaluation/ann/run`, {
      method: 'POST', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ dataset_id: annDatasetId.trim() }),
    })
    const data = await response.json()
    if (!response.ok) throw new Error(data.error || 'ANN benchmark 실행 실패')
    setAnnReport(data.report as Record<string, unknown>)
    setNotice(`ANN benchmark 완료 · neighbor Recall@K ${Number((data.report as Record<string, unknown>)?.neighbor_recall_at_k ?? 0).toFixed(3)}`)
  })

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

  const runArbitrationBenchmark = () => run(async () => {
    const headers = new Headers({ Accept: 'application/json' })
    const token = window.sessionStorage.getItem('crai-control-token') || ''
    if (token) headers.set('x-crai-control-token', token)
    const response = await fetch(`${API}/evaluation/agent-arbitration`, { headers, cache: 'no-store' })
    const data = await response.json()
    if (!response.ok) throw new Error(data.error || 'Multi-Agent arbitration benchmark failed')
    setArbitrationReport(data)
    setNotice(`Arbitration fixture benchmark · ${Number(data.passed)}/${Number(data.total)} passed`)
  })

  const loadArbitrationHistory = () => run(async () => {
    const headers = new Headers({ Accept: 'application/json' })
    const token = window.sessionStorage.getItem('crai-control-token') || ''
    if (token) headers.set('x-crai-control-token', token)
    const response = await fetch(`${API}/evaluation/agent-arbitration/history`, { headers, cache: 'no-store' })
    const data = await response.json()
    if (!response.ok) throw new Error(data.error || 'Multi-Agent arbitration history failed')
    setArbitrationHistory(data)
    setNotice(`Persisted arbitration history · ${Number(data.arbitration_samples)} samples · grounding ${(Number(data.evidence?.grounding_rate ?? 0) * 100).toFixed(1)}%`)
  })

  const submitArbitrationLabel = () => run(async () => {
    const token = window.sessionStorage.getItem('crai-control-token') || ''
    const headers = new Headers({ 'Content-Type': 'application/json', Accept: 'application/json' })
    if (token) headers.set('x-crai-control-token', token)
    const evidence_refs = arbitrationEvidenceRefs.split(/\r?\n/).map(value => value.trim()).filter(Boolean)
    const response = await fetch(`${API}/evaluation/agent-arbitration/labels`, {
      method: 'POST',
      headers,
      body: JSON.stringify({
        project_id: arbitrationProjectId.trim(),
        run_id: arbitrationRunId.trim(),
        finding_id: arbitrationFindingId.trim(),
        expected_decision: arbitrationExpected,
        labeler_id: arbitrationLabeler.trim(),
        rationale: arbitrationRationale.trim(),
        evidence_refs,
      }),
    })
    const data = await response.json()
    if (!response.ok) throw new Error(data.error || 'Arbitration human label 저장 실패')
    setNotice(`Human adjudication 저장 · expected ${data.expected_decision} / actual ${data.actual_decision} · ${data.agreement ? 'agreement' : 'disagreement'}`)
    setArbitrationFindingId('')
    setArbitrationRationale('')
    setArbitrationEvidenceRefs('')
  })

  const loadArbitrationQuality = () => run(async () => {
    if (!arbitrationProjectId.trim()) throw new Error('Project ID를 입력해 주세요.')
    const headers = new Headers({ Accept: 'application/json' })
    const token = window.sessionStorage.getItem('crai-control-token') || ''
    if (token) headers.set('x-crai-control-token', token)
    const response = await fetch(`${API}/evaluation/agent-arbitration/quality?project_id=${encodeURIComponent(arbitrationProjectId.trim())}`, {
      headers,
      cache: 'no-store',
    })
    const data = await response.json()
    if (!response.ok) throw new Error(data.error || 'Arbitration human-label quality 조회 실패')
    setArbitrationQuality(data)
    setNotice(`Human-labelled arbitration · ${Number(data.label_count)} labels · agreement ${(Number(data.agreement_rate) * 100).toFixed(1)}%`)
  })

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
    setNotice(`Relevance Dataset 저장 완료 · ${data.case_count} cases · SHA-256 ${data.fingerprint}`)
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
        <div><span className="welcome-eyebrow">RETRIEVAL QUALITY · REGRESSION</span><h1>Evaluation Harness</h1><p>선택적으로 제공한 Relevance Dataset으로 검색 품질과 회귀를 비교해.</p></div>
        <button className="secondary-button" onClick={() => void run(async () => { const refreshed = await load(); setDatasets(refreshed.datasets); setReports(refreshed.reports); setNotice('Evaluation 목록을 새로고침했습니다.') })} disabled={busy}>Refresh</button>
      </div>
      {notice && <pre className="knowledge-notice" role="status">{notice}</pre>}
      <section className="evaluation-panel" style={{ marginBottom: 18 }}>
        <h2>Multi-Agent Arbitration · Safety Benchmark</h2>
        <p>Reviewer/Tester evidence coverage, fabricated citation rejection, missing/deferred verdict gating, duplicate finding rejection, and conflict resolution을 결정론적 fixture로 검증합니다. 배포된 모델의 독립성이나 실제 Agent 판단 품질을 측정하는 벤치마크는 아닙니다.</p>
        <div className="project-card-actions">
          <button disabled={busy} onClick={() => void runArbitrationBenchmark()}>Run 7-case arbitration benchmark</button>
          <button className="secondary-button" disabled={busy} onClick={() => void loadArbitrationHistory()}>Load persisted history</button>
          {arbitrationReport && <span>{arbitrationReport.passed}/{arbitrationReport.total} passed · {(arbitrationReport.accuracy * 100).toFixed(1)}%</span>}
        </div>
        {arbitrationHistory && <div className="project-diff-stats">
          <span>Samples: {arbitrationHistory.arbitration_samples} / {arbitrationHistory.rows_examined} rows</span>
          {arbitrationHistory.history_truncated && <span>Showing newest {arbitrationHistory.history_limit} rows only</span>}
          <span>Grounding: {(arbitrationHistory.evidence.grounding_rate * 100).toFixed(1)}% ({arbitrationHistory.evidence.grounded}/{arbitrationHistory.evidence.evaluated})</span>
          <span>Deferral: {(arbitrationHistory.rates.deferral_rate * 100).toFixed(1)}%</span>
          <span>Invalid verdicts: {arbitrationHistory.verdict_counts.invalid}</span>
          <span>Validated / Invalid: {arbitrationHistory.status_counts.validated} / {arbitrationHistory.status_counts.invalid}</span>
          <span>Decision coverage: {(arbitrationHistory.rates.decision_coverage_rate * 100).toFixed(1)}%</span>
        </div>}
        {arbitrationHistory && <p>{arbitrationHistory.interpretation}</p>}
        {arbitrationReport && <div className="intelligence-record-list">
          {arbitrationReport.results.map((result) => <article key={result.case}>
            <strong>{result.case} · {result.passed ? 'PASS' : 'FAIL'}</strong>
            <span>Expected {String(result.expected_pass)} · Actual {String(result.actual)}</span>
          </article>)}
        </div>}
        <h3>실제 Agent 결과 Human Adjudication</h3>
        <p>완료된 Developer arbitration 결과에서 Finding을 선택해 검토자가 정답 결정을 기록합니다. Reviewer handle은 호출자가 입력한 값이며 신원 인증을 의미하지 않습니다. 라벨은 변경 이력으로 보존되고 Cross-System Ledger에도 기록됩니다.</p>
        <div className="evaluation-fields">
          <label className="evaluation-field"><span>Project ID</span><input value={arbitrationProjectId} onChange={event => setArbitrationProjectId(event.target.value)} /></label>
          <label className="evaluation-field"><span>Agent Run ID</span><input value={arbitrationRunId} onChange={event => setArbitrationRunId(event.target.value)} /></label>
          <label className="evaluation-field"><span>Finding ID</span><input value={arbitrationFindingId} onChange={event => setArbitrationFindingId(event.target.value)} /></label>
          <label className="evaluation-field"><span>Expected decision</span><select value={arbitrationExpected} onChange={event => setArbitrationExpected(event.target.value)}><option value="accept">accept</option><option value="reject">reject</option><option value="defer">defer</option></select></label>
          <label className="evaluation-field"><span>Reviewer handle (self-declared)</span><input value={arbitrationLabeler} onChange={event => setArbitrationLabeler(event.target.value)} placeholder="reviewer handle" /></label>
          <label className="evaluation-field"><span>Review rationale</span><textarea rows={2} value={arbitrationRationale} onChange={event => setArbitrationRationale(event.target.value)} /></label>
          <label className="evaluation-field"><span>Evidence references · one per line</span><textarea rows={2} value={arbitrationEvidenceRefs} onChange={event => setArbitrationEvidenceRefs(event.target.value)} /></label>
        </div>
        <div className="project-card-actions">
          <button disabled={busy || !arbitrationProjectId.trim() || !arbitrationRunId.trim() || !arbitrationFindingId.trim() || !arbitrationLabeler.trim() || !arbitrationRationale.trim()} onClick={() => void submitArbitrationLabel()}>Save human adjudication</button>
          <button className="secondary-button" disabled={busy || !arbitrationProjectId.trim()} onClick={() => void loadArbitrationQuality()}>Load human agreement</button>
        </div>
        {arbitrationQuality && <div className="project-diff-stats">
          <span>Labels: {arbitrationQuality.label_count}</span>
          <span>Agreement: {(arbitrationQuality.agreement_rate * 100).toFixed(1)}% ({arbitrationQuality.agreement_count}/{arbitrationQuality.label_count})</span>
          <span>Disagreements: {arbitrationQuality.disagreement_count}</span>
          <span>Calibrated score: no</span>
        </div>}
        {arbitrationQuality && <p>{arbitrationQuality.interpretation}</p>}
      </section>
      <section className="evaluation-panel" style={{ marginBottom: 18 }}>
        <h2>ANN / HNSW · Opt-in Benchmark</h2>
        <p>Exact/Hybrid 기본 검색 경로는 유지합니다. 이 영역은 별도 HNSW Artifact를 만들고 동일 Query Embedding으로 Exact와 ANN을 비교합니다. HNSW 빌드는 현재 전체 embedding vector를 메모리에 적재하므로 대용량 Generation에서는 메모리 여유를 확인한 뒤 실행하세요. 원본 JSONL은 읽기 전용입니다.</p>
        <div className="project-diff-stats">
          <span>Generation: {String(annStatus?.generation_id ?? 'unavailable')}</span>
          <span>Chunks: {annStatus?.chunk_source_bytes ? `${(Number(annStatus.chunk_source_bytes) / 1024 / 1024).toFixed(1)} MiB` : '-'}</span>
          <span>Embeddings: {annStatus?.embedding_source_bytes ? `${(Number(annStatus.embedding_source_bytes) / 1024 / 1024).toFixed(1)} MiB` : '-'}</span>
          <span>Model: {String(annStatus?.embedding_model_id ?? '-')}</span>
          <span>Artifacts: {String(annStatus?.artifact_count ?? 0)}</span>
        </div>
        {annStatus !== null && annStatus.error != null && <p role="status">{String(annStatus.error)}</p>}
        <div className="project-card-actions">
          <button className="secondary-button" disabled={busy} onClick={() => void runAnnAction(async () => {})}>Refresh ANN status</button>
          <button disabled={busy || annStatus?.ready !== true} onClick={() => void bootstrapAnn()}>Create 40-query starter set</button>
          <button disabled={busy || annStatus?.ready !== true} onClick={() => void buildAnn()}>Build separate HNSW artifact</button>
        </div>
        <label>Query Set ID<input value={annDatasetId} onChange={(event) => setAnnDatasetId(event.target.value)} placeholder="Create starter set first" /></label>
        <div className="evaluation-fields">
          <label className="evaluation-field"><span>Query ID to review</span><select value={annQueryId} onChange={(event) => setAnnQueryId(event.target.value)}><option value="">Select a query</option>{annQueryIds.map(id => <option key={id} value={id}>{id}</option>)}</select></label>
          <label className="evaluation-field"><span>Relevant Chunk IDs · one per line</span><textarea rows={3} value={annRelevantIds} onChange={(event) => setAnnRelevantIds(event.target.value)} spellCheck={false} /></label>
          <label className="evaluation-field"><span>Human review rationale</span><textarea rows={2} value={annRationale} onChange={(event) => setAnnRationale(event.target.value)} /></label>
        </div>
        <div className="project-card-actions">
          <button className="secondary-button" disabled={busy || !annQueryId.trim() || !annRelevantIds.trim() || !annRationale.trim()} onClick={() => void labelAnnQuery()}>Save reviewed labels as new immutable version</button>
          <button disabled={busy || !annDatasetId.trim() || annStatus?.ready !== true || annStatus?.active_artifact_available !== true} onClick={() => void runAnn()}>Run paired Exact vs HNSW benchmark</button>
        </div>
        {annReport && <pre className="knowledge-notice">{JSON.stringify(annReport, null, 2)}</pre>}
        <small>Starter queries are synthetic and unreviewed. They measure neighbor agreement and latency only. Relevance Recall is unavailable until a human labels relevant Chunk IDs. HNSW does not replace the default retriever.</small>
      </section>
      <div className="knowledge-grid">
        <section className="evaluation-panel evaluation-dataset-panel">
          <h2>Optional Relevance Dataset</h2>
          <div className="evaluation-fields">
            <label className="evaluation-field"><span>File name</span><input value={fileName} onChange={(event) => setFileName(event.target.value)} /></label>
            <label className="evaluation-field"><span>Version</span><input value={version} onChange={(event) => setVersion(event.target.value)} /></label>
            <label className="evaluation-field evaluation-json-field"><span>Cases JSON</span><textarea rows={12} value={casesText} onChange={(event) => setCasesText(event.target.value)} spellCheck={false} /></label>
          </div>
          <button className="new-chat-button evaluation-create-button" onClick={() => void createDataset()} disabled={busy || !fileName.trim() || !version.trim()}>Save optional relevance dataset</button>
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
