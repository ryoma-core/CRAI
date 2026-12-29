import { useCallback, useEffect, useRef, useState, type FormEvent } from 'react'
import AssetVisionInspection from './AssetVisionInspection'
import AssetResearchPanel from './AssetResearchPanel'
import './AssetWorkspace.css'

const API = '/api'
type AssetAgent = { id: string; name: string; status: string; blender_version: string | null; last_seen_unix: number | null }
type AssetProject = { id: string; name: string; description: string | null; target_project_id: string | null; game_project_directory_label?: string | null; created_at: string; agent: AssetAgent | null }
type GameProject = { id: string; name: string; description: string | null; root_path: string | null }
type AssetArtifact = { filename: string; size_bytes: number; sha256: string; url: string }
type AssetConversationMessage = { id: string; job_id: string | null; role: 'user' | 'assistant' | 'system'; content: string; created_at_unix: number }
type AssetPromotion = { id: string; status: 'queued' | 'completed' | 'failed'; destination_relative_path: string; sha256: string; error: string | null }
type AssetJob = { id: string; title: string; brief: string; status: string; job_type: string; priority?: number; effective_priority?: number; parent_job_id?: string | null; revision_number?: number; revision_child_count?: number; promotion?: AssetPromotion | null; created_at_unix: number; result: { output_files?: string[]; error?: string | null; blender_version?: string | null; verification_report?: Record<string, unknown> | null } | null; artifacts?: AssetArtifact[] }

async function request<T>(path: string, init?: RequestInit): Promise<T> {
  const controlToken = window.sessionStorage.getItem('crai-control-token') || ''
  const response = await fetch(`${API}${path}`, {
    ...init,
    headers: {
      Accept: 'application/json',
      ...(controlToken ? { 'x-crai-control-token': controlToken } : {}),
      ...(init?.body ? { 'Content-Type': 'application/json' } : {}),
      ...init?.headers,
    },
  })
  const raw = await response.text()
  let body: unknown
  try {
    body = raw ? JSON.parse(raw) : null
  } catch {
    if (!response.ok) throw new Error(raw.trim() ? raw.slice(0, 500) : `HTTP ${response.status}`)
    throw new Error('Backend가 유효하지 않은 JSON 응답을 반환했습니다.')
  }
  if (!response.ok) {
    const message = body && typeof body === 'object' && 'error' in body
      ? String((body as { error: unknown }).error)
      : `HTTP ${response.status}`
    throw new Error(message)
  }
  return body as T
}

