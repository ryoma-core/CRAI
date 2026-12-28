import { Fragment, type ReactNode } from 'react'

type InlineToken = {
  type: 'text' | 'code' | 'strong' | 'em' | 'del' | 'link'
  value: string
  href?: string
}

function safeHref(value: string): string | null {
  try {
    const url = new URL(value, window.location.origin)
    return ['http:', 'https:', 'mailto:'].includes(url.protocol) ? value : null
  } catch {
    return null
  }
}

function tokenizeInline(source: string): InlineToken[] {
  const tokens: InlineToken[] = []
  const pattern = /(!?\[[^\]]*\]\([^\s)]+(?:\s+"[^"]*")?\)|\*\*[^*]+\*\*|__[^_]+__|~~[^~]+~~|\*[^*\n]+\*|_[^_\n]+_|\x60+[^\x60\n]+\x60+)/g
  let cursor = 0
  for (const match of source.matchAll(pattern)) {
    const index = match.index ?? 0
    if (index > cursor) tokens.push({ type: 'text', value: source.slice(cursor, index) })
    const raw = match[0]
    const link = raw.match(/^!?\[([^\]]*)\]\(([^\s)]+)(?:\s+"[^"]*")?\)$/)
    if (link) {
      const href = safeHref(link[2])
      tokens.push(href
        ? { type: 'link', value: link[1], href }
        : { type: 'text', value: link[1] })
    } else if (raw.startsWith('```') || raw.startsWith('`')) {
      tokens.push({ type: 'code', value: raw.replace(/^`+|`+$/g, '') })
    } else if (raw.startsWith('**') || raw.startsWith('__')) {
      tokens.push({ type: 'strong', value: raw.slice(2, -2) })
    } else if (raw.startsWith('~~')) {
      tokens.push({ type: 'del', value: raw.slice(2, -2) })
    } else {
      tokens.push({ type: 'em', value: raw.slice(1, -1) })
    }
    cursor = index + raw.length
  }
  if (cursor < source.length) tokens.push({ type: 'text', value: source.slice(cursor) })
  return tokens
}

function renderInline(source: string): ReactNode[] {
  return tokenizeInline(source).map((token, index) => {
    switch (token.type) {
      case 'code': return <code className="md-inline-code" key={index}>{token.value}</code>
      case 'strong': return <strong key={index}>{token.value}</strong>
      case 'em': return <em key={index}>{token.value}</em>
      case 'del': return <del key={index}>{token.value}</del>
      case 'link': return <a href={token.href} key={index} target="_blank" rel="noreferrer">{token.value}</a>
      default: return <Fragment key={index}>{token.value}</Fragment>
    }
  })
}

function isTableDivider(line: string): boolean {
  return /^\s*\|?\s*:?-{3,}:?\s*(\|\s*:?-{3,}:?\s*)+\|?\s*$/.test(line)
}

function splitTableRow(line: string): string[] {
  return line.trim().replace(/^\|/, '').replace(/\|$/, '').split('|').map(cell => cell.trim())
}

