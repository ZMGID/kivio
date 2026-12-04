/** Single-line fields and table keys used by the CLI preset editors. */
export function tomlString(value: string): string {
  return JSON.stringify(value)
}

export function escapeTomlKey(key: string): string {
  return /^[A-Za-z_][A-Za-z0-9_]*$/.test(key) ? key : tomlString(key)
}

// A hash inside a TOML basic or literal string belongs to the value.
function lineContent(line: string): string {
  let quote = ''
  for (let i = 0; i < line.length; i++) {
    const char = line[i]
    if (quote === '"' && char === '\\') i++
    else if (quote) {
      if (char === quote) quote = ''
    } else if (char === '"' || char === "'") quote = char
    else if (char === '#') return line.slice(0, i)
  }
  return line
}

export function presetTomlSections(text: string) {
  const sections: { header: string; rawHeader: string; body: string }[] = []
  let header = ''
  let rawHeader = ''
  let body: string[] = []
  for (const line of text.split(/\r?\n/)) {
    const content = line.trimStart().startsWith('[') ? lineContent(line).trim() : ''
    if (content.startsWith('[') && content.endsWith(']')) {
      sections.push({ header, rawHeader, body: body.join('\n') })
      header = content.slice(1, -1)
      rawHeader = line
      body = []
    } else {
      body.push(line)
    }
  }
  sections.push({ header, rawHeader, body: body.join('\n') })
  return sections
}

function unquoteToml(value: string): string {
  const trimmed = value.trim()
  if (
    (trimmed.startsWith('"') && trimmed.endsWith('"'))
    || (trimmed.startsWith("'") && trimmed.endsWith("'"))
  ) {
    try {
      // JSON 双引号串可直接 parse；单引号简单去壳。
      if (trimmed.startsWith('"')) return JSON.parse(trimmed) as string
      return trimmed.slice(1, -1)
    } catch {
      return trimmed.slice(1, -1)
    }
  }
  return trimmed
}

export function readTomlField(section: string, key: string): string {
  const re = new RegExp(`^[\\t ]*${key}[\\t ]*=[\\t ]*([^\\r\\n]*)`, 'im')
  const match = section.match(re)
  if (!match) return ''
  return unquoteToml(lineContent(match[1] ?? ''))
}

/** Decode the portion after the table name in a CLI preset's single-key tables. */
export function presetTableKey(header: string, table: string): string | undefined {
  return header.startsWith(table + '.') ? unquoteToml(header.slice(table.length + 1)) : undefined
}
