import { describe, expect, it } from 'vitest'
import {
  formatMcpServerName,
  formatMcpSubtitle,
  formatMcpToolLabel,
  mcpArgumentEntries,
  parseMcpToolCall,
  summarizeMcpArguments,
  unwrapMcpResultText,
} from './mcpToolDisplay'
import type { ToolCallRecord } from './types'

function call(partial: Partial<ToolCallRecord>): ToolCallRecord {
  return {
    id: 'tc-1',
    name: 'tool',
    ...partial,
  }
}

describe('parseMcpToolCall', () => {
  it('unwraps Codex app wrapper prefixes (codex_apps) to the real integration', () => {
    const parsed = parseMcpToolCall(call({
      name: 'mcp__codex_apps__github.search_branches',
      source: 'external_cli',
    }))
    expect(parsed).toEqual({
      serverKey: 'github',
      serverDisplayName: 'GitHub',
      toolName: 'search_branches',
      rawName: 'mcp__codex_apps__github.search_branches',
    })
    expect(formatMcpToolLabel(parsed!)).toBe('GitHub · search_branches')
    expect(formatMcpSubtitle(parsed!)).toBe('MCP · GitHub · search_branches')
  })

  it('parses Codex multi-word app integrations and standalone servers', () => {
    expect(parseMcpToolCall(call({
      name: 'mcp__codex_apps__google_drive.list_files',
      source: 'external_cli',
    }))).toMatchObject({
      serverKey: 'google_drive',
      serverDisplayName: 'Google Drive',
      toolName: 'list_files',
    })

    expect(parseMcpToolCall(call({
      name: 'mcp__context7__query-docs',
      source: 'external_cli',
    }))).toMatchObject({
      serverKey: 'context7',
      serverDisplayName: 'Context7',
      toolName: 'query-docs',
    })
  })

  it('unwraps Claude Code claude_ai_* and plugin_*_* MCP server prefixes and redundant tool prefixes', () => {
    expect(parseMcpToolCall(call({
      name: 'mcp__claude_ai_Linear__list_issues',
      source: 'external_cli',
    }))).toMatchObject({
      serverKey: 'linear',
      serverDisplayName: 'Linear',
      toolName: 'list_issues',
    })

    expect(parseMcpToolCall(call({
      name: 'mcp__claude_ai_Notion__notion-search',
      source: 'external_cli',
    }))).toMatchObject({
      serverKey: 'notion',
      serverDisplayName: 'Notion',
      toolName: 'search',
    })

    expect(parseMcpToolCall(call({
      name: 'mcp__plugin_figma_figma__get_design_context',
      source: 'external_cli',
    }))).toMatchObject({
      serverKey: 'figma',
      serverDisplayName: 'Figma',
      toolName: 'get_design_context',
    })
  })

  it('parses single-underscore Antigravity/Gemini MCP names and ACP metadata', () => {
    expect(parseMcpToolCall(call({
      name: 'mcp_github_search_branches',
      source: 'external_cli',
    }))).toMatchObject({
      serverKey: 'github',
      serverDisplayName: 'GitHub',
      toolName: 'search_branches',
    })

    expect(parseMcpToolCall(call({
      name: 'Run mcp_chrome-devtools_click',
      source: 'external_cli',
    }))).toMatchObject({
      serverKey: 'chrome-devtools',
      serverDisplayName: 'Chrome DevTools',
      toolName: 'click',
    })

    expect(parseMcpToolCall(call({
      name: 'search_docs',
      source: 'external_cli',
      structured_content: {
        sessionUpdate: 'tool_call',
        _meta: {
          'gemini-cli': {
            mcp: { serverName: 'context7', toolName: 'query-docs' },
          },
        },
      },
    }))).toMatchObject({
      serverKey: 'context7',
      serverDisplayName: 'Context7',
      toolName: 'query-docs',
    })
  })

  it('parses Grok MCP rawOutput / x.ai/tool metadata and generic ACP is_mcp_tool_call', () => {
    expect(parseMcpToolCall(call({
      name: 'github',
      source: 'external_cli',
      structured_content: {
        sessionUpdate: 'tool_call_update',
        rawOutput: {
          type: 'MCP',
          server_name: 'github',
          tool_name: 'search_branches',
        },
      },
    }))).toMatchObject({
      serverKey: 'github',
      serverDisplayName: 'GitHub',
      toolName: 'search_branches',
    })

    expect(parseMcpToolCall(call({
      name: 'query_issues',
      source: 'external_cli',
      structured_content: {
        sessionUpdate: 'tool_call',
        _meta: {
          'x.ai/tool': { namespace: 'linear', name: 'list_issues' },
        },
      },
    }))).toMatchObject({
      serverKey: 'linear',
      serverDisplayName: 'Linear',
      toolName: 'list_issues',
    })

    // Built-in Grok namespace must not be treated as MCP
    expect(parseMcpToolCall(call({
      name: 'read_file',
      source: 'external_cli',
      structured_content: {
        sessionUpdate: 'tool_call',
        _meta: {
          'x.ai/tool': { namespace: 'grok_build', name: 'read_file' },
        },
      },
    }))).toBeNull()

    expect(parseMcpToolCall(call({
      name: 'custom_lookup',
      source: 'external_cli',
      structured_content: {
        sessionUpdate: 'tool_call',
        _meta: { is_mcp_tool_call: true },
      },
    }))).toEqual({
      serverKey: '',
      serverDisplayName: '',
      toolName: 'custom_lookup',
      rawName: 'custom_lookup',
    })
  })

  it('resolves Kivio Agent hashed server wire IDs to configured server names and preserves tool case', () => {
    const serverNames = new Map([['company-wiki-mcp-server-01', '公司文档']])
    const parsed = parseMcpToolCall(
      call({
        name: 'mcp__a1b2c3d4__searchPages',
        source: 'mcp',
        server_id: 'company-wiki-mcp-server-01',
      }),
      serverNames,
    )
    expect(parsed).toEqual({
      serverKey: '公司文档',
      serverDisplayName: '公司文档',
      toolName: 'searchPages',
      rawName: 'mcp__a1b2c3d4__searchPages',
    })
    expect(formatMcpToolLabel(parsed!)).toBe('公司文档 · searchPages')
  })

  it('ignores native, skill, mixer, and first-party Kivio-server tools', () => {
    expect(parseMcpToolCall(call({ name: 'read_file', source: 'native' }))).toBeNull()
    expect(parseMcpToolCall(call({ name: 'skill_activate', source: 'skill' }))).toBeNull()
    expect(parseMcpToolCall(call({ name: 'mixer_vision', source: 'mixer' }))).toBeNull()
    expect(parseMcpToolCall(call({ name: 'mcp__Kivio-server__html_render', source: 'external_cli' }))).toBeNull()
    expect(parseMcpToolCall(call({ name: 'mcp__kivio__tool_call', source: 'external_cli' }))).toBeNull()
    expect(parseMcpToolCall(call({ name: 'search', source: 'mcp', server_name: 'Kivio-server' }))).toBeNull()
    expect(parseMcpToolCall(call({ name: 'bash', source: 'external_cli' }))).toBeNull()
  })
})