function isBlockStart(lines: string[], index: number): boolean {
  const line = lines[index] ?? ''
  return /^\s{0,3}(```|#{1,6}\s|>|[-*_]{3,}\s*$|[-*+]\s+|\d+[.)]\s+)/.test(line) ||
    (index + 1 < lines.length && isTableDivider(lines[index + 1]))
}

/** A deliberately safe Markdown subset: raw HTML is rendered as text, never executed. */
export default function MarkdownContent({ content }: { content: string }) {
  const normalized = content
    .replace(/\\([\\\x60*_{}\x5b\x5d()#+\-.!|>])/g, '$1')
    .replace(/\r\n?/g, '\n')
  const lines = normalized.split('\n')
  const blocks: ReactNode[] = []
  let index = 0

  while (index < lines.length) {
    const line = lines[index]
    if (!line.trim()) { index++; continue }

    const fence = line.match(/^\s{0,3}(```+|~~~+)(.*)$/)
    if (fence) {
      const marker = fence[1]
      const language = fence[2].trim().split(/\s+/)[0]
      index++
      const code: string[] = []
      while (index < lines.length && !new RegExp('^\\s{0,3}' + marker[0] + '{' + marker.length + ',}\\s*$').test(lines[index])) {
        code.push(lines[index++])
      }
      if (index < lines.length) index++
      blocks.push(<pre className="md-code-block" key={blocks.length}><code data-language={language || undefined}>{code.join('\n')}</code></pre>)
      continue
    }

    const heading = line.match(/^\s{0,3}(#{1,6})\s+(.+?)\s*#*\s*$/)
    if (heading) {
      const level = heading[1].length
      const children = renderInline(heading[2])
      const props = { key: blocks.length, className: 'md-heading' }
      if (level === 1) blocks.push(<h1 {...props}>{children}</h1>)
      else if (level === 2) blocks.push(<h2 {...props}>{children}</h2>)
      else if (level === 3) blocks.push(<h3 {...props}>{children}</h3>)
      else if (level === 4) blocks.push(<h4 {...props}>{children}</h4>)
      else if (level === 5) blocks.push(<h5 {...props}>{children}</h5>)
      else blocks.push(<h6 {...props}>{children}</h6>)
      index++
      continue
    }

    if (/^\s{0,3}([-*_])\1{2,}\s*$/.test(line)) {
      blocks.push(<hr className="md-divider" key={blocks.length} />)
      index++
      continue
    }

    if (/^\s*>/.test(line)) {
      const quote: string[] = []
      while (index < lines.length && /^\s*>/.test(lines[index])) quote.push(lines[index++].replace(/^\s*>\s?/, ''))
      blocks.push(<blockquote className="md-quote" key={blocks.length}>{renderInline(quote.join(' '))}</blockquote>)
      continue
    }

    if (index + 1 < lines.length && isTableDivider(lines[index + 1])) {
      const headers = splitTableRow(line)
      index += 2
      const rows: string[][] = []
      while (index < lines.length && lines[index].includes('|') && lines[index].trim()) rows.push(splitTableRow(lines[index++]))
      blocks.push(
        <div className="md-table-wrap" key={blocks.length}>
          <table className="md-table">
            <thead><tr>{headers.map((cell, cellIndex) => <th key={cellIndex}>{renderInline(cell)}</th>)}</tr></thead>
            <tbody>{rows.map((row, rowIndex) => <tr key={rowIndex}>{headers.map((_, cellIndex) => <td key={cellIndex}>{renderInline(row[cellIndex] ?? '')}</td>)}</tr>)}</tbody>
          </table>
        </div>,
      )
      continue
    }

    const listMatch = line.match(/^\s{0,3}([-*+] |\d+[.)] )(.*)$/)
    if (listMatch) {
      const ordered = /^\d/.test(listMatch[1])
      const items: string[] = []
      while (index < lines.length) {
        const item = lines[index].match(/^\s{0,3}([-*+] |\d+[.)] )(.*)$/)
        if (!item || /^\d/.test(item[1]) !== ordered) break
        items.push(item[2])
        index++
      }
      const children = items.map((item, itemIndex) => <li key={itemIndex}>{renderInline(item)}</li>)
      blocks.push(ordered ? <ol className="md-list" key={blocks.length}>{children}</ol> : <ul className="md-list" key={blocks.length}>{children}</ul>)
      continue
    }

    const paragraph = [line]
    index++
    while (index < lines.length && lines[index].trim() && !isBlockStart(lines, index)) paragraph.push(lines[index++])
    blocks.push(<p className="md-paragraph" key={blocks.length}>{renderInline(paragraph.join('\n').replace(/\n/g, ' '))}</p>)
  }

  return <div className="markdown-content">{blocks}</div>
}
