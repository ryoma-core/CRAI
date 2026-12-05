import { useCallback, useEffect, useState } from 'react'

type Source = { source_id: string; canonical_url: string; title: string | null }
type Schedule = {
  source_id: string
  canonical_url: string
  title: string | null
  interval_seconds: number
  enabled: boolean
  next_refresh_at_unix: number
  last_refresh_at_unix: number | null
  last_error: string | null
  failure_count: number
}

export default function KnowledgeRefreshSchedules({ sources }: { sources: Source[] }) {
  const [schedules, setSchedules] = useState<Schedule[]>([])
  const [notice, setNotice] = useState('')
  const [busyId, setBusyId] = useState('')

  const load = useCallback(async (): Promise<Schedule[]> => {
    const response = await fetch('/api/knowledge/acquisition/schedules', { cache: 'no-store' })
    const data = await response.json()
    if (!response.ok) throw new Error(data.details || data.error || 'Refresh schedule load failed')
    return Array.isArray(data.schedules) ? data.schedules : []
  }, [])

  useEffect(() => {
    let cancelled = false
    void load()
      .then((items) => {
        if (!cancelled) setSchedules(items)
      })
      .catch((error) => {
        if (!cancelled) setNotice(error instanceof Error ? error.message : 'Schedule 목록 조회 실패')
      })
    return () => { cancelled = true }
  }, [load])

  const save = async (sourceId: string, intervalSeconds: number) => {
    setBusyId(sourceId)
    setNotice('')
    try {
      const response = await fetch(`/api/knowledge/acquisition/sources/${encodeURIComponent(sourceId)}/schedule`, {
        method: 'POST', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ interval_seconds: intervalSeconds, enabled: true }),
      })
      const data = await response.json()
      if (!response.ok) throw new Error(data.details || data.error || 'Schedule 저장 실패')
      setSchedules(await load())
      setNotice('자동 갱신 일정을 저장했습니다.')
    } catch (error) { setNotice(error instanceof Error ? error.message : 'Schedule 저장 실패') }
    finally { setBusyId('') }
  }

  const remove = async (sourceId: string) => {
    setBusyId(sourceId)
    setNotice('')
    try {
      const response = await fetch(`/api/knowledge/acquisition/sources/${encodeURIComponent(sourceId)}/schedule`, { method: 'DELETE' })
      const data = await response.json()
      if (!response.ok) throw new Error(data.details || data.error || 'Schedule 삭제 실패')
      setSchedules(await load())
      setNotice('자동 갱신 일정을 삭제했습니다.')
    } catch (error) { setNotice(error instanceof Error ? error.message : 'Schedule 삭제 실패') }
    finally { setBusyId('') }
  }

  return (
    <section className="knowledge-section">
      <div className="project-management-heading">SCHEDULED SOURCE REFRESH · {schedules.length}</div>
      {notice && <div className="project-notice">{notice}</div>}
      {sources.map((source) => {
        const schedule = schedules.find((item) => item.source_id === source.source_id)
        return <article className="knowledge-result" key={source.source_id}>
          <strong>{source.title || source.canonical_url}</strong>
          <span>{schedule ? (schedule.failure_count > 0
            ? `Retrying after ${schedule.failure_count} consecutive failures · next ${new Date(schedule.next_refresh_at_unix * 1000).toLocaleString()}`
            : `Every ${Math.round(schedule.interval_seconds / 3600)} hours · next ${new Date(schedule.next_refresh_at_unix * 1000).toLocaleString()}`) : 'Automatic refresh disabled'}</span>
          {schedule?.last_error && <small className="project-warning">Last refresh error ({schedule.failure_count} consecutive failures): {schedule.last_error}</small>}
          {schedule?.last_refresh_at_unix && <small>Last refreshed: {new Date(schedule.last_refresh_at_unix * 1000).toLocaleString()}</small>}
          <div className="project-card-actions">
            <button onClick={() => void save(source.source_id, 86400)} disabled={!!busyId}>Daily</button>
            <button onClick={() => void save(source.source_id, 604800)} disabled={!!busyId}>Weekly</button>
            {schedule && <button className="danger-action" onClick={() => void remove(source.source_id)} disabled={!!busyId}>Disable</button>}
          </div>
        </article>
      })}
      {sources.length === 0 && <p>Acquire a source to configure automatic refresh.</p>}
    </section>
  )
}
