import { useEffect, useState } from 'react'

type VisionResponse = {
  status: string
  model_id: string
  asset_name: string
  analysis: unknown
}

function readDataUrl(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader()
    reader.onerror = () => reject(new Error('이미지 파일을 읽지 못했습니다.'))
    reader.onload = () => {
      if (typeof reader.result === 'string') resolve(reader.result)
      else reject(new Error('이미지 인코딩 결과가 올바르지 않습니다.'))
    }
    reader.readAsDataURL(file)
  })
}

export default function AssetVisionInspection() {
  const [file, setFile] = useState<File | null>(null)
  const [prompt, setPrompt] = useState('실루엣, 비율, 형태적 결함, 재질 표현, 텍스처의 눈에 띄는 문제와 개선 방향을 평가해줘.')
  const [previewUrl, setPreviewUrl] = useState<string | null>(null)
  const [analysis, setAnalysis] = useState('')
  const [modelId, setModelId] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')

  useEffect(() => {
    return () => {
      if (previewUrl) URL.revokeObjectURL(previewUrl)
    }
  }, [previewUrl])

  async function inspect() {
    if (!file) {
      setError('먼저 렌더링 이미지 또는 Texture 이미지를 선택하세요.')
      return
    }
    if (file.size > 8 * 1024 * 1024) {
      setError('이미지 크기는 8 MiB 이하여야 합니다.')
      return
    }
    if (!['image/png', 'image/jpeg', 'image/webp'].includes(file.type)) {
      setError('PNG, JPEG, WebP 이미지만 지원합니다.')
      return
    }

    setBusy(true)
    setError('')
    setAnalysis('')
    try {
      const dataUrl = await readDataUrl(file)
      const imageBase64 = dataUrl.slice(dataUrl.indexOf(',') + 1)
      const response = await fetch('/api/asset/vision/analyze', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
        body: JSON.stringify({
          image_base64: imageBase64,
          mime_type: file.type,
          asset_name: file.name,
          prompt,
        }),
      })
      const body = await response.json() as VisionResponse & { error?: string; details?: string }
      if (!response.ok) {
        const message = body.error ?? 'Vision 분석 실패'
        throw new Error(body.details ? message + ': ' + body.details : message + ' (HTTP ' + response.status + ')')
      }
      setModelId(body.model_id)
      setAnalysis(typeof body.analysis === 'string' ? body.analysis : JSON.stringify(body.analysis, null, 2) ?? String(body.analysis))
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : 'Vision 분석에 실패했습니다.')
    } finally {
      setBusy(false)
    }
  }

  return (
    <section className="asset-vision-panel" aria-label="Asset Vision Inspection">
      <div className="asset-vision-heading">
        <div>
          <span className="welcome-eyebrow">VISION QUALITY REVIEW</span>
          <h2>시각적 Asset 검사</h2>
          <p>Blender Render 또는 Texture 이미지를 Vision Runtime으로 분석합니다. 숨겨진 Mesh·UV·Rig 데이터는 기존 기술 QA가 검사합니다.</p>
        </div>
        <span className="asset-vision-model">Qwen4 Unified Runtime</span>
      </div>
      <div className="asset-vision-controls">
        <label className="asset-vision-file">
          검사 이미지
          <input
            type="file"
            accept="image/png,image/jpeg,image/webp"
            onChange={(event) => {
              const nextFile = event.target.files?.[0] ?? null
              setFile(nextFile)
              setPreviewUrl(nextFile ? URL.createObjectURL(nextFile) : null)
              setAnalysis('')
              setError('')
            }}
          />
        </label>
        <label>
          검사 지시
          <textarea rows={2} value={prompt} maxLength={4000} onChange={(event) => setPrompt(event.target.value)} />
        </label>
        <button className="new-chat-button" type="button" disabled={busy || !file || !prompt.trim()} onClick={() => void inspect()}>
          {busy ? 'Vision 분석 중…' : '이미지 분석'}
        </button>
      </div>
      {previewUrl && <img className="asset-vision-preview" src={previewUrl} alt="선택한 Asset 검사 이미지" />}
      {error && <div className="project-notice" role="alert">{error}</div>}
      {analysis && (
        <div className="asset-vision-result">
          <div className="asset-vision-result-heading">
            <strong>분석 결과</strong>
            <span>{modelId}</span>
          </div>
          <pre>{analysis}</pre>
        </div>
      )}
    </section>
  )
}
