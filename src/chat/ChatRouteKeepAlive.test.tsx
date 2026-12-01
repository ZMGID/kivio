import { render } from '@testing-library/react'
import { describe, expect, it } from 'vitest'
import { ChatRouteKeepAlive } from './ChatRouteKeepAlive'
import indexStyles from '../index.css?inline'
import chatStyles from '../styles/chat-01-main.css?inline'

describe('ChatRouteKeepAlive', () => {
  it('releases the settings page immediately when releaseSettings is true', () => {
    const { rerender, queryByTestId } = render(
      <ChatRouteKeepAlive activeKey="settings"><section data-testid="settings">settings</section></ChatRouteKeepAlive>,
    )
    rerender(<ChatRouteKeepAlive activeKey="conversation" releaseSettings><main>chat</main></ChatRouteKeepAlive>)
    expect(queryByTestId('settings')).toBeNull()
  })

  it('preserves the settings draft when external navigation bypasses the save gate', () => {
    const { rerender, getByTestId } = render(
      <ChatRouteKeepAlive activeKey="settings"><input data-testid="draft" defaultValue="unsaved" /></ChatRouteKeepAlive>,
    )
    const draft = getByTestId('draft')
    rerender(<ChatRouteKeepAlive activeKey="conversation"><main>chat</main></ChatRouteKeepAlive>)
    expect(draft).toBeInTheDocument()
    expect(draft).toHaveValue('unsaved')
    rerender(<ChatRouteKeepAlive activeKey="settings"><input data-testid="draft" defaultValue="saved" /></ChatRouteKeepAlive>)
    expect(getByTestId('draft')).toBe(draft)
    expect(draft).toHaveValue('unsaved')
  })

  it('页面透明入场时，常驻阅读底色不会随路由消失', () => {
    const stylesheet = document.createElement('style')
    // jsdom 不解析 CSS 自定义属性；只替换色板值，仍加载真实样式规则。
    stylesheet.textContent = chatStyles.split('var(--theme-surface)').join('#faf9f5')
    document.head.append(stylesheet)
    try {
      const { container, rerender } = render(
        <ChatRouteKeepAlive activeKey="conversation">
          <main style={{ opacity: 0 }}>chat entering</main>
        </ChatRouteKeepAlive>,
      )
      const surface = container.firstElementChild!
      for (const route of ['conversation', 'center', 'settings', 'conversation']) {
        rerender(
          <ChatRouteKeepAlive activeKey={route}>
            <main style={{ opacity: 0 }}>{route} entering</main>
          </ChatRouteKeepAlive>,
        )
        expect(container.firstElementChild).toBe(surface)
        expect(getComputedStyle(surface).backgroundColor).toBe('rgb(250, 249, 245)')
      }
    } finally {
      stylesheet.remove()
    }
  })

  it('半透明模式下切入设置页时，宿主层立即透明且禁掉背景色过渡，避免左边栏闪白', () => {
    const stylesheet = document.createElement('style')
    stylesheet.textContent = `${indexStyles}\n${chatStyles}`.split('var(--theme-surface)').join('#faf9f5')
    document.head.append(stylesheet)
    document.documentElement.classList.add('theme-transitions-ready')
    try {
      const { container, rerender } = render(
        <div className="chat-window-host chat-window-host--native-effect">
          <ChatRouteKeepAlive activeKey="conversation">
            <main>chat</main>
          </ChatRouteKeepAlive>
        </div>,
      )
      const surface = container.querySelector('.chat-themed-surface') as HTMLElement
      expect(getComputedStyle(surface).transition).toBe('none')

      rerender(
        <div className="chat-window-host chat-window-host--native-effect">
          <ChatRouteKeepAlive activeKey="settings">
            <section>settings loading</section>
          </ChatRouteKeepAlive>
        </div>,
      )
      expect(surface).toHaveClass('is-settings-route')
      expect(getComputedStyle(surface).transition).toBe('none')
      expect(['transparent', 'rgba(0, 0, 0, 0)']).toContain(getComputedStyle(surface).backgroundColor)
    } finally {
      document.documentElement.classList.remove('theme-transitions-ready')
      stylesheet.remove()
    }
  })

  it('切换设置页后复用原聊天 DOM 实例并标记直接切回', () => {
    const { rerender } = render(
      <ChatRouteKeepAlive activeKey="conversation">
        <main data-testid="chat-pane">chat</main>
      </ChatRouteKeepAlive>,
    )
    const firstPane = document.querySelector('[data-testid="chat-pane"]')
    expect(firstPane).not.toBeNull()

    rerender(
      <ChatRouteKeepAlive activeKey="settings">
        <section data-testid="settings-pane">settings</section>
      </ChatRouteKeepAlive>,
    )
    expect(firstPane).toBeInTheDocument()
    expect((firstPane?.parentElement as HTMLElement).hidden).toBe(true)
    expect(firstPane?.parentElement?.hasAttribute('inert')).toBe(true)

    rerender(
      <ChatRouteKeepAlive activeKey="conversation">
        <main data-testid="chat-pane">chat updated</main>
      </ChatRouteKeepAlive>,
    )
    expect(document.querySelector('[data-testid="chat-pane"]')).toBe(firstPane)
    expect((firstPane?.parentElement as HTMLElement).hidden).toBe(false)
    expect(firstPane?.parentElement).toHaveClass('chat-route-from-settings')
    expect(firstPane).toHaveTextContent('chat updated')

    rerender(
      <ChatRouteKeepAlive activeKey="center">
        <section data-testid="center-pane">center</section>
      </ChatRouteKeepAlive>,
    )
    expect(document.querySelector('[data-testid="center-pane"]')?.parentElement).not.toHaveClass('chat-route-from-settings')
  })
})
