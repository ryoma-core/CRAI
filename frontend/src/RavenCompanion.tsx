import type { ReactNode } from 'react'

type Activity = { title: string; detail: string; phase: string } | null
type CompanionState = 'idle' | 'working' | 'thinking' | 'error'

type Props = {
  state: CompanionState
  activity: Activity
}

const dialogue: Record<CompanionState, string> = {
  idle: '다음 도전은 뭐지?',
  working: '작업 중이야. 흐름은 내가 보고 있어.',
  thinking: '잠깐만. 연산에 집중하는 중.',
  error: '잠깐, 문제가 생겼어. 오른쪽 상태를 확인해 봐.',
}

function CrowMark() {
  return (
    <svg className="raven-art" viewBox="0 0 120 112" role="img" aria-label="RAVEN-01 까마귀">
      <path className="raven-tail" d="M35 73 12 93l34-8 11 17 7-22" />
      <path className="raven-body" d="M30 65c0-24 17-43 42-43 18 0 32 12 34 29 2 17-9 34-28 39-20 5-48-4-48-25Z" />
      <path className="raven-wing" d="M36 65c13-19 31-25 54-18-5 21-20 34-43 35-8-3-12-8-11-17Z" />
      <path className="raven-head" d="M42 36c1-18 14-29 29-27 16 2 25 16 20 31-4 13-17 20-31 16-12-4-19-10-18-20Z" />
      <path className="raven-beak" d="m87 35 27 8-25 8-8-7Z" />
      <ellipse className="raven-eye" cx="77" cy="31" rx="3.5" ry="4.5" />
      <path className="raven-foot" d="m52 88-4 12m4-5-9 3m9-3 7 4m15-12-2 12m2-5-8 3m8-3 7 4" />
      <path className="raven-highlight" d="M54 18c5-5 12-7 18-5" />
    </svg>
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
          <span>THE LITTLE ENGINEER</span>
        </div>
        <p>{dialogue[state]}</p>
        {activity && <small>{activity.phase} · {activity.title}</small>}
      </div>
    </section>
  )
}