export default function AssetWorkspace({
  initialProjectId,
  initialJobId,
}: {
  initialProjectId?: string | null
  initialJobId?: string | null
} = {}) {
  const navigationTargetRef = useRef<string | null>(null)
  const [hasControlToken, setHasControlToken] = useState(() => Boolean(window.sessionStorage.getItem('crai-control-token')))
  useEffect(() => {
    const refreshTokenState = () => setHasControlToken(Boolean(window.sessionStorage.getItem('crai-control-token')))
    window.addEventListener('crai-control-token-updated', refreshTokenState)
    window.addEventListener('focus', refreshTokenState)
    return () => {
      window.removeEventListener('crai-control-token-updated', refreshTokenState)
      window.removeEventListener('focus', refreshTokenState)
    }
  }, [])
  const [projects, setProjects] = useState<AssetProject[]>([])
  const [gameProjects, setGameProjects] = useState<GameProject[]>([])
  const [jobs, setJobs] = useState<Record<string, AssetJob[]>>({})
  const [conversations, setConversations] = useState<Record<string, AssetConversationMessage[]>>({})
  const [name, setName] = useState('')
  const [description, setDescription] = useState('')
  const [targetProjectId, setTargetProjectId] = useState('')
  const [briefs, setBriefs] = useState<Record<string, string>>({})
  const [conversationDrafts, setConversationDrafts] = useState<Record<string, string>>({})
  const [shape, setShape] = useState('crate')
  const [jobType, setJobType] = useState('static_prop')
  const [pipelineBlenderType, setPipelineBlenderType] = useState('static_prop')
  const [gender, setGender] = useState('neutral')
  const [clothingAsset, setClothingAsset] = useState('')
  const [hairAsset, setHairAsset] = useState('')
  const [accessoryAssets, setAccessoryAssets] = useState('')
  const [animationProfile, setAnimationProfile] = useState('baseline')
  const [animationFps, setAnimationFps] = useState('24')
  const [skinColorR, setSkinColorR] = useState('0.72')
  const [skinColorG, setSkinColorG] = useState('0.48')
  const [skinColorB, setSkinColorB] = useState('0.36')
  const [skinRoughness, setSkinRoughness] = useState('0.78')
  const [skinMetallic, setSkinMetallic] = useState('0')
  const [environmentPreset, setEnvironmentPreset] = useState('laboratory')
  const [physicsBackend, setPhysicsBackend] = useState('auto')
  const [environmentWidth, setEnvironmentWidth] = useState('8')
  const [environmentLength, setEnvironmentLength] = useState('12')
  const [environmentHeight, setEnvironmentHeight] = useState('3.5')
  const [sourceBlend, setSourceBlend] = useState('')
  const [sourceArmature, setSourceArmature] = useState('')
  const [targetArmature, setTargetArmature] = useState('')
  const [boneMapJson, setBoneMapJson] = useState('{}')
  const [ikChainMapJson, setIkChainMapJson] = useState('[]')
  const [retargetClipNames, setRetargetClipNames] = useState('')
  const [rootMotionPolicy, setRootMotionPolicy] = useState('in_place')
  const [footLockEnabled, setFootLockEnabled] = useState(true)
  const [faceMesh, setFaceMesh] = useState('')
  const [facialExpressions, setFacialExpressions] = useState('Blink, Smile, Angry, Fear, Jaw_Open')
  const [meshNames, setMeshNames] = useState('')
  const [textureResolution, setTextureResolution] = useState('2048')
  const [lodRatios, setLodRatios] = useState('1, 0.5, 0.25')
  const [lodDistances, setLodDistances] = useState('0, 15, 35')
  const [dropShapeKeysForLod, setDropShapeKeysForLod] = useState(false)
  const [referenceImage, setReferenceImage] = useState('')
  const [imageKind, setImageKind] = useState('concept_art')
  const [imageResolution, setImageResolution] = useState('1024')
  const [imageNegativePrompt, setImageNegativePrompt] = useState('')
  const [imageSeed, setImageSeed] = useState('')
  const [materialBaseColor, setMaterialBaseColor] = useState('')
  const [materialNormal, setMaterialNormal] = useState('')
  const [materialRoughness, setMaterialRoughness] = useState('')
  const [materialMetallic, setMaterialMetallic] = useState('')
  const [materialAo, setMaterialAo] = useState('')
  const [materialUvMode, setMaterialUvMode] = useState('smart_project')
  const [cargoBinary, setCargoBinary] = useState('')
  const [cargoArgs, setCargoArgs] = useState('[]')
  const [pairingCodes, setPairingCodes] = useState<Record<string, string>>({})
  const [notice, setNotice] = useState('')

  const downloadArtifact = async (artifact: AssetArtifact) => {
    try {
      const controlToken = window.sessionStorage.getItem('crai-control-token') || ''
      if (!controlToken) throw new Error('Artifact 다운로드에는 CRAI 관리자 인증 토큰이 필요합니다.')
      const response = await fetch(artifact.url, {
        headers: { Accept: '*/*', 'x-crai-control-token': controlToken },
      })
      if (!response.ok) {
        const raw = await response.text()
        throw new Error(raw.trim() ? raw.slice(0, 500) : `HTTP ${response.status}`)
      }
      const objectUrl = URL.createObjectURL(await response.blob())
      const link = document.createElement('a')
      link.href = objectUrl
      link.download = artifact.filename
      document.body.appendChild(link)
      link.click()
      link.remove()
      window.setTimeout(() => URL.revokeObjectURL(objectUrl), 30_000)
    } catch (error) {
      setNotice(error instanceof Error ? error.message : String(error))
    }
  }
  const [busy, setBusy] = useState(false)

  const load = useCallback(async () => {
    const [response, gameProjectResponse] = await Promise.all([
      request<{ items: AssetProject[] }>('/asset-projects'),
      request<GameProject[]>('/projects'),
    ])
    setProjects(response.items ?? [])
    setGameProjects(gameProjectResponse ?? [])
    const [jobResults, conversationResults] = await Promise.all([
      Promise.all((response.items ?? []).map(async (project) => {
        const result = await request<{ items: AssetJob[] }>(`/asset-projects/${encodeURIComponent(project.id)}/jobs`)
        return [project.id, result.items ?? []] as const
      })),
      Promise.all((response.items ?? []).map(async (project) => {
        const result = await request<{ items: AssetConversationMessage[] }>(`/asset-projects/${encodeURIComponent(project.id)}/conversation`)
        return [project.id, result.items ?? []] as const
      })),
    ])
    setJobs(Object.fromEntries(jobResults))
    setConversations(Object.fromEntries(conversationResults))
  }, [])

  useEffect(() => {
    let cancelled = false
    let inFlight = false
    const refresh = async () => {
      if (cancelled || inFlight || document.visibilityState !== 'visible') return
      inFlight = true
      try {
        const [response, gameProjectResponse] = await Promise.all([
          request<{ items: AssetProject[] }>('/asset-projects'),
          request<GameProject[]>('/projects'),
        ])
        const nextProjects = response.items ?? []
        const [jobResults, conversationResults] = await Promise.all([
          Promise.all(nextProjects.map(async (project) => {
            const result = await request<{ items: AssetJob[] }>(`/asset-projects/${encodeURIComponent(project.id)}/jobs`)
            return [project.id, result.items ?? []] as const
          })),
          Promise.all(nextProjects.map(async (project) => {
            const result = await request<{ items: AssetConversationMessage[] }>(`/asset-projects/${encodeURIComponent(project.id)}/conversation`)
            return [project.id, result.items ?? []] as const
          })),
        ])
        if (cancelled) return
        setProjects(nextProjects)
        setGameProjects(gameProjectResponse ?? [])
        setJobs(Object.fromEntries(jobResults))
        setConversations(Object.fromEntries(conversationResults))
      } catch (error) {
        if (!cancelled) setNotice(error instanceof Error ? error.message : 'Asset Project load failed')
      } finally {
        inFlight = false
      }
    }
    const onVisibilityChange = () => {
      if (document.visibilityState === 'visible') void refresh()
    }
    void refresh()
    const interval = window.setInterval(() => { void refresh() }, 30000)
    document.addEventListener('visibilitychange', onVisibilityChange)
    return () => {
      cancelled = true
      window.clearInterval(interval)
      document.removeEventListener('visibilitychange', onVisibilityChange)
    }
  }, [])

  useEffect(() => {
    if (!initialProjectId) return
    const targetKey = `${initialProjectId}:${initialJobId ?? ''}`
    if (navigationTargetRef.current === targetKey) return
    const projectCard = Array.from(document.querySelectorAll<HTMLElement>('[data-asset-project-id]'))
      .find((element) => element.dataset.assetProjectId === initialProjectId)
    if (!projectCard) return
    const jobRow = initialJobId
      ? Array.from(projectCard.querySelectorAll<HTMLElement>('[data-asset-job-id]'))
        .find((element) => element.dataset.assetJobId === initialJobId)
      : null
    if (initialJobId && !jobRow) return
    navigationTargetRef.current = targetKey
    const target = jobRow ?? projectCard
    target.scrollIntoView({ behavior: 'smooth', block: 'center' })
  }, [initialProjectId, initialJobId, projects, jobs])

  const createProject = async (event: FormEvent) => {
    event.preventDefault()
    if (!name.trim() || busy) return
    setBusy(true); setNotice('')
    try {
      await request('/asset-projects', {
        method: 'POST',
        body: JSON.stringify({
          name: name.trim(),
          description: description.trim() || null,
          target_project_id: targetProjectId || null,
        }),
      })
      setName(''); setDescription(''); setTargetProjectId('')
      await load()
      setNotice('Asset Project를 생성했습니다.')
    } catch (error) { setNotice(error instanceof Error ? error.message : 'Asset Project creation failed') }
    finally { setBusy(false) }
  }

  const linkTargetProject = async (project: AssetProject, targetId: string | null) => {
    if (busy || targetId === project.target_project_id) return
    setBusy(true); setNotice('')
    try {
      await request('/asset-projects/' + encodeURIComponent(project.id) + '/target-project', {
        method: 'PUT',
        body: JSON.stringify({ target_project_id: targetId }),
      })
      await load()
      setNotice(targetId
        ? 'Asset Project를 선택한 Game Project에 연결했습니다.'
        : 'Asset Project와 Game Project의 연결을 해제했습니다.')
    } catch (error) {
      setNotice(error instanceof Error ? error.message : 'Game Project 연결을 변경하지 못했습니다.')
    } finally {
      setBusy(false)
    }
  }

  const pair = async (project: AssetProject) => {
    setBusy(true); setNotice('')
    try {
      const result = await request<{ pairing_code: string; expires_in_seconds: number }>(`/asset-projects/${encodeURIComponent(project.id)}/pairing-code`, { method: 'POST' })
      setPairingCodes((current) => ({ ...current, [project.id]: result.pairing_code }))
      setNotice(`Pairing code generated. Run the Windows agent and enter this code within ${result.expires_in_seconds} seconds.`)
    } catch (error) { setNotice(error instanceof Error ? error.message : 'Pairing failed') }
    finally { setBusy(false) }
  }

  const revokeAgent = async (project: AssetProject) => {
    if (!project.agent || !window.confirm('이 Asset Agent 연결을 폐기할까요?')) return
    setBusy(true); setNotice('')
    try {
      await request(`/asset-agents/${encodeURIComponent(project.agent.id)}/revoke`, { method: 'POST' })
      await load()
      setNotice('Agent credential을 폐기했습니다. 다시 연결하려면 새 Pairing Code를 발급하세요.')
    } catch (error) { setNotice(error instanceof Error ? error.message : 'Agent revocation failed') }
    finally { setBusy(false) }
  }

  const registerDirectory = async (project: AssetProject) => {
    setBusy(true); setNotice('')
    try {
      await request(`/asset-projects/${encodeURIComponent(project.id)}/directory-registration`, { method: 'POST' })
      setNotice('폴더 선택 명령을 Agent에 전달했습니다. 집 PC에서 실행 중인 Agent에 폴더 선택 창이 표시됩니다.')
    } catch (error) { setNotice(error instanceof Error ? error.message : 'Directory registration failed') }
    finally { setBusy(false) }
  }

  const registerGameProjectDirectory = async (project: AssetProject) => {
    if (!project.target_project_id || busy) return
    setBusy(true); setNotice('')
    try {
      await request(`/asset-projects/${encodeURIComponent(project.id)}/game-project-directory-registration`, { method: 'POST' })
      setNotice('Game Project 폴더 선택 명령을 Agent에 전달했습니다. Windows Agent에서 실제 프로젝트 루트를 선택해 주세요.')
    } catch (error) {
      setNotice(error instanceof Error ? error.message : 'Game Project directory registration failed')
    } finally {
      setBusy(false)
    }
  }

  const promoteAsset = async (project: AssetProject, job: AssetJob) => {
    if (busy || !project.target_project_id) return
    if (!window.confirm(`승인된 GLB를 연결된 Game Project의 Assets/CRAI/${job.id}/asset.glb 경로로 복사할까요? 기존 파일은 덮어쓰지 않습니다.`)) return
    setBusy(true); setNotice('')
    try {
      const result = await request<{ status: string; destination_relative_path: string }>(
        `/asset-projects/${encodeURIComponent(project.id)}/jobs/${encodeURIComponent(job.id)}/promote`,
        { method: 'POST' },
      )
      await load()
      setNotice(`Asset Promotion을 Agent 대기열에 등록했습니다: ${result.destination_relative_path}`)
    } catch (error) {
      setNotice(error instanceof Error ? error.message : 'Asset Promotion failed')
    } finally {
      setBusy(false)
    }
  }

  const sendConversationMessage = async (project: AssetProject) => {
    const content = (conversationDrafts[project.id] ?? '').trim()
    if (!content || busy) return
    setBusy(true); setNotice('')
    try {
      await request('/asset-projects/' + encodeURIComponent(project.id) + '/conversation', {
        method: 'POST',
        body: JSON.stringify({ content }),
      })
      setConversationDrafts((current) => ({ ...current, [project.id]: '' }))
      await load()
      setNotice('Asset Conversation에 작업 지시를 추가했습니다.')
    } catch (error) {
      setNotice(error instanceof Error ? error.message : 'Conversation message could not be saved')
    } finally {
      setBusy(false)
    }
  }

  const createJob = async (project: AssetProject) => {
    const brief = (briefs[project.id] ?? '').trim()
    if (!brief || busy) return
    setBusy(true); setNotice('')
    try {
      await request(`/asset-projects/${encodeURIComponent(project.id)}/jobs`, {
        method: 'POST',
        body: JSON.stringify({
          title: brief.slice(0, 80), brief, job_type: jobType,
          parameters: jobType === 'asset_pipeline_e2e'
            ? {
                blender_job_type: pipelineBlenderType,
                ...(pipelineBlenderType === 'static_prop' ? { shape, scale: 1.0 } : {}),
                ...(pipelineBlenderType === 'humanoid_character' ? { gender, age: 'young', muscle: 'averagemuscle', weight: 'averageweight', height: 'average', proportions: 'average', race: 'universal', clothing_asset: clothingAsset.trim(), hair_asset: hairAsset.trim(), accessory_assets: accessoryAssets.split(',').map((value) => value.trim()).filter(Boolean), animation_profile: animationProfile, animation_fps: Number(animationFps), skin_base_color: [Number(skinColorR), Number(skinColorG), Number(skinColorB)], skin_roughness: Number(skinRoughness), skin_metallic: Number(skinMetallic) } : {}),
                ...(pipelineBlenderType === 'modular_environment' ? { environment_preset: environmentPreset, width: Number(environmentWidth), length: Number(environmentLength), height: Number(environmentHeight), ...(physicsBackend !== 'auto' ? { physics_backend: physicsBackend } : {}) } : {}),
                ...(pipelineBlenderType === 'animation_authoring' ? { source_blend: sourceBlend.trim(), animation_profile: animationProfile, animation_fps: Number(animationFps) } : {}),
                ...(pipelineBlenderType === 'rig_retargeting' ? { source_blend: sourceBlend.trim(), source_armature: sourceArmature.trim(), target_armature: targetArmature.trim(), root_motion: rootMotionPolicy, foot_lock: footLockEnabled, animation_fps: Number(animationFps), ...(boneMapJson.trim() && boneMapJson.trim() !== '{}' ? { bone_map: JSON.parse(boneMapJson) } : {}), ...(retargetClipNames.trim() ? { clip_names: retargetClipNames.split(',').map((value) => value.trim()).filter(Boolean) } : {}), ...(ikChainMapJson.trim() && ikChainMapJson.trim() !== '[]' ? { ik_chain_map: JSON.parse(ikChainMapJson) } : {}) } : {}),
                ...(pipelineBlenderType === 'facial_animation' ? { source_blend: sourceBlend.trim(), face_mesh: faceMesh.trim(), expressions: facialExpressions.split(',').map((value) => value.trim()).filter(Boolean), animation_fps: Number(animationFps) } : {}),
                ...(pipelineBlenderType === 'texture_atlas' ? { source_blend: sourceBlend.trim(), mesh_names: meshNames.split(',').map((value) => value.trim()).filter(Boolean), resolution: Number(textureResolution) } : {}),
                ...(pipelineBlenderType === 'material_builder' ? { source_blend: sourceBlend.trim(), mesh_names: meshNames.split(',').map((value) => value.trim()).filter(Boolean), base_color_texture: materialBaseColor.trim(), normal_texture: materialNormal.trim(), roughness_texture: materialRoughness.trim(), metallic_texture: materialMetallic.trim(), ao_texture: materialAo.trim(), uv_mode: materialUvMode } : {}),
                ...(pipelineBlenderType === 'lod_generation' ? { source_blend: sourceBlend.trim(), mesh_names: meshNames.split(',').map((value) => value.trim()).filter(Boolean), lod_ratios: lodRatios.split(',').map((value) => Number(value.trim())), lod_distances: lodDistances.split(',').map((value) => Number(value.trim())), drop_shape_keys_for_lod: dropShapeKeysForLod } : {}),
                ...(pipelineBlenderType === 'image_to_3d' ? { reference_image: referenceImage.trim(), resolution: 512, decimation_target: 500000 } : {}),
              }
            : jobType === 'static_prop'
              ? { shape, scale: 1.0 }
              : jobType === 'humanoid_character'
                ? { gender, age: 'young', muscle: 'averagemuscle', weight: 'averageweight', height: 'average', proportions: 'average', race: 'universal', clothing_asset: clothingAsset.trim(), hair_asset: hairAsset.trim(), accessory_assets: accessoryAssets.split(',').map((value) => value.trim()).filter(Boolean), animation_profile: animationProfile, animation_fps: Number(animationFps), skin_base_color: [Number(skinColorR), Number(skinColorG), Number(skinColorB)], skin_roughness: Number(skinRoughness), skin_metallic: Number(skinMetallic) }
                : jobType === 'animation_authoring'
                  ? { source_blend: sourceBlend.trim(), animation_profile: animationProfile, animation_fps: Number(animationFps) }
                  : jobType === 'rig_retargeting'
                    ? { source_blend: sourceBlend.trim(), source_armature: sourceArmature.trim(), target_armature: targetArmature.trim(), root_motion: rootMotionPolicy, foot_lock: footLockEnabled, animation_fps: Number(animationFps), ...(boneMapJson.trim() && boneMapJson.trim() !== '{}' ? { bone_map: JSON.parse(boneMapJson) } : {}), ...(retargetClipNames.trim() ? { clip_names: retargetClipNames.split(',').map((value) => value.trim()).filter(Boolean) } : {}), ...(ikChainMapJson.trim() && ikChainMapJson.trim() !== '[]' ? { ik_chain_map: JSON.parse(ikChainMapJson) } : {}) }
                    : jobType === 'facial_animation'
                      ? { source_blend: sourceBlend.trim(), face_mesh: faceMesh.trim(), expressions: facialExpressions.split(',').map((value) => value.trim()).filter(Boolean), animation_fps: Number(animationFps) }
                      : jobType === 'texture_atlas'
                        ? { source_blend: sourceBlend.trim(), mesh_names: meshNames.split(',').map((value) => value.trim()).filter(Boolean), resolution: Number(textureResolution) }
                        : jobType === 'lod_generation'
                          ? { source_blend: sourceBlend.trim(), mesh_names: meshNames.split(',').map((value) => value.trim()).filter(Boolean), lod_ratios: lodRatios.split(',').map((value) => Number(value.trim())), lod_distances: lodDistances.split(',').map((value) => Number(value.trim())), drop_shape_keys_for_lod: dropShapeKeysForLod }
                  : jobType === 'modular_environment'
                  ? { environment_preset: environmentPreset, width: Number(environmentWidth), length: Number(environmentLength), height: Number(environmentHeight), ...(physicsBackend !== 'auto' ? { physics_backend: physicsBackend } : {}) }
                  : jobType === 'image_to_3d'
                  ? { reference_image: referenceImage.trim(), resolution: 512, decimation_target: 500000 }
                  : jobType === 'image_generation'
                ? { image_kind: imageKind, resolution: Number(imageResolution), negative_prompt: imageNegativePrompt.trim(), ...(imageSeed.trim() ? { seed: Number(imageSeed) } : {}) }
                : jobType === 'material_builder'
                  ? { source_blend: sourceBlend.trim(), base_color_texture: materialBaseColor.trim(), normal_texture: materialNormal.trim(), roughness_texture: materialRoughness.trim(), metallic_texture: materialMetallic.trim(), ao_texture: materialAo.trim(), uv_mode: materialUvMode, mesh_names: meshNames.split(',').map((value) => value.trim()).filter(Boolean) }
                : jobType === 'cargo_run'
                  ? { binary: cargoBinary.trim(), args: (() => { const parsed: unknown = JSON.parse(cargoArgs); if (!Array.isArray(parsed) || !parsed.every((value) => typeof value === 'string')) throw new Error('Cargo Run arguments must be a JSON string array, e.g. ["--help"]'); return parsed })() }
                  : {},
        }),
      })
      setBriefs((current) => ({ ...current, [project.id]: '' }))
      await load()
      setNotice('작업을 승인 대기 상태로 등록했습니다. 계획을 확인한 뒤 Approve를 눌러야 Agent가 실행합니다.')
    } catch (error) { setNotice(error instanceof Error ? error.message : 'Job creation failed') }
    finally { setBusy(false) }
  }

  const createAssetRevision = async (project: AssetProject, job: AssetJob) => {
    if (busy) return
    const brief = window.prompt('이 Asset의 다음 Revision에서 변경할 내용을 설명해 줘.', '형태와 재질을 개선하고 기존 Asset의 핵심 실루엣은 유지해 줘.')
    if (!brief?.trim()) return
    setBusy(true); setNotice('')
    try {
      const result = await request<{ revision_number: number; source_glb_sha256: string }>(
        '/asset-projects/' + encodeURIComponent(project.id) + '/jobs/' + encodeURIComponent(job.id) + '/revision',
        { method: 'POST', body: JSON.stringify({ brief: brief.trim() }) },
      )
      await load()
      setNotice('Asset Revision #' + result.revision_number + '을 생성했습니다. 원본 GLB SHA-256을 고정했고 승인 후 Agent가 실행합니다.')
    } catch (error) {
      setNotice(error instanceof Error ? error.message : 'Asset Revision creation failed')
    } finally {
      setBusy(false)
    }
  }

  const createBlenderInteractiveReview = async (project: AssetProject, job: AssetJob) => {
    if (busy || !job.artifacts?.some((artifact) => artifact.filename === 'asset.blend')) return
    setBusy(true); setNotice('')
    try {
      await request(`/asset-projects/${encodeURIComponent(project.id)}/jobs`, {
        method: 'POST',
        body: JSON.stringify({
          title: `Blender Review: ${job.title}`.slice(0, 80),
          brief: 'Open the approved source job .blend file in the paired Windows desktop Blender session for interactive inspection. Do not modify or overwrite the source artifact.',
          job_type: 'blender_interactive_review',
          parameters: { source_job_id: job.id },
        }),
      })
      await load()
      setNotice('Blender Interactive Review를 승인 대기열에 등록했습니다. 승인하면 연결된 Windows Agent의 데스크톱에서 원본 .blend가 열립니다.')
    } catch (error) {
      setNotice(error instanceof Error ? error.message : 'Blender Interactive Review 등록 실패')
    } finally {
      setBusy(false)
    }
  }

  const createBevyReloadCheck = async (project: AssetProject, job: AssetJob) => {
    if (busy) return
    const assetPath = job.result?.output_files?.find((path) => path.toLowerCase().endsWith('asset.glb'))
    if (!assetPath) { setNotice('원본 Job 결과에서 asset.glb 경로를 찾지 못했습니다.'); return }
    setBusy(true); setNotice('')
    try {
      await request(`/asset-projects/${encodeURIComponent(project.id)}/jobs`, {
        method: 'POST',
        body: JSON.stringify({
          title: `Bevy reload check: ${job.title}`.slice(0, 80),
          brief: 'Run an approved, version-locked Bevy AssetServer GLB load check for the generated asset. This executes the project example harness.',
          job_type: 'bevy_reload_check',
          parameters: { asset_path: assetPath },
        }),
      })
      await load()
      setNotice('Bevy reload 검사를 별도 승인 대기 작업으로 등록했습니다. Cargo 실행이 포함되므로 내용을 확인하고 Approve를 눌러야 합니다.')
    } catch (error) { setNotice(error instanceof Error ? error.message : 'Bevy reload check creation failed') }
    finally { setBusy(false) }
  }

  const cancelJob = async (project: AssetProject, job: AssetJob) => {
    if (busy) return
    setBusy(true); setNotice('')
    try {
      await request(`/asset-projects/${encodeURIComponent(project.id)}/jobs/${encodeURIComponent(job.id)}/cancel`, { method: 'POST' })
      await load()
      setNotice('작업 취소를 요청했습니다. Agent가 취소 상태를 확인하고 실행 중인 프로세스를 종료합니다. 현재 GPU 추론 작업은 취소 요청 이후에도 완료될 수 있습니다.')
    } catch (error) { setNotice(error instanceof Error ? error.message : 'Job cancellation failed') }
    finally { setBusy(false) }
  }

  const updatePriority = async (project: AssetProject, job: AssetJob, priority: number) => {
    if (busy || !Number.isInteger(priority) || priority < 0 || priority > 100) return
    setBusy(true); setNotice('')
    try {
      await request(`/asset-projects/${encodeURIComponent(project.id)}/jobs/${encodeURIComponent(job.id)}/priority`, {
        method: 'PUT',
        body: JSON.stringify({ priority }),
      })
      await load()
      setNotice(`작업 우선순위를 ${priority}로 변경했습니다. 대기열은 높은 우선순위부터 실행합니다.`)
    } catch (error) {
      setNotice(error instanceof Error ? error.message : 'Priority update failed')
    } finally {
      setBusy(false)
    }
  }

  const approve = async (project: AssetProject, job: AssetJob) => {
    setBusy(true); setNotice('')
    try {
      await request(`/asset-projects/${encodeURIComponent(project.id)}/jobs/${encodeURIComponent(job.id)}/approve`, { method: 'POST' })
      await load()
      setNotice('작업을 승인했습니다. Agent가 실행 대기열에서 가져갑니다.')
    } catch (error) { setNotice(error instanceof Error ? error.message : 'Job approval failed') }
    finally { setBusy(false) }
  }

  return (
    <section className="workspace-page asset-workspace">
      <div className="workspace-page-heading">
        <div><span className="welcome-eyebrow">LOCAL DCC PRODUCTION</span><h1>Asset Studio</h1><p>Blender 기반 3D Asset 작업 공간. 실행은 페어링된 Windows Agent가 담당합니다.</p></div>
      </div>
      {!hasControlToken && <div className="project-notice" role="alert">Asset Studio의 생성·승인·취소·Agent 관리 작업에는 관리자 인증이 필요합니다. Intelligence Workspace의 Security & Agent Control에서 CRAI_CONTROL_TOKEN을 현재 세션에 적용한 뒤 다시 시도해 주세요.</div>}
      {notice && <div className="project-notice" role="status">{notice}</div>}
      <AssetVisionInspection />
      <form className="asset-create-form" onSubmit={(event) => void createProject(event)}>
        <h2>새 Asset Project</h2>
        <input value={name} onChange={(event) => setName(event.target.value)} placeholder="프로젝트 이름 (예: TEA TIME Characters)" maxLength={120} required />
        <input value={description} onChange={(event) => setDescription(event.target.value)} placeholder="설명 (선택)" maxLength={2000} />
        <label className="asset-project-link"><span>연결할 Game Project</span><select value={targetProjectId} onChange={(event) => setTargetProjectId(event.target.value)} disabled={busy}><option value="">나중에 연결</option>{gameProjects.map((project) => <option key={project.id} value={project.id}>{project.name}</option>)}</select></label>
        <button type="submit" className="new-chat-button" disabled={busy || !hasControlToken || !name.trim()}>{busy ? '처리 중…' : 'Asset Project 생성'}</button>
      </form>
      {projects.length === 0 ? <div className="workspace-empty"><h2>Asset Project가 없습니다</h2><p>먼저 Asset Project를 만들고 Windows Agent를 연결하세요.</p></div> : (
        <div className="asset-project-list">
          {projects.map((project) => (
            <article className="asset-project-card" key={project.id} data-asset-project-id={project.id}>
              <div className="asset-project-header"><div><span className="welcome-eyebrow">ASSET PROJECT</span><h2>{project.name}</h2><p>{project.description || '설명 없음'}</p></div><span className={`asset-status ${project.agent?.status === 'online' ? 'online' : ''}`}>{project.agent?.status ?? 'Agent 미연결'}</span></div>
              {project.agent && <p className="asset-agent-meta">Device: {project.agent.name} · Blender: {project.agent.blender_version || '버전 미확인'} · Last seen: {project.agent.last_seen_unix ? new Date(project.agent.last_seen_unix * 1000).toLocaleString() : 'N/A'}</p>}
              <label className="asset-project-link"><span>연결된 Game Project</span><select value={project.target_project_id ?? ''} onChange={(event) => void linkTargetProject(project, event.target.value || null)} disabled={busy || !hasControlToken}><option value="">연결 안 함</option>{gameProjects.map((gameProject) => <option key={gameProject.id} value={gameProject.id}>{gameProject.name}</option>)}</select></label>
              {project.target_project_id && <div className="asset-promotion-registration"><small>Game Project 로컬 폴더: {project.game_project_directory_label ?? '미등록'}</small><button className="secondary-button" disabled={busy || !hasControlToken || project.agent?.status !== 'online'} onClick={() => void registerGameProjectDirectory(project)}>Game Project 폴더 등록</button></div>}
              <div className="asset-actions">
                <button className="secondary-button" disabled={busy || !hasControlToken} onClick={() => void pair(project)}>Pair Windows Agent</button>
                <button className="secondary-button" disabled={busy || !hasControlToken || !project.agent || project.agent.status !== 'online'} onClick={() => void registerDirectory(project)}>Register local directory</button>
                {project.agent && <button className="secondary-button" disabled={busy || !hasControlToken} onClick={() => void revokeAgent(project)}>Revoke Agent</button>}
              </div>
              {pairingCodes[project.id] && <div className="asset-pairing-code"><strong>Pairing code</strong><code>{pairingCodes[project.id]}</code><small>10분 후 만료 · Windows Agent의 pair 명령에서 입력</small></div>}
              <AssetResearchPanel assetProjectId={project.id} assetProjectName={project.name} disabled={!hasControlToken || busy} />
              <div className="asset-job-create">
                <h3>Asset Generation Job</h3>
                <textarea rows={3} value={briefs[project.id] ?? ''} onChange={(event) => setBriefs((current) => ({ ...current, [project.id]: event.target.value }))} placeholder="예: TEA TIME의 오래된 찻집 나무 상자. 게임용 low-poly prop." />
                <div className="asset-job-controls">
                  <label>Job type<select value={jobType} onChange={(event) => setJobType(event.target.value)}>
                    <optgroup label="Image Intelligence"><option value="image_generation">Text-to-Image · Concept Art · Texture</option></optgroup>
                    <optgroup label="3D Intelligence"><option value="static_prop">Static Prop</option><option value="humanoid_character">MPFB Humanoid</option><option value="image_to_3d">Image to 3D · Stable Fast 3D</option><option value="modular_environment">Modular Environment Kit</option></optgroup>
                    <optgroup label="Material Intelligence"><option value="texture_atlas">PBR Texture Atlas</option><option value="material_builder">Material Builder · PBR Binding</option></optgroup>
                    <optgroup label="Asset Pipeline"><option value="animation_authoring">Animation Authoring · Existing Rig</option><option value="rig_retargeting">IK + Retargeting</option><option value="facial_animation">Facial Animation</option><option value="lod_generation">Mesh LOD Pipeline</option><option value="asset_pipeline_e2e">Blender → Bevy E2E</option></optgroup>
                    <optgroup label="Engineering & QA"><option value="cargo_test">Cargo Test · Workspace</option><option value="game_e2e">Game E2E · Integration Test</option><option value="cargo_build">Cargo Build · Workspace</option><option value="npm_build">npm Build</option><option value="npm_lint">npm Lint</option><option value="npm_test">npm Test</option><option value="python_test">Python pytest</option><option value="cargo_run">Cargo Run · Binary</option></optgroup>
                  </select></label>
                  {jobType === 'asset_pipeline_e2e' && <label>Blender generation<select value={pipelineBlenderType} onChange={(event) => setPipelineBlenderType(event.target.value)}><option value="static_prop">Static Prop</option><option value="humanoid_character">MPFB Humanoid</option><option value="image_to_3d">Image to 3D · Stable Fast 3D</option><option value="modular_environment">Modular Environment Kit</option><option value="animation_authoring">Animation Authoring · Existing Rig</option><option value="rig_retargeting">IK + Retargeting</option><option value="facial_animation">Facial Animation</option><option value="texture_atlas">PBR Texture Atlas</option><option value="material_builder">Material Builder · PBR Binding</option><option value="lod_generation">Mesh LOD Pipeline</option></select></label>}
                  {(jobType === 'static_prop' || (jobType === 'asset_pipeline_e2e' && pipelineBlenderType === 'static_prop'))
                    ? <label>Prototype shape<select value={shape} onChange={(event) => setShape(event.target.value)}><option value="crate">Crate</option><option value="pillar">Pillar</option><option value="sphere">Orb</option></select></label>
                    : (jobType === 'humanoid_character' || (jobType === 'asset_pipeline_e2e' && pipelineBlenderType === 'humanoid_character'))
                      ? <><label>Character gender<select value={gender} onChange={(event) => setGender(event.target.value)}><option value="neutral">Neutral</option><option value="male">Male</option><option value="female">Female</option></select></label><label>Animation profile<select value={animationProfile} onChange={(event) => setAnimationProfile(event.target.value)}><option value="baseline">Baseline · locomotion</option><option value="combat">Combat · combo + directional hit</option></select></label><label>Animation FPS<select value={animationFps} onChange={(event) => setAnimationFps(event.target.value)}><option value="24">24 FPS</option><option value="30">30 FPS</option><option value="60">60 FPS</option></select></label><label>Skin Base Color · Linear RGB<input value={`${skinColorR}, ${skinColorG}, ${skinColorB}`} readOnly /></label><label>Skin R<input type="number" min="0" max="1" step="0.01" value={skinColorR} onChange={(event) => setSkinColorR(event.target.value)} /></label><label>Skin G<input type="number" min="0" max="1" step="0.01" value={skinColorG} onChange={(event) => setSkinColorG(event.target.value)} /></label><label>Skin B<input type="number" min="0" max="1" step="0.01" value={skinColorB} onChange={(event) => setSkinColorB(event.target.value)} /></label><label>Skin Roughness<input type="number" min="0" max="1" step="0.01" value={skinRoughness} onChange={(event) => setSkinRoughness(event.target.value)} /></label><label>Skin Metallic<input type="number" min="0" max="1" step="0.01" value={skinMetallic} onChange={(event) => setSkinMetallic(event.target.value)} /></label><label>MPFB Clothing Asset (optional)<input value={clothingAsset} onChange={(event) => setClothingAsset(event.target.value)} placeholder="jeans/jeans.mhclo" /></label><label>MPFB Hair Asset (optional)<input value={hairAsset} onChange={(event) => setHairAsset(event.target.value)} placeholder="short/short.mhclo" /></label><label>Accessories (comma-separated .mhclo paths)<input value={accessoryAssets} onChange={(event) => setAccessoryAssets(event.target.value)} placeholder="backpack/backpack.mhclo, hat/hat.mhclo" /></label></>
                      : (jobType === 'animation_authoring' || (jobType === 'asset_pipeline_e2e' && pipelineBlenderType === 'animation_authoring'))
                        ? <><label>Source .blend path<input value={sourceBlend} onChange={(event) => setSourceBlend(event.target.value)} placeholder="characters/player.blend" /></label><label>Animation profile<select value={animationProfile} onChange={(event) => setAnimationProfile(event.target.value)}><option value="baseline">Baseline · locomotion</option><option value="combat">Combat · combo + directional hit</option></select></label><label>Animation FPS<select value={animationFps} onChange={(event) => setAnimationFps(event.target.value)}><option value="24">24 FPS</option><option value="30">30 FPS</option><option value="60">60 FPS</option></select></label></>
                      : (['rig_retargeting', 'facial_animation', 'texture_atlas', 'material_builder', 'lod_generation'].includes(jobType) || (jobType === 'asset_pipeline_e2e' && ['rig_retargeting', 'facial_animation', 'texture_atlas', 'material_builder', 'lod_generation'].includes(pipelineBlenderType)))
                        ? <><label>Source .blend path<input value={sourceBlend} onChange={(event) => setSourceBlend(event.target.value)} placeholder="characters/player.blend" /></label>
                          {(jobType === 'rig_retargeting' || (jobType === 'asset_pipeline_e2e' && pipelineBlenderType === 'rig_retargeting')) && <><label>Source Armature (optional)<input value={sourceArmature} onChange={(event) => setSourceArmature(event.target.value)} /></label><label>Target Armature (optional)<input value={targetArmature} onChange={(event) => setTargetArmature(event.target.value)} /></label><label>Bone Map JSON · source name to target name<textarea value={boneMapJson} onChange={(event) => setBoneMapJson(event.target.value)} rows={3} placeholder='{"mixamorig:Hips":"pelvis"}' /></label><label>Clip names (optional, comma-separated)<input value={retargetClipNames} onChange={(event) => setRetargetClipNames(event.target.value)} placeholder="Idle, Walk, Run, Attack" /></label><label>IK Chain Map JSON (optional)<textarea value={ikChainMapJson} onChange={(event) => setIkChainMapJson(event.target.value)} rows={3} placeholder='[{"chain_bone":"shin.L","end_bone":"foot.L","side":"L","chain_count":2}]' /></label><label><input type="checkbox" checked={footLockEnabled} onChange={(event) => setFootLockEnabled(event.target.checked)} /> Foot Locking + Visual IK Bake</label><label>Root Motion<select value={rootMotionPolicy} onChange={(event) => setRootMotionPolicy(event.target.value)}><option value="in_place">Extract to in-place</option><option value="preserve">Preserve on root bone</option><option value="extract">Separate RootMotion track</option></select></label><label>Animation FPS<select value={animationFps} onChange={(event) => setAnimationFps(event.target.value)}><option value="24">24 FPS</option><option value="30">30 FPS</option><option value="60">60 FPS</option></select></label></>}
                          {(jobType === 'facial_animation' || (jobType === 'asset_pipeline_e2e' && pipelineBlenderType === 'facial_animation')) && <><label>Face Mesh (optional)<input value={faceMesh} onChange={(event) => setFaceMesh(event.target.value)} /></label><label>Expressions (comma-separated)<input value={facialExpressions} onChange={(event) => setFacialExpressions(event.target.value)} /></label><small>Existing shape keys or CRAI_Face_* vertex groups are required.</small></>}
                          {(jobType === 'texture_atlas' || jobType === 'lod_generation' || (jobType === 'asset_pipeline_e2e' && ['texture_atlas', 'material_builder', 'lod_generation'].includes(pipelineBlenderType))) && <label>Mesh names (optional, comma-separated)<input value={meshNames} onChange={(event) => setMeshNames(event.target.value)} /></label>}
                          {jobType === 'asset_pipeline_e2e' && pipelineBlenderType === 'material_builder' && <><label>Base Color Texture · required<input value={materialBaseColor} onChange={(event) => setMaterialBaseColor(event.target.value)} placeholder="textures/basecolor.png" /></label><label>Normal Texture (optional)<input value={materialNormal} onChange={(event) => setMaterialNormal(event.target.value)} placeholder="textures/normal.png" /></label><label>Roughness Texture (optional)<input value={materialRoughness} onChange={(event) => setMaterialRoughness(event.target.value)} placeholder="textures/roughness.png" /></label><label>Metallic Texture (optional)<input value={materialMetallic} onChange={(event) => setMaterialMetallic(event.target.value)} placeholder="textures/metallic.png" /></label><label>Ambient Occlusion Texture (optional)<input value={materialAo} onChange={(event) => setMaterialAo(event.target.value)} placeholder="textures/ao.png" /></label><label>UV Mapping<select value={materialUvMode} onChange={(event) => setMaterialUvMode(event.target.value)}><option value="smart_project">Generate CRAI UV</option><option value="preserve">Preserve existing UV</option></select></label></>}
                          {(jobType === 'texture_atlas' || (jobType === 'asset_pipeline_e2e' && pipelineBlenderType === 'texture_atlas')) && <label>Atlas Resolution<select value={textureResolution} onChange={(event) => setTextureResolution(event.target.value)}><option value="512">512</option><option value="1024">1024</option><option value="2048">2048</option><option value="4096">4096</option></select></label>}
                          {(jobType === 'lod_generation' || (jobType === 'asset_pipeline_e2e' && pipelineBlenderType === 'lod_generation')) && <><label>LOD Ratios<input value={lodRatios} onChange={(event) => setLodRatios(event.target.value)} /></label><label>LOD Start Distances (m)<input value={lodDistances} onChange={(event) => setLodDistances(event.target.value)} /></label><label><input type="checkbox" checked={dropShapeKeysForLod} onChange={(event) => setDropShapeKeysForLod(event.target.checked)} /> Drop facial shape keys on LOD copies</label></>}</>
                      : (jobType === 'modular_environment' || (jobType === 'asset_pipeline_e2e' && pipelineBlenderType === 'modular_environment'))
                        ? <><label>Environment preset<select value={environmentPreset} onChange={(event) => setEnvironmentPreset(event.target.value)}><option value="laboratory">Laboratory</option><option value="corridor">Corridor</option><option value="industrial_room">Industrial Room</option></select></label><label>Width (m)<input type="number" min="3" max="30" step="0.5" value={environmentWidth} onChange={(event) => setEnvironmentWidth(event.target.value)} /></label><label>Length (m)<input type="number" min="3" max="30" step="0.5" value={environmentLength} onChange={(event) => setEnvironmentLength(event.target.value)} /></label><label>Height (m)<input type="number" min="3" max="30" step="0.5" value={environmentHeight} onChange={(event) => setEnvironmentHeight(event.target.value)} /></label><label>Bevy Physics Backend<select value={physicsBackend} onChange={(event) => setPhysicsBackend(event.target.value)}><option value="auto">Auto-detect from Cargo.lock</option><option value="rapier">bevy_rapier3d</option><option value="avian">avian3d</option></select></label></>
                      : (jobType === 'image_to_3d' || (jobType === 'asset_pipeline_e2e' && pipelineBlenderType === 'image_to_3d'))
                        ? <label>Reference image path<input value={referenceImage} onChange={(event) => setReferenceImage(event.target.value)} placeholder="references/teapot.png" /></label>
                        : jobType === 'material_builder'
                          ? <><label>Source .blend path<input value={sourceBlend} onChange={(event) => setSourceBlend(event.target.value)} placeholder="models/prop.blend" /></label><label>Mesh names (optional, comma-separated)<input value={meshNames} onChange={(event) => setMeshNames(event.target.value)} /></label><label>Base Color Texture · required<input value={materialBaseColor} onChange={(event) => setMaterialBaseColor(event.target.value)} placeholder="textures/basecolor.png" /></label><label>Normal Texture (optional)<input value={materialNormal} onChange={(event) => setMaterialNormal(event.target.value)} placeholder="textures/normal.png" /></label><label>Roughness Texture (optional)<input value={materialRoughness} onChange={(event) => setMaterialRoughness(event.target.value)} placeholder="textures/roughness.png" /></label><label>Metallic Texture (optional)<input value={materialMetallic} onChange={(event) => setMaterialMetallic(event.target.value)} placeholder="textures/metallic.png" /></label><label>Ambient Occlusion Texture (optional)<input value={materialAo} onChange={(event) => setMaterialAo(event.target.value)} placeholder="textures/ao.png" /></label><label>UV Mapping<select value={materialUvMode} onChange={(event) => setMaterialUvMode(event.target.value)}><option value="smart_project">Generate CRAI UV</option><option value="preserve">Preserve existing UV</option></select></label><small>Texture paths are relative to the registered Asset Project directory. Base Color uses sRGB; data maps use Non-Color.</small></>
                          : jobType === 'image_generation'
                          ? <><label>Image output<select value={imageKind} onChange={(event) => setImageKind(event.target.value)}><option value="concept_art">Concept Art / Reference</option><option value="texture_base_color">PBR · Base Color</option><option value="texture_normal">PBR · Normal</option><option value="texture_roughness">PBR · Roughness</option><option value="texture_metallic">PBR · Metallic</option><option value="texture_ao">PBR · Ambient Occlusion</option></select></label><label>Resolution<select value={imageResolution} onChange={(event) => setImageResolution(event.target.value)}><option value="512">512 × 512</option><option value="768">768 × 768</option><option value="1024">1024 × 1024</option></select></label><label>Negative Prompt (optional)<textarea rows={2} value={imageNegativePrompt} onChange={(event) => setImageNegativePrompt(event.target.value)} maxLength={4000} /></label><label>Seed (optional)<input type="number" min="0" step="1" value={imageSeed} onChange={(event) => setImageSeed(event.target.value)} placeholder="Job-derived seed when empty" /></label><small>Prompt is taken from the Asset Job brief. PBR images require downstream Material QA before production use.</small></>
                          : jobType === 'cargo_run'
                          ? <><label>Cargo binary name<input value={cargoBinary} onChange={(event) => setCargoBinary(event.target.value)} placeholder="teatime" /></label><label>Arguments (JSON string array)<input value={cargoArgs} onChange={(event) => setCargoArgs(event.target.value)} placeholder='["--help"]' /></label></>
                          : <p className="asset-hint">{jobType === 'cargo_test' ? 'Runs cargo test --locked --workspace.' : jobType === 'game_e2e' ? 'Runs the project-defined crai_e2e Rust integration test target. Add tests/crai_e2e.rs to a workspace member first.' : jobType === 'cargo_build' ? 'Runs cargo build --locked --workspace.' : jobType === 'npm_build' ? 'Runs npm run build with the existing lockfile and installed dependencies.' : jobType === 'npm_lint' ? 'Runs npm run lint.' : jobType === 'npm_test' ? 'Runs npm test.' : jobType === 'python_test' ? 'Runs python -m pytest -q -p no:cacheprovider.' : 'Runs the approved Cargo job.'} Project code and tests execute under the paired Asset Agent account and require explicit approval.</p>}
                  <button className="new-chat-button" onClick={() => void createJob(project)} disabled={busy || !hasControlToken || !briefs[project.id]?.trim() || !project.agent || (jobType === 'image_to_3d' && !referenceImage.trim()) || (jobType === 'image_generation' && imageSeed.trim() && (!/^\d+$/.test(imageSeed.trim()) || !Number.isSafeInteger(Number(imageSeed)))) || (jobType === 'material_builder' && (!sourceBlend.trim() || !materialBaseColor.trim())) || (['animation_authoring', 'rig_retargeting', 'facial_animation', 'texture_atlas', 'material_builder', 'lod_generation'].includes(jobType) && !sourceBlend.trim()) || (jobType === 'asset_pipeline_e2e' && ['animation_authoring', 'rig_retargeting', 'facial_animation', 'texture_atlas', 'material_builder', 'lod_generation'].includes(pipelineBlenderType) && !sourceBlend.trim()) || (jobType === 'cargo_run' && !cargoBinary.trim())}>작업 계획 생성</button>
                </div>
                <p>Static Prop은 고정 스크립트로 생성합니다. MPFB Humanoid는 Blender 4.2+와 MPFB Extension이 필요하며 Combat 프로필에서 콤보 공격과 방향별 피격 클립을 생성합니다. Modular Environment는 PBR 실험실·복도·산업실 모듈과 충돌 메타데이터를 생성합니다. 설치된 MPFB Asset Library의 .mhclo 경로 조각으로 의상·헤어를 장착할 수 있습니다. Image-to-3D는 Windows의 Stable Fast 3D Provider와 호환되는 Python/PyTorch/CUDA 환경 및 모델 접근 권한이 필요합니다. Image Intelligence는 별도 ComfyUI Provider와 API Workflow 설정이 필요합니다. PBR 출력은 Material Builder의 QA를 통과해야 게임에 사용할 수 있습니다. Cargo Test와 Cargo Run은 기존 Cargo.lock을 --locked로 보호하며, 프로젝트 코드를 실행하므로 별도 승인 후 실행합니다.</p>
              </div>
              <div className="asset-conversation">
                <h3>Asset Conversation</h3>
                {(conversations[project.id] ?? []).length === 0
                  ? <small>아직 작업 대화가 없습니다. 작업 지시를 등록하면 이곳에 결과와 함께 누적됩니다.</small>
                  : (conversations[project.id] ?? []).slice(-12).map((message) => (
                    <div className={`asset-conversation-message asset-conversation-${message.role}`} key={message.id}>
                      <small>{message.role} · {new Date(message.created_at_unix * 1000).toLocaleString()}</small>
                      <p>{message.content}</p>
                    </div>
                  ))}
                <div className="asset-conversation-compose">
                  <textarea
                    value={conversationDrafts[project.id] ?? ''}
                    onChange={(event) => setConversationDrafts((current) => ({ ...current, [project.id]: event.target.value }))}
                    placeholder="이 Asset Project에 남길 작업 지시나 참고 사항을 입력하세요."
                    maxLength={8000}
                    rows={3}
                    disabled={busy}
                  />
                  <button className="secondary-button" disabled={busy || !hasControlToken || !(conversationDrafts[project.id] ?? '').trim()} onClick={() => void sendConversationMessage(project)}>
                    대화에 추가
                  </button>
                </div>
              </div>
              <div className="asset-job-list"><h3>Jobs · {(jobs[project.id] ?? []).length}</h3>
                {(jobs[project.id] ?? []).length === 0 ? <small>아직 작업이 없습니다.</small> : (jobs[project.id] ?? []).map((job) => (
                  <div className="asset-job-row" key={job.id} data-asset-job-id={job.id}><div className="asset-job-info"><strong>{job.title}</strong><small>{job.job_type} · {job.status} · priority {job.priority ?? 50} · effective {job.effective_priority ?? job.priority ?? 50}{job.parent_job_id ? ` · revision #${job.revision_number ?? 1} · parent ${job.parent_job_id.slice(0, 8)}` : ''}{job.revision_child_count ? ` · ${job.revision_child_count} child revisions` : ''} · {new Date(job.created_at_unix * 1000).toLocaleString()}</small>{job.result?.output_files?.map((file) => <small key={file}>{file}</small>)}{job.promotion && <small className={job.promotion.status === 'failed' ? 'asset-error' : ''}>Promotion · {job.promotion.status} · {job.promotion.destination_relative_path}{job.promotion.error ? ` · ${job.promotion.error}` : ''}</small>}{job.result?.error && <small className="asset-error">{job.result.error}</small>}{job.result?.verification_report?.kind === 'interactive_blender_review' && <small>Blender Review launched · PID {String(job.result.verification_report.process_id ?? 'unknown')} · Source {String(job.result.verification_report.source_job_id ?? '')}</small>}{job.artifacts?.some((artifact) => artifact.filename === 'preview.png') && <img className="asset-preview" src={job.artifacts.find((artifact) => artifact.filename === 'preview.png')?.url} alt={`${job.title} preview`} />}{job.artifacts?.filter((artifact) => artifact.filename === 'generated-image.png').map((artifact) => <button className="asset-download" type="button" key={artifact.filename} onClick={() => void downloadArtifact(artifact)}>Download Generated Image · {(artifact.size_bytes / 1024 / 1024).toFixed(1)} MB</button>)}{job.artifacts?.filter((artifact) => artifact.filename === 'image-generation-report.json').map((artifact) => <button className="asset-download" type="button" key={artifact.filename} onClick={() => void downloadArtifact(artifact)}>Download Image Generation Report</button>)}{job.artifacts?.filter((artifact) => artifact.filename === 'asset.glb').map((artifact) => <button className="asset-download" type="button" key={artifact.filename} onClick={() => void downloadArtifact(artifact)}>Download GLB · {(artifact.size_bytes / 1024 / 1024).toFixed(1)} MB</button>)}{job.artifacts?.filter((artifact) => artifact.filename === 'quality-report.json').map((artifact) => <button className="asset-download" type="button" key={artifact.filename} onClick={() => void downloadArtifact(artifact)}>Download QA Report</button>)}{job.artifacts?.filter((artifact) => artifact.filename === 'vision-report.json').map((artifact) => <button className="asset-download" type="button" key={artifact.filename} onClick={() => void downloadArtifact(artifact)}>Download Vision QA Report</button>)}{job.artifacts?.filter((artifact) => artifact.filename === 'bevy-reload-report.json').map((artifact) => <button className="asset-download" type="button" key={artifact.filename} onClick={() => void downloadArtifact(artifact)}>Download Bevy Reload Report</button>)}{job.artifacts?.filter((artifact) => artifact.filename === 'cargo-test-report.json' || artifact.filename === 'cargo-run-report.json' || artifact.filename === 'toolchain-report.json').map((artifact) => <button className="asset-download" type="button" key={artifact.filename} onClick={() => void downloadArtifact(artifact)}>Download Cargo Report · {artifact.filename}</button>)}</div>{job.status === 'succeeded' && job.artifacts?.some((artifact) => artifact.filename === 'asset.blend') && <button className="secondary-button" disabled={busy || !hasControlToken || project.agent?.status !== 'online'} onClick={() => void createBlenderInteractiveReview(project, job)}>Open in Blender</button>}{job.status === 'succeeded' && job.result?.output_files?.some((file) => file.toLowerCase().endsWith('asset.glb')) && <button className="secondary-button" disabled={busy || !hasControlToken} onClick={() => void createBevyReloadCheck(project, job)}>Bevy Reload Check</button>}{job.status === 'succeeded' && job.result?.output_files?.some((file) => file.toLowerCase().endsWith('asset.glb')) && project.target_project_id && <button className="secondary-button" disabled={busy || !hasControlToken || !project.game_project_directory_label || project.agent?.status !== 'online'} onClick={() => void promoteAsset(project, job)}>Promote to Game Project</button>}{job.status === 'succeeded' && job.artifacts?.some((artifact) => artifact.filename === 'asset.glb') && <button className="secondary-button" disabled={busy || !hasControlToken} onClick={() => void createAssetRevision(project, job)}>새 Revision 만들기</button>}{['awaiting_approval', 'queued'].includes(job.status) && <label className="asset-job-priority">Priority <select value={job.priority ?? 50} disabled={busy || !hasControlToken} onChange={(event) => void updatePriority(project, job, Number(event.target.value))}><option value={0}>0 · Low</option><option value={25}>25</option><option value={50}>50 · Normal</option><option value={75}>75</option><option value={100}>100 · Urgent</option></select></label>}{job.status === 'awaiting_approval' && <button className="secondary-button" disabled={busy || !hasControlToken} onClick={() => void approve(project, job)}>Approve</button>}{['awaiting_approval', 'queued', 'running'].includes(job.status) && <button className="secondary-button" disabled={busy || !hasControlToken} onClick={() => void cancelJob(project, job)}>Cancel</button>}</div>
                ))}
              </div>
              <section className="asset-archive">
                <h3>Asset Archive · {(jobs[project.id] ?? []).reduce((count, job) => count + (job.artifacts?.length ?? 0), 0)}</h3>
                {((jobs[project.id] ?? []).flatMap((job) => (job.artifacts ?? []).map((artifact) => ({ job, artifact })))).length === 0
                  ? <small>생성된 이미지, 텍스처, 모델이 아직 없습니다.</small>
                  : (jobs[project.id] ?? []).flatMap((job) => (job.artifacts ?? []).map((artifact) => ({ job, artifact }))).map(({ job, artifact }) => (
                    <div className="asset-archive-item" key={job.id + ':' + artifact.filename}>
                      <div><strong>{artifact.filename}</strong><small>{job.title} · {job.job_type} · {artifact.sha256.slice(0, 12)} · {(artifact.size_bytes / 1024 / 1024).toFixed(2)} MB</small><small>{job.result?.output_files?.find((path) => path.endsWith('/' + artifact.filename)) ?? artifact.filename}</small></div>
                      <small>{artifact.filename === 'generated-image.png' || artifact.filename === 'preview.png' ? 'Image' : ['basecolor.png', 'roughness.png', 'metallic.png', 'normal.png'].includes(artifact.filename) ? 'Texture / PBR Map' : ['asset.glb', 'asset.blend'].includes(artifact.filename) ? '3D Asset' : 'Report / Metadata'}</small>
                      <button className="asset-download" type="button" onClick={() => void downloadArtifact(artifact)}>Download</button>
                    </div>
                  ))}
              </section>
            </article>
          ))}
        </div>
      )}
    </section>
  )
}
