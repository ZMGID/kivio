/** Encode a string value or quoted key for the CLI preset editors. */
export function tomlString(value: string): string {
  return JSON.stringify(value)
}

export function escapeTomlKey(key: string): string {
  return /^[A-Za-z_][A-Za-z0-9_]*$/.test(key) ? key : tomlString(key)
}

function scanTomlLine(line: string, quote = '', depth = 0) {
  for (let i = 0; i < line.length; i++) {
    const char = line[i]
    if (quote) {
      if (quote[0] === '"' && char === '\\') i++
      else if (line.startsWith(quote, i)) {
        i += quote.length - 1
        if (quote.length === 3) {
          while (line[i + 1] === char) i++
        }
        quote = ''
      }
    } else if (char === '"' || char === "'") {
      const triple = char.repeat(3)
      quote = line.startsWith(triple, i) ? triple : char
      i += quote.length - 1
    } else if (char === '#') {
      return { content: line.slice(0, i), quote, depth }
    } else if (char === '[' || char === '{') depth++
    else if (char === ']' || char === '}') depth = Math.max(0, depth - 1)
  }
  return { content: line, quote, depth }
}

export function stripTomlLineComment(line: string): string {
  return scanTomlLine(line).content
}

// Only complete statements can be table headers or preset fields. The raw
// statement stays available for rewriting other sections without editing its values.
function* presetTomlStatements(text: string): Generator<{ raw: string; content?: string }> {
  let quote = ''
  let depth = 0
  let raw: string[] = []
  let contents: string[] = []
  for (const [rawLine] of text.matchAll(/[^\n]*(?:\n|$)/g)) {
    const line = scanTomlLine(rawLine.replace(/\r?\n$/, ''), quote, depth)
    quote = line.quote
    depth = line.depth
    raw.push(rawLine)
    contents.push(line.content)
    if (quote.length === 3 || (!quote && depth > 0)) continue
    yield { raw: raw.join(''), content: quote ? undefined : contents.join('\n') }
    quote = ''
    depth = 0
    raw = []
    contents = []
  }
  if (raw.length) yield { raw: raw.join('') }
}

type TomlTableHeader = { keys: string[]; array: boolean }

function tableHeader(content: string): TomlTableHeader | undefined {
  if (!content.startsWith('[') || !content.endsWith(']')) return undefined
  const array = content.startsWith('[[') && content.endsWith(']]')
  const brackets = array ? 2 : 1
  const source = content.slice(brackets, -brackets)
  const segment = /[\t ]*("(?:[^"\\]|\\.)*"|'[^']*'|[A-Za-z0-9_-]+)[\t ]*(\.|$)/gy
  const keys: string[] = []
  while (segment.lastIndex < source.length) {
    const match = segment.exec(source)
    if (!match || (match[2] && segment.lastIndex === source.length)) return undefined
    keys.push(unquoteToml(match[1]))
  }
  return keys.length ? { keys, array } : undefined
}

export function presetTomlSections(text: string) {
  const sections: { header?: TomlTableHeader; rawHeader: string; body: string }[] = []
  let header: TomlTableHeader | undefined
  let rawHeader = ''
  let body: string[] = []
  let complete = true
  for (const { raw, content } of presetTomlStatements(text)) {
    if (content === undefined) complete = false
    const nextHeader = content === undefined ? undefined : tableHeader(content.trim())
    if (nextHeader) {
      sections.push({ header, rawHeader, body: body.join('') })
      header = nextHeader
      rawHeader = raw
      body = []
    } else {
      body.push(raw)
    }
  }
  sections.push({ header, rawHeader, body: body.join('') })
  return { sections, complete }
}

function unquoteToml(value: string): string {
  const trimmed = value.trim()
  const quote = trimmed[0]
  if ((quote !== '"' && quote !== "'") || !trimmed.endsWith(quote)) return trimmed
  const delimiter = trimmed.startsWith(quote.repeat(3)) ? 3 : 1
  const content = trimmed.slice(delimiter, -delimiter)
  const inner = delimiter === 3 ? content.replace(/^\n/, '') : content
  if (quote === "'") return inner
  return inner.replace(/\\(?:[ \t]*\n\s*|U[\dA-Fa-f]{8}|u[\dA-Fa-f]{4}|[btnfr"\\])/g, (escape) => {
    if (escape.includes('\n')) return ''
    if (escape[1] === 'U') {
      const codePoint = Number.parseInt(escape.slice(2), 16)
      return codePoint <= 0x10ffff ? String.fromCodePoint(codePoint) : escape
    }
    return JSON.parse('"' + escape + '"') as string
  })
}

export function readTomlField(section: string, key: string): string {
  const re = new RegExp(`^[\\t ]*${key}[\\t ]*=[\\t ]*([\\s\\S]*)$`, 'i')
  for (const { content } of presetTomlStatements(section)) {
    const match = content?.match(re)
    if (match) return unquoteToml(match[1] ?? '')
  }
  return ''
}

export function presetTableKey(header: TomlTableHeader | undefined, table: string): string | undefined {
  return header && !header.array && header.keys.length === 2 && header.keys[0] === table
    ? header.keys[1] : undefined
}
