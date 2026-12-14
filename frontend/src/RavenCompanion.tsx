import type { ReactNode } from 'react'
import ravenPortrait from './assets/crai/raven-01.webp'

type Activity = { title: string; detail: string; phase: string } | null
type CompanionState = 'idle' | 'working' | 'thinking' | 'error'

type Props = {
  state: CompanionState
  activity: Activity
}

const dialogue: Record<CompanionState, string> = {
  idle: '다음 도전 과제는 뭐야?',
  working: '작업 중이야. 진행 상황을 살피고 있어.',
  thinking: '잠깐만. 계산에 집중하고 있어.',
  error: '문제가 발생했어. 작업 상태를 확인해 줘.',
}

function CrowMark() {
  return (
    <img
      className="raven-art"
      src={ravenPortrait}
      alt="RAVEN-01 까마귀"
      width={256}
      height={256}
      decoding="async"
      draggable={false}
    />
  )
}

export default function RavenCompanion({ state, activity }: Props): ReactNode {
  return (
    <section className={`raven-companion raven-${state}`} aria-label="RAVEN-01 Companion">
      <div className="raven-stage">
        <span className="raven-orbit raven-orbit-one" />
        <span className="raven-orbit raven-orbit-two" />
        <CrowMark />
        <span className="raven-status-dot" />
      </div>
      <div className="raven-copy">
        <div className="raven-name-row">
          <strong>RAVEN-01</strong>
          <span>작은 엔지니어</span>
        </div>
        <p>{dialogue[state]}</p>
        {activity && <small>{activity.phase} · {activity.title}</small>}
      </div>
    </section>
  )
}
