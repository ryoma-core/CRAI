import './AssetResearchWorkspace.css'
import { useCallback, useEffect, useState } from 'react'

type Source = { id: string; provider: string; title: string; url: string; excerpt: string; license: string; sha256: string }
type Brief = { id: string; content: string; status: 'draft' | 'approved'; sha256: string }
type Job = { id: string; query: string; status: string; error: string | null; source_count: number; brief_id: string | null; brief_status: string | null }
type Detail = { job: { id: string; query: string; status: string; error: string | null }; sources: Source[]; brief: Brief | null }

async function request<T>(path: string, init?: RequestInit): Promise<T> {
  const token = window.sessionStorage.getItem('crai-control-token') || ''
  const response = await fetch('/api' + path, {
    ...init,
    headers: { Accept: 'application/json', ...(token ? { 'x-crai-control-token': token } : {}),
      ...(init?.body ? { 'Content-Type': 'application/json' } : {}), ...init?.headers },
  })
  const raw = await response.text()
  let value: unknown
  try { value = raw ? JSON.parse(raw) : null } catch { throw new Error(raw.slice(0, 500) || 'Invalid Backend response') }
  if (!response.ok) {
    const message = value && typeof value === 'object' && 'error' in value
      ? String((value as { error: unknown }).error) : 'HTTP ' + response.status
    throw new Error(message)
  }
  return value as T
}

