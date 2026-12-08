import { expect, test } from '@playwright/test'

const fixture = '/scripts/fixtures/chat-performance.html'
const viewport = '.chat-scroll-viewport'

test('keeps conversation and project shortcuts scoped to the open search', async ({ page }) => {
  await page.addInitScript(() => {
    const chats = [
      { id: 'search-first', title: '第一条搜索对话', updated_at: 2 },
      { id: 'search-second', title: '第二条搜索对话', updated_at: 1 },
    ].map(chat => ({
      ...chat, provider_id: 'demo', model: 'dev-model', agent_runtime: { kind: 'native' },
      revision: 1, created_at: 1,
      messages: [{ id: chat.id + '-message', role: 'user', content: '测试消息', timestamp: 1 }],
    }))
    localStorage.setItem('kivio-chat-dev-conversations', JSON.stringify(chats))
  })
  await page.goto('/#chat/search-first')
  const searchButton = page.getByRole('button', { name: '搜索', exact: true })
  await searchButton.focus()
  await searchButton.press('Enter')
  const dialog = page.getByRole('dialog', { name: '搜索对话' })
  const input = dialog.getByRole('combobox')
  const first = dialog.getByRole('option', { name: /第一条搜索对话/ })
  const second = dialog.getByRole('option', { name: /第二条搜索对话/ })
  await expect(first).toHaveAttribute('aria-selected', 'true')
  await expect(input).toBeFocused()
  await page.keyboard.press('Shift+Tab')
  await expect(dialog.getByRole('button', { name: '打开对话库' })).toBeFocused()
  await page.keyboard.press('Tab')
  await expect(input).toBeFocused()
  await input.press('Control+n')
  await expect(second).toHaveAttribute('aria-selected', 'true')
  await expect(page).toHaveURL(/#chat\/search-first$/)
  await input.press('Control+p')
  await expect(first).toHaveAttribute('aria-selected', 'true')
  await expect(page.getByRole('dialog')).toHaveCount(1)
  await input.fill('没有这条对话')
  await expect(dialog.getByRole('option')).toHaveCount(0)
  await input.press('Control+n')
  await input.press('Control+p')
  await expect(page.getByRole('dialog')).toHaveCount(1)
  await expect(page).toHaveURL(/#chat\/search-first$/)
  await dialog.getByText('没有匹配的对话', { exact: true }).click()
  await page.keyboard.press('Control+p')
  await expect(page.getByRole('dialog')).toHaveCount(1)
  await expect(dialog).toBeVisible()
  await page.keyboard.press('Escape')
  await expect(dialog).toBeHidden()
  await expect(searchButton).toBeFocused()
  await page.keyboard.press('Control+p')
  await expect(page.getByRole('dialog').getByText('新建项目', { exact: true }).first()).toBeVisible()
})

test('dims the conversation and closes image preview from the surrounding area', async ({ page }) => {
  await page.addInitScript(() => {
    const image = new URL('/search-icons/grok.png', location.origin)
    localStorage.setItem('kivio-chat-dev-conversations', JSON.stringify([{
      id: 'image-preview', title: '图片预览对话', created_at: 1, updated_at: 2, revision: 1,
      provider_id: 'demo', model: 'dev-model', agent_runtime: { kind: 'native' },
      messages: [
        { id: 'question', role: 'user', content: '显示一张图片', timestamp: 1 },
        { id: 'answer', role: 'assistant', content: `![示例图片](${image})`, timestamp: 2 },
      ],
    }]))
  })
  await page.goto('/#chat/image-preview')
  const thumbnail = page.getByRole('button', { name: '预览图片', exact: true })
  await thumbnail.click()

  const preview = page.getByRole('region', { name: '图片查看' })
  await preview.getByRole('img', { name: '示例图片' }).click()
  await expect(preview).toBeVisible()
  await page.getByRole('button', { name: '放大', exact: true }).click()
  const zoom = page.getByRole('button', { name: '重置缩放' })
  await expect(zoom).toHaveText('125%')
  await zoom.click()

  const bounds = await preview.boundingBox()
  await page.mouse.click(bounds.x + 8, bounds.y + bounds.height / 2)
  await expect(preview).toBeHidden()
  await expect(thumbnail).toBeVisible()

  await thumbnail.click()
  const backgroundAlpha = await preview.evaluate(element => {
    const context = document.createElement('canvas').getContext('2d')
    context.fillStyle = getComputedStyle(element).backgroundColor
    context.fillRect(0, 0, 1, 1)
    return context.getImageData(0, 0, 1, 1).data[3]
  })
  expect(backgroundAlpha).toBeGreaterThan(0)
  expect(backgroundAlpha).toBeLessThan(255)
  await page.keyboard.press('Escape')
  await expect(preview).toBeHidden()
})

test.describe('project sidebar conversation gestures', () => {
  test.beforeEach(async ({ page }) => {
    await page.addInitScript(() => {
      localStorage.setItem('kivio-chat-dev-projects', JSON.stringify([
        { id: 'gesture-project', name: '手势验收项目', created_at: 1, updated_at: 1 },
      ]))
      localStorage.setItem('kivio-chat-dev-conversations', JSON.stringify([
        { id: 'gesture-first', title: '第一条对话', updated_at: 2 },
        { id: 'gesture-second', title: '第二条对话', updated_at: 1 },
      ].map(conversation => ({
        ...conversation,
        provider_id: 'demo', model: 'dev-model', project_id: 'gesture-project',
        agent_runtime: { kind: 'native' }, revision: 1, created_at: 1,
        messages: [{ id: `${conversation.id}-message`, role: 'user', content: '先前的问题', timestamp: 1 }],
      }))))
    })
    await page.goto('/#chat/gesture-first')
    await page.getByRole('button', { name: '项目', exact: true }).click()
  })

  for (const { name, dx, dy } of [
    { name: 'a small vertical slip', dx: 0, dy: 8 },
    { name: 'a horizontal slip', dx: 20, dy: 0 },
  ]) {
    test(`switches conversations after ${name}`, async ({ page }) => {
      const title = page.getByRole('button', { name: '第二条对话', exact: true })
      const { x, y, height } = await title.boundingBox()
      const pointerX = x + 40
      const pointerY = y + height / 2
      await page.mouse.move(pointerX, pointerY)
      await page.mouse.down()
      await page.mouse.move(pointerX + dx, pointerY + dy)
      await page.mouse.up()
      await expect(page).toHaveURL(/#chat\/gesture-second$/)
    })
  }

  test('a deliberate vertical drag reorders the conversation within its project', async ({ page }) => {
    const first = page.getByRole('button', { name: '第一条对话', exact: true })
    const second = page.getByRole('button', { name: '第二条对话', exact: true })
    const from = await second.boundingBox()
    const to = await first.boundingBox()
    const x = from.x + 40
    await page.mouse.move(x, from.y + from.height / 2)
    await page.mouse.down()
    await page.mouse.move(x, to.y + to.height / 4, { steps: 4 })
    await expect(page.locator('.kv-reorder-ghost')).toHaveText('第二条对话')
    await page.mouse.up()
    await expect.poll(async () => (await second.boundingBox()).y).toBeLessThan(to.y + to.height / 2)
    await expect(page).toHaveURL(/#chat\/gesture-first$/)
  })
})

async function show(page, id) {
  await page.evaluate(id => window.chatAcceptance.show(id), id)
}

// Read the visible row after scroll, ResizeObserver and content hydration settle.
// The expected row and offset are deliberately absent from the readiness check.
async function readingPosition(page) {
  return page.locator(viewport).evaluate(async view => {
    let previous = ''
    let stableFrames = 0
    for (;;) {
      await new Promise(requestAnimationFrame)
      const top = view.getBoundingClientRect().top
      const row = [...view.querySelectorAll('[data-chat-reading-row]')].find(row => {
        const bounds = row.getBoundingClientRect()
        return bounds.bottom > top && bounds.top < top + view.clientHeight
      })
      if (!row || view.classList.contains('is-navigator-locking')
        || view.querySelector('[data-chat-heavy-hydrated="false"], [data-chat-async-pending="true"]')
        || document.fonts.status === 'loading') {
        stableFrames = 0
        continue
      }
      const position = {
        messageId: row.dataset.messageId, y: row.getBoundingClientRect().top - top,
        top: view.scrollTop, height: view.scrollHeight,
        gap: view.scrollHeight - view.clientHeight - view.scrollTop,
      }
      const current = JSON.stringify(position)
      stableFrames = current === previous ? stableFrames + 1 : 0
      if (stableFrames >= 3) return position
      previous = current
    }
  })
}

test('keeps the visible message at the same position while older history is prepended', async ({ page }) => {
  await page.addInitScript(() => {
    const code = '\n\n```ts\nexport function summarize(input: string) {\n  const result = input.trim().toUpperCase()\n  return result\n}\n```'
    const table = '\n\n| Mode | Value |\n| --- | --- |\n| key | value |'
    const messages = Array.from({ length: 120 }, (_, index) => {
      const role = index % 2 ? 'assistant' : 'user'
      const text = `Original message ${index}. This fixture represents a message in a long conversation.`
      const paragraphs = Array.from({ length: Math.floor(index / 2) % 4 + 1 }, () => text).join('\n\n')
      return {
        id: `history-message-${index}`, role, timestamp: index + 1,
        content: role === 'user' ? text : paragraphs + (index % 10 === 1 ? code + table : ''),
      }
    })
    localStorage.setItem('kivio-chat-dev-conversations', JSON.stringify([{
      id: 'paged-chat', title: 'Paged conversation', revision: 1, messages,
      provider_id: 'demo', model: 'dev-model', agent_runtime: { kind: 'native' },
      created_at: 1, updated_at: 120,
    }]))
  })
  // Install the gate before Chat creates its reader so the real page adapter
  // computes the history slice while the test controls when it arrives.
  await page.route('**/src/main.tsx*', async route => {
    const response = await route.fetch()
    await route.fulfill({ response, body: `
      import { chatApi as pagingApi } from '/src/chat/api.ts';
      const readPage = pagingApi.getConversationPage.bind(pagingApi);
      pagingApi.getConversationPage = async (...args) => {
        const result = await readPage(...args);
        await new Promise(resolve => { window.finishHistoryPage = resolve });
        return result;
      };
      ${await response.text()}
    ` })
  })
  await page.goto('/#chat/paged-chat')
  const view = page.locator(viewport)
  await view.locator('[data-message-id="history-message-119"]').waitFor()
  const box = await view.boundingBox()
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2)

  for (let pageIndex = 0; pageIndex < 2; pageIndex++) {
    const distance = await view.evaluate(element => element.scrollTop - Math.round(element.clientHeight * 1.3))
    expect(distance).toBeGreaterThan(0)
    await page.mouse.wheel(0, -distance)
    await page.waitForFunction(() => Boolean(window.finishHistoryPage))
    if (pageIndex === 0) await page.mouse.wheel(0, -200)
    const before = await readingPosition(page)
    await page.evaluate(() => {
      window.finishHistoryPage()
      window.finishHistoryPage = undefined
    })
    await page.waitForFunction(height => document.querySelector('.chat-scroll-viewport').scrollHeight > height, before.height)
    const after = await readingPosition(page)
    expect(after.messageId).toBe(before.messageId)
    expect(Math.abs(after.y - before.y)).toBeLessThanOrEqual(3)
  }
})

async function readHistory(page, id) {
  await page.goto(fixture)
  await page.waitForFunction(() => window.chatAcceptance)
  await show(page, id)
  const bottom = await readingPosition(page)
  expect(bottom.gap).toBeLessThanOrEqual(2)
  // Wheel in the message column margin so nested code blocks cannot consume it.
  await page.mouse.move(12, 350)
  await page.mouse.wheel(0, -Math.floor(bottom.top / 2))
  await page.getByRole('button', { name: '回到底部' }).waitFor()
  const before = await readingPosition(page)
  expect(before.top).toBeGreaterThan(0)
  expect(before.gap).toBeGreaterThan(900)
  expect(before.messageId).toBeTruthy()
  return before
}

for (const id of ['F1', 'F2']) {
  for (const resize of [false, true]) {
    test(`${id} returns to the same visible row and offset${resize ? ' after a width change' : ''}`, async ({ page }) => {
      const before = await readHistory(page, id)
      const other = id === 'F1' ? 'F2' : 'F1'
      await show(page, other)
      // Switch back before the resize observer can deliver the new column width.
      await page.evaluate(({ id, resize }) => {
        if (resize) document.querySelector('.chat-main-pane').style.width = '760px'
        window.chatAcceptance.show(id)
      }, { id, resize })
      const after = await readingPosition(page)
      expect(after.messageId).toBe(before.messageId)
      expect(Math.abs(after.y - before.y)).toBeLessThanOrEqual(2)
    })
  }
}

test('a new scroll takes over an active restoration and returning to the bottom resumes following', async ({ page }) => {
  await readHistory(page, 'F1')
  await show(page, 'F2')
  const userPosition = await page.evaluate(async () => {
    window.chatAcceptance.show('F1')
    // Send the new reading gesture on the first frame of the restored conversation.
    await new Promise(requestAnimationFrame)
    const view = document.querySelector('.chat-scroll-viewport')
    view.dispatchEvent(new WheelEvent('wheel', { deltaY: -120, bubbles: true }))
    view.scrollTop -= 120
    const top = view.getBoundingClientRect().top
    const row = [...view.querySelectorAll('[data-chat-reading-row]')].find(row => row.getBoundingClientRect().bottom > top)
    return { messageId: row.dataset.messageId, y: row.getBoundingClientRect().top - top }
  })
  const settled = await readingPosition(page)
  expect(settled.messageId).toBe(userPosition.messageId)
  expect(Math.abs(settled.y - userPosition.y)).toBeLessThanOrEqual(2)
  await page.getByRole('button', { name: '回到底部' }).click()
  expect((await readingPosition(page)).gap).toBeLessThanOrEqual(2)
  await show(page, 'F2')
  await show(page, 'F1')
  expect((await readingPosition(page)).gap).toBeLessThanOrEqual(2)
})

test('turn navigation fits beside the text at the fractional container breakpoint', async ({ page }) => {
  await page.goto(fixture)
  const pane = page.locator('.chat-main-pane')
  const navigator = page.getByRole('complementary', { name: '对话轮次导航' })
  await expect(navigator).toBeVisible()
  for (const width of [719.5, 720, 999.5, 1000]) {
    await pane.evaluate((pane, width) => { pane.style.width = `${width}px` }, width)
    const list = page.locator('.chat-message-list')
    expect((await list.boundingBox()).width).toBe(width)
    if (width < 720) {
      await expect(navigator).toHaveCount(0)
      await expect(page.locator('.chat-message-navigator')).toBeHidden()
    } else {
      await expect(navigator).toBeVisible()
      const rail = await navigator.boundingBox()
      const text = await page.locator('[data-chat-rows-root]').boundingBox()
      expect(rail.x).toBeGreaterThanOrEqual(text.x + text.width)
    }
  }
})

test('turn navigation shows 25 compact ticks and can still jump to older turns', async ({ page }) => {
  await page.goto(fixture)
  const rail = page.getByRole('complementary', { name: '对话轮次导航' })
    .locator('.chat-message-navigator-viewport')
  const before = await readingPosition(page)
  const bounds = await rail.boundingBox()
  expect(bounds.height).toBe(275)
  await expect(rail.locator('[aria-current="location"] .chat-message-navigator-tick')).toHaveCSS('width', '14px')

  await page.mouse.move(bounds.x + bounds.width / 2, bounds.y + bounds.height / 2)
  await page.mouse.wheel(0, -2000)
  const first = rail.getByRole('button', { name: /^第 1 轮：Question 0:/ })
  await expect(first).toBeInViewport({ ratio: 0.7 })
  const ticks = await rail.evaluate(element => {
    const { top, bottom } = element.getBoundingClientRect()
    return [...element.querySelectorAll('button')].filter(button => {
      const rect = button.getBoundingClientRect()
      return rect.top >= top && rect.bottom <= bottom
    }).map(button => button.getBoundingClientRect().top)
  })
  expect(ticks).toHaveLength(25)
  expect(ticks[1] - ticks[0]).toBe(11)

  const visibleMarks = await rail.evaluate(element => {
    element.scrollTop = 5
    const viewport = element.getBoundingClientRect()
    return [...element.querySelectorAll('.chat-message-navigator-tick')].filter(mark => {
      const rect = mark.getBoundingClientRect()
      const top = Math.max(rect.top, viewport.top)
      const bottom = Math.min(rect.bottom, viewport.bottom)
      return top < bottom && document.elementFromPoint((rect.left + rect.right) / 2, (top + bottom) / 2) === mark
    }).length
  })
  expect(visibleMarks).toBeLessThanOrEqual(25)

  await page.mouse.wheel(0, -2000)
  expect((await readingPosition(page)).top).toBe(before.top)
  await first.hover()
  await expect(page.getByRole('tooltip')).toContainText('Question 0:')
  await first.click()
  await expect(page.locator('[data-message-id="f-msg-0-user"]')).toBeInViewport()
})

test('turn navigation highlights the final turn on returning to the bottom', async ({ page }) => {
  await readHistory(page, 'F1')
  const rail = page.getByRole('complementary', { name: '对话轮次导航' })
  const current = rail.locator('button[aria-current="location"]')
  await expect(current).not.toHaveAccessibleName(/^第 100 轮：/)

  await page.getByRole('button', { name: '回到底部' }).click()
  expect((await readingPosition(page)).gap).toBeLessThanOrEqual(2)
  await expect(current).toHaveAccessibleName(/^第 100 轮：Question 99:/)

  await page.mouse.move(12, 350)
  await page.mouse.wheel(0, -500)
  await expect(current).not.toHaveAccessibleName(/^第 100 轮：/)
  await page.mouse.wheel(0, 1000)
  await expect(current).toHaveAccessibleName(/^第 100 轮：Question 99:/)
})

test('the workspace button has breathing room beside the open dock divider', async ({ page }) => {
  await page.emulateMedia({ reducedMotion: 'reduce' })
  await page.goto('/scripts/fixtures/chat-titlebar.html')
  const workspace = page.getByRole('button', { name: '工作区' })
  const divider = page.locator('.chat-titlebar-panel-bg--dock')
  await expect(divider).toBeVisible()
  await expect(workspace).toBeVisible()
  const button = await workspace.boundingBox()
  expect((await divider.boundingBox()).x - (button.x + button.width)).toBe(8)
})

test('sidebar and dock backgrounds fade closed at their open widths, and settings covers the sidebar immediately', async ({ page }) => {
  await page.emulateMedia({ reducedMotion: 'no-preference' })
  await page.goto('/scripts/fixtures/chat-titlebar.html')
  for (const [side, label] of [['sidebar', '收起侧栏'], ['dock', '面板']]) {
    const layer = page.locator(`.chat-titlebar-panel-bg--${side}`)
    const toggle = page.getByRole('button', { name: label })
    await expect(layer).toHaveCSS('opacity', '1')
    const initial = await layer.boundingBox()
    if (side === 'dock') expect(initial.width).toBe(420)
    else expect(initial.width).toBeGreaterThan(0)
    // Sample a real CSS transition in the same page task as the click. Advancing
    // its timeline avoids machine speed deciding which frame the assertion sees.
    const during = await toggle.evaluate(async (button, side) => {
      button.click()
      await Promise.resolve()
      const layer = document.querySelector(`.chat-titlebar-panel-bg--${side}`)
      const opacity = layer.getAnimations().find(animation => animation.transitionProperty === 'opacity')
      if (opacity) {
        opacity.pause()
        opacity.currentTime = opacity.effect.getTiming().duration / 2
      }
      const result = { opacity: Number(getComputedStyle(layer).opacity), width: layer.getBoundingClientRect().width }
      opacity?.finish()
      return result
    }, side)
    expect(during.opacity).toBeGreaterThan(0)
    expect(during.opacity).toBeLessThan(1)
    expect(during.width).toBe(initial.width)
    await expect(layer).toHaveCSS('opacity', '0')
  }

  const sidebar = page.locator('.chat-titlebar-panel-bg--sidebar')
  await page.getByRole('button', { name: '展开侧栏' }).click()
  await expect(sidebar).toHaveCSS('opacity', '1')
  const covered = await page.getByRole('button', { name: '设置' }).evaluate(async button => {
    button.click()
    await Promise.resolve()
    return getComputedStyle(document.querySelector('.chat-titlebar-panel-bg--sidebar')).opacity
  })
  expect(covered).toBe('0')

  const uncovered = await page.getByRole('button', { name: '设置' }).evaluate(async button => {
    button.click()
    await Promise.resolve()
    const style = getComputedStyle(document.querySelector('.chat-titlebar-panel-bg--sidebar'))
    return { opacity: style.opacity, transform: style.transform }
  })
  expect(uncovered).toEqual({ opacity: '1', transform: 'none' })
})

test('opens an offscreen heading in a saved CLI reply without mounting the whole reply', async ({ page }) => {
  await page.goto(fixture)
  await page.waitForFunction(() => window.chatAcceptance)
  await show(page, 'savedWork')
  const heading = page.getByRole('heading', { name: 'Inspection 46' })
  const link = page.getByRole('button', { name: '跳转到：Inspection 46' })
  await expect(link).toBeAttached()
  await expect(page.getByRole('button', { name: '跳转到：Internal inspection notes' })).toHaveCount(0)
  await expect(heading).toHaveCount(0)
  await link.click()
  await expect(heading).toBeInViewport()
  await expect(page.getByText('Inspected local file 46.', { exact: true })).toBeInViewport()
  await expect(page.getByText('Inspected local file 300.', { exact: true })).toHaveCount(0)
})
