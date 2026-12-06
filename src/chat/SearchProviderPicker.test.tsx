import { fireEvent, render, screen, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import type { WebSearchConfig } from '../api/tauri'
import { i18n } from '../components/i18n'
import { SearchProviderPicker } from './SearchProviderPicker'

const t = i18n.zh

/** 只给测试需要的字段值；`isProviderConfigured` 只认 key / 实例地址。 */
function config(overrides: Partial<WebSearchConfig> = {}): WebSearchConfig {
  return {
    enabled: true,
    provider: 'tavily',
    tavilyApiKey: '',
    exaApiKey: '',
    maxResults: 5,
    searchDepth: 'basic',
    ...overrides,
  }
}

function trigger(): HTMLElement {
  return screen.getByRole('button', { name: t.chatSearchProvider })
}

function group(name: string): HTMLElement {
  return within(screen.getByRole('listbox')).getByRole('group', { name })
}

function optionLabels(scope: HTMLElement): string[] {
  return within(scope).getAllByRole('option').map((row) => row.textContent ?? '')
}

describe('SearchProviderPicker', () => {
  it('默认显示设置里的默认搜索源，会话覆盖优先', () => {
    const { rerender } = render(
      <SearchProviderPicker webSearch={config({ provider: 'exa', exaApiKey: 'exa-key', tavilyApiKey: 'tvly' })} />,
    )
    expect(trigger()).toHaveTextContent('Exa')

    rerender(
      <SearchProviderPicker
        webSearch={config({ provider: 'exa', exaApiKey: 'exa-key', tavilyApiKey: 'tvly' })}
        override={{ provider: 'tavily' }}
      />,
    )
    expect(trigger()).toHaveTextContent('Tavily')
  })

  it('打开后只列已配置的搜索源，并额外给出 Fetch 组', () => {
    render(<SearchProviderPicker webSearch={config({ tavilyApiKey: 'tvly', exaApiKey: 'exa-key' })} />)
    fireEvent.click(trigger())

    // Keenable 是免密钥公共端点，永远算「已配置」。
    expect(optionLabels(group(t.chatSearchProviderSearchGroup))).toEqual(['Tavily', 'Exa', 'Keenable'])
    // 「跟随搜索源」+ 支持 fetch 且已配置的源（Brave / Serper 未配置，不该出现）。
    expect(optionLabels(group(t.chatSearchProviderFetchGroup)))
      .toEqual([t.chatSearchProviderDefaultFetch, 'Tavily', 'Exa'])
    expect(within(screen.getByRole('listbox')).queryByText('Serper')).toBeNull()
  })

  it('选搜索源时带上当前 Fetch 选择，再点当前项取消覆盖', () => {
    const onSelect = vi.fn()
    render(
      <SearchProviderPicker
        webSearch={config({ tavilyApiKey: 'tvly', exaApiKey: 'exa-key', serperApiKey: 'serper-key' })}
        override={{ provider: 'tavily', fetchProvider: 'serper' }}
        onSelect={onSelect}
      />,
    )
    fireEvent.click(trigger())
    fireEvent.click(within(group(t.chatSearchProviderSearchGroup)).getByRole('option', { name: 'Exa' }))
    expect(onSelect).toHaveBeenLastCalledWith({ provider: 'exa', fetchProvider: 'serper' })

    // 菜单选完即关，重新打开再点当前覆盖项。
    fireEvent.click(trigger())
    fireEvent.click(within(group(t.chatSearchProviderSearchGroup)).getByRole('option', { name: 'Tavily' }))
    expect(onSelect).toHaveBeenLastCalledWith({ fetchProvider: 'serper' })
  })

  it('选 Fetch 源只改 fetchProvider，选「跟随搜索源」把它清掉', () => {
    const onSelect = vi.fn()
    render(
      <SearchProviderPicker
        webSearch={config({ tavilyApiKey: 'tvly', exaApiKey: 'exa-key' })}
        override={{ provider: 'tavily' }}
        onSelect={onSelect}
      />,
    )
    fireEvent.click(trigger())
    fireEvent.click(within(group(t.chatSearchProviderFetchGroup)).getByRole('option', { name: 'Exa' }))
    expect(onSelect).toHaveBeenLastCalledWith({ provider: 'tavily', fetchProvider: 'exa' })

    fireEvent.click(trigger())
    fireEvent.click(within(group(t.chatSearchProviderFetchGroup))
      .getByRole('option', { name: t.chatSearchProviderDefaultFetch }))
    expect(onSelect).toHaveBeenLastCalledWith({ provider: 'tavily' })
  })

  it('底部「跟随设置默认」清掉整份覆盖', () => {
    const onSelect = vi.fn()
    render(
      <SearchProviderPicker
        webSearch={config({ tavilyApiKey: 'tvly' })}
        override={{ provider: 'tavily', fetchProvider: 'tavily' }}
        onSelect={onSelect}
      />,
    )
    fireEvent.click(trigger())
    fireEvent.click(screen.getByRole('option', { name: t.chatSearchProviderFollowSettings }))
    expect(onSelect).toHaveBeenCalledWith({})
  })

  it('拿不到搜索设置时按钮仍在，列表给提示行', () => {
    render(<SearchProviderPicker />)
    fireEvent.click(trigger())
    expect(screen.getByText(t.chatSearchProviderNoneConfigured)).toBeVisible()
    expect(screen.queryAllByRole('option')).toHaveLength(0)
  })

  it('Esc 关闭列表并把焦点还给触发按钮', () => {
    render(<SearchProviderPicker webSearch={config({ tavilyApiKey: 'tvly' })} />)
    const button = trigger()
    button.focus()
    fireEvent.click(button)
    expect(screen.getByRole('listbox')).toBeVisible()
    const selected = within(group(t.chatSearchProviderSearchGroup)).getByRole('option', { name: 'Tavily' })
    selected.focus()
    fireEvent.keyDown(window, { key: 'Escape' })
    expect(screen.queryByRole('listbox')).toBeNull()
    expect(button).toHaveFocus()
  })
})