export default function AssetResearchPanel(props: { assetProjectId: string; assetProjectName: string; disabled?: boolean }) {
  const [query,setQuery]=useState('')
  const [jobs,setJobs]=useState<Job[]>([])
  const [selectedId,setSelectedId]=useState('')
  const [detail,setDetail]=useState<Detail|null>(null)
  const [brief,setBrief]=useState('')
  const [title,setTitle]=useState('')
  const [jobType,setJobType]=useState('static_prop')
  const [busy,setBusy]=useState(false)
  const [notice,setNotice]=useState('')

  const load=useCallback(async(preferredId?:string)=>{
    const result=await request<{items:Job[]}>('/asset-projects/'+encodeURIComponent(props.assetProjectId)+'/research')
    setJobs(result.items??[])
    const nextId=preferredId||selectedId||result.items?.[0]?.id||''
    setSelectedId(nextId)
    if(nextId){
      const next=await request<Detail>('/asset-projects/'+encodeURIComponent(props.assetProjectId)+'/research/'+encodeURIComponent(nextId))
      setDetail(next);setBrief(next.brief?.content??'')
    }else{setDetail(null);setBrief('')}
  },[props.assetProjectId,selectedId])

  useEffect(()=>{
    let cancelled=false
    const refresh=async()=>{
      try{
        const result=await request<{items:Job[]}>('/asset-projects/'+encodeURIComponent(props.assetProjectId)+'/research')
        if(cancelled)return
        setJobs(result.items??[])
        const id=selectedId||result.items?.[0]?.id||''
        if(id){
          const next=await request<Detail>('/asset-projects/'+encodeURIComponent(props.assetProjectId)+'/research/'+encodeURIComponent(id))
          if(cancelled)return
          setSelectedId(id);setDetail(next)
          if(next.brief?.content!==undefined)setBrief(current=>current===''?next.brief?.content??'':current)
        }
      }catch(error){if(!cancelled)setNotice(error instanceof Error?error.message:String(error))}
    }
    void refresh()
    const timer=window.setInterval(()=>{void refresh()},4000)
    return ()=>{cancelled=true;window.clearInterval(timer)}
  },[props.assetProjectId,selectedId])

  const createResearch=async()=>{
    if(busy||!query.trim()||props.disabled)return
    setBusy(true);setNotice('')
    try{
      const result=await request<{id:string}>('/asset-projects/'+encodeURIComponent(props.assetProjectId)+'/research',
        {method:'POST',body:JSON.stringify({query:query.trim()})})
      setQuery('');await load(result.id);setNotice('Research Job을 생성했습니다. 출처 검색이 진행됩니다.')
    }catch(error){setNotice(error instanceof Error?error.message:String(error))}
    finally{setBusy(false)}
  }
  const saveBrief=async()=>{
    if(!detail||busy||props.disabled)return
    setBusy(true)
    try{
      await request('/asset-projects/'+encodeURIComponent(props.assetProjectId)+'/research/'+encodeURIComponent(detail.job.id)+'/brief',
        {method:'PUT',body:JSON.stringify({content:brief})})
      await load(detail.job.id);setNotice('Design Brief를 저장했습니다.')
    }catch(error){setNotice(error instanceof Error?error.message:String(error))}
    finally{setBusy(false)}
  }
  const approveBrief=async()=>{
    if(!detail||busy||props.disabled)return
    if(!window.confirm('Design Brief와 출처를 확인했고 제작에 전달할 준비가 되었나요?'))return
    setBusy(true)
    try{
      await request('/asset-projects/'+encodeURIComponent(props.assetProjectId)+'/research/'+encodeURIComponent(detail.job.id)+'/approve',{method:'POST'})
      await load(detail.job.id);setNotice('Design Brief를 승인했습니다.')
    }catch(error){setNotice(error instanceof Error?error.message:String(error))}
    finally{setBusy(false)}
  }
  const handoff=async()=>{
    if(!detail||detail.brief?.status!=='approved'||busy||props.disabled)return
    setBusy(true)
    try{
      const result=await request<{id:string}>('/asset-projects/'+encodeURIComponent(props.assetProjectId)+'/research/'+encodeURIComponent(detail.job.id)+'/production-handoff',
        {method:'POST',body:JSON.stringify({title:title.trim()||detail.job.query,job_type:jobType})})
      setTitle('');setNotice('Asset Job '+result.id+'을 생성했습니다. 실행은 기존 Asset Job 승인 절차를 거쳐야 합니다.')
    }catch(error){setNotice(error instanceof Error?error.message:String(error))}
    finally{setBusy(false)}
  }
  const retry=async()=>{
    if(!detail||busy||props.disabled)return
    setBusy(true)
    try{
      const result=await request<{id:string}>('/asset-projects/'+encodeURIComponent(props.assetProjectId)+'/research/'+encodeURIComponent(detail.job.id)+'/retry',{method:'POST'})
      await load(result.id)
      setNotice('기존 기록을 보존한 새 Research Job을 생성했습니다.')
    }catch(error){setNotice(error instanceof Error?error.message:String(error))}
    finally{setBusy(false)}
  }
  const cancel=async()=>{
    if(!detail||busy||props.disabled)return
    setBusy(true)
    try{
      await request('/asset-projects/'+encodeURIComponent(props.assetProjectId)+'/research/'+encodeURIComponent(detail.job.id)+'/cancel',{method:'POST'})
      await load(detail.job.id)
    }catch(error){setNotice(error instanceof Error?error.message:String(error))}
    finally{setBusy(false)}
  }

  return <section className="asset-research-panel">
    <div className="asset-research-heading"><div><h3>Asset Research</h3><p>외부 지식 조사 → 출처가 연결된 Design Brief → 승인된 제작 작업</p></div><small>{props.assetProjectName}</small></div>
    <div className="asset-research-create">
      <input value={query} onChange={event=>setQuery(event.target.value)} maxLength={500}
        placeholder="예: medieval wooden handcart mechanism" disabled={props.disabled||busy}/>
      <button type="button" className="secondary-button" onClick={()=>void createResearch()} disabled={props.disabled||busy||!query.trim()}>Research 시작</button>
    </div>
    {notice&&<p className="asset-research-notice" role="status">{notice}</p>}
    {jobs.length>0&&<label className="asset-research-select">Research Jobs
      <select value={selectedId} onChange={event=>{setSelectedId(event.target.value);setBrief('')}}>
        {jobs.map(job=><option key={job.id} value={job.id}>{job.query} · {job.status}</option>)}
      </select>
    </label>}
    {detail&&<div className="asset-research-detail">
      <div className="asset-research-status"><strong>{detail.job.status}</strong>{detail.job.error&&<span>{detail.job.error}</span>}
        {['queued','running'].includes(detail.job.status)&&<button type="button" className="secondary-button" onClick={()=>void cancel()} disabled={busy||props.disabled}>Cancel Research</button>}{['failed','interrupted','cancelled'].includes(detail.job.status)&&<button type="button" className="secondary-button" onClick={()=>void retry()} disabled={busy||props.disabled}>Retry as new Job</button>}
      </div>
      <div className="asset-research-sources"><h4>Sources · {detail.sources.length}</h4>
        {detail.sources.length===0?<small>검색 결과가 아직 없습니다.</small>:detail.sources.map(source=><article key={source.id}>
          <strong>{source.title}</strong><p>{source.excerpt}</p><a href={source.url} target="_blank" rel="noreferrer">{source.url}</a><small>Provider · {source.provider} · License · {source.license}</small><small>SHA-256 · {source.sha256}</small>
        </article>)}
      </div>
      {detail.brief&&<div className="asset-research-brief">
        <h4>Design Brief · {detail.brief.status}</h4>
        <textarea value={brief} onChange={event=>setBrief(event.target.value)} maxLength={16000} rows={12}
          disabled={detail.brief.status!=='draft'||props.disabled||busy}/>
        <div className="asset-research-actions">
          {detail.brief.status==='draft'&&<>
            <button type="button" className="secondary-button" onClick={()=>void saveBrief()} disabled={busy||props.disabled}>Brief 저장</button>
            <button type="button" className="secondary-button" onClick={()=>void approveBrief()} disabled={busy||props.disabled||!brief.trim()}>Brief 승인</button>
          </>}
          {detail.brief.status==='approved'&&<>
            <input value={title} onChange={event=>setTitle(event.target.value)} maxLength={80} placeholder="Production Job 이름 (선택)"/>
            <select value={jobType} onChange={event=>setJobType(event.target.value)}>
              <option value="static_prop">Static Prop</option><option value="humanoid_character">Humanoid Character</option>
              <option value="modular_environment">Modular Environment</option><option value="animation_authoring">Animation Authoring</option>
              <option value="rig_retargeting">Rig Retargeting</option><option value="facial_animation">Facial Animation</option>
              <option value="texture_atlas">Texture Atlas</option><option value="lod_generation">LOD Generation</option>
              <option value="asset_pipeline_e2e">Asset Pipeline E2E</option>
            </select>
            <button type="button" className="secondary-button" onClick={()=>void handoff()} disabled={busy||props.disabled}>Production Handoff</button>
          </>}
        </div>
        <small>Brief SHA-256 · {detail.brief.sha256}</small>
      </div>}
    </div>}
  </section>
}