describe('formatMcpServerName', () => {
  it('formats known integrations, custom names, and strips trailing -mcp/-server suffixes', () => {
    expect(formatMcpServerName('github-mcp')).toBe('GitHub')
    expect(formatMcpServerName('notion_server')).toBe('Notion')
    expect(formatMcpServerName('my-custom-mcp')).toBe('My Custom')
    expect(formatMcpServerName('OfficeCLI')).toBe('OfficeCLI')
    expect(formatMcpServerName('公司知识库')).toBe('公司知识库')
  })
})

describe('summarizeMcpArguments', () => {
  it('formats repository coordinates and search query while omitting pagination noise', () => {
    expect(summarizeMcpArguments({
      owner: 'ZMGID',
      page_size: 3,
      query: 'main',
      repo_name: 'eastforce-web',
    })).toBe('ZMGID/eastforce-web · main')

    expect(summarizeMcpArguments({
      owner: 'ZMGID',
      repo: 'Kivio',
      pull_number: 128,
      per_page: 20,
    })).toBe('ZMGID/Kivio#128')
  })

  it('skips sensitive keys, returns empty string for empty objects, and falls back to readable pairs', () => {
    expect(summarizeMcpArguments({})).toBe('')
    expect(summarizeMcpArguments({ api_key: 'sk-secret', limit: 10 })).toBe('')
    expect(summarizeMcpArguments({ region: 'us-east-1', cluster: 'prod-1', page: 1 })).toBe('region: us-east-1 · cluster: prod-1')
    expect(summarizeMcpArguments({ q: 'kivio' })).toBe('kivio')
  })
})

describe('mcpArgumentEntries & unwrapMcpResultText', () => {
  it('formats structured entries and unwraps MCP wire result envelopes', () => {
    expect(mcpArgumentEntries({
      owner: 'ZMGID',
      page_size: 3,
      filters: { state: 'open' },
    })).toEqual([
      { key: 'owner', value: 'ZMGID', multiline: false },
      { key: 'page_size', value: '3', multiline: false },
      { key: 'filters', value: '{\n  "state": "open"\n}', multiline: true },
    ])

    expect(unwrapMcpResultText(JSON.stringify({
      content: [
        { type: 'text', text: 'main\ndev\nrelease' },
      ],
    }))).toBe('main\ndev\nrelease')

    expect(unwrapMcpResultText('plain text output')).toBeUndefined()
  })
})
