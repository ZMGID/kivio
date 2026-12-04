import { expect, test } from '@playwright/test'

test('selects an advertised Antigravity command and opens the subagent roster from /agents', async ({ page }) => {
  await page.addInitScript(() => {
    const report = { version: 1, agent: 'antigravity', command: 'agents', output: 'reviewer' }
    localStorage.setItem('kivio-chat-dev-conversations', JSON.stringify([{
      id: 'conv_agy', title: 'Antigravity workspace', created_at: 1, updated_at: 1, revision: 1,
      provider_id: '', model: '', agent_runtime: { kind: 'external', externalAgentId: 'antigravity' },
      messages: [
        { id: 'query', role: 'user', content: '/agents', timestamp: 1 },
        { id: 'report', role: 'assistant', timestamp: 2, stream_outcome: 'completed',
          content: '```kivio-cli-report\n' + JSON.stringify(report) + '\n```' },
      ],
    }]))
  })
  await page.goto('/#chat')
  await page.evaluate(async () => {
    const { chatApi } = await import('/src/chat/api.ts')
    chatApi.listExternalCliSlashCommands = async () => ({ supportsSlashCommands: true,
      commands: [{ name: 'swarm', slash: '/swarm', description: 'Parallel workers' }] })
  })
  await page.getByRole('button', { name: 'Antigravity workspace', exact: true }).click()
  await page.getByRole('button', { name: /View subagents in this conversation|查看此对话的子代理/ }).click()
  await expect(page.locator('[data-task-scroll]')).toBeVisible()
  const editor = page.locator('[contenteditable="true"][role="textbox"]').first()
  await editor.fill('/swa')
  await page.getByRole('option', { name: /swarm/i }).click()
  await expect(editor).toContainText('/swarm')
})

test('keeps the effort fill and knob on the previewed step while dragging in either direction', async ({ page }) => {
  await page.addInitScript(() => {
    localStorage.setItem('kivio.chat.lastAgentRuntime', JSON.stringify({ kind: 'external', externalAgentId: 'codex' }))
  })
  await page.goto('/#chat')
  await page.locator('.kv-agent-picker > button').click()
  await page.evaluate(async () => {
    const { api } = await import('/src/api/tauri.ts')
    api.thinkingCapabilitiesForModel = async () => ({ levels: ['low', 'medium', 'high', 'max'], offMode: 'unsupported' })
  })
  await page.getByRole('radio', { name: 'Kivio Agent', exact: true }).click()
  const track = page.locator('.kv-effort__track')
  const step = name => track.getByRole('menuitemradio', { name, exact: true })
  await expect(step('High')).toBeChecked()
  // Hit-test the painted fill, including its clipping, at either side of the knob center.
  await page.addStyleTag({ content: '.kv-effort__fill { pointer-events: auto; }' })
  await step('High').hover()
  await page.mouse.down()
  for (const name of ['Low', 'Max', 'Medium']) {
    const box = await step(name).boundingBox()
    await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2)
    await expect(page.locator('.kv-effort__value-text')).toHaveText(name)
    const { knobOffset, filledBefore, filledAfter } = await step(name).evaluate(dot => {
      const track = dot.parentElement
      const knob = track.querySelector('.kv-effort__knob').getBoundingClientRect()
      const fill = track.querySelector('.kv-effort__fill')
      const bounds = dot.getBoundingClientRect()
      const x = bounds.left + bounds.width / 2
      const y = bounds.top + bounds.height / 2
      const filled = point => document.elementsFromPoint(point, y).includes(fill)
      return { knobOffset: Math.abs(knob.left + knob.width / 2 - x), filledBefore: filled(x - 2), filledAfter: filled(x + 2) }
    })
    expect(knobOffset).toBeLessThan(1)
    expect(filledBefore).toBe(true)
    expect(filledAfter).toBe(false)
    await expect(step('High')).toBeChecked()
  }
  await page.mouse.up()
  await expect(step('Medium')).toBeChecked()
})

function readTextCaret(editor) {
  return editor.evaluate(element => {
    const selection = getSelection()
    if (!selection?.isCollapsed || !element.contains(selection.focusNode)) return null
    const before = document.createRange()
    before.selectNodeContents(element)
    before.setEnd(selection.focusNode, selection.focusOffset)
    return before.toString().length
  })
}

function expectTextCaret(editor, offset) {
  return expect.poll(() => readTextCaret(editor)).toBe(offset)
}

for (const [shape, draft] of [
  ['one line', 'Restored draft'],
  ['a hard line break', 'First line\nSecond line'],
  ['a soft wrap', 'A restored draft across several visual lines. '.repeat(3) + 'End'],
  ['a scrollable draft', Array.from({ length: 30 }, (_, line) => `Line ${line + 1} Words`).join('\n')],
]) {
  test(`keeps the native line-start caret when focus settles before the key selection event in ${shape}`, async ({ browserName, page }) => {
    const macWebKit = browserName === 'webkit' && process.platform === 'darwin'
    const home = macWebKit ? 'ArrowLeft' : 'Home'
    const initialTime = new Date(2026, 0, 1)
    await page.clock.install({ time: initialTime })
    await page.clock.pauseAt(new Date(initialTime.getTime() + 1000))
    await page.addInitScript(() => {
      window.addEventListener('selectionchange', event => {
        if (window.holdComposerSelectionEvents) event.stopImmediatePropagation()
      }, true)
    })
    await page.goto(`/scripts/fixtures/chat-composer.html?draft=${encodeURIComponent(draft)}`)
    const composer = page.getByRole('textbox')
    await expect(composer).toBeAttached()
    await page.keyboard.press('Home')
    await expect(composer).not.toBeFocused()

    await page.clock.runFor(16)
    await expect(composer).toBeFocused()
    await expectTextCaret(composer, draft.length)

    // Let the real key move the DOM caret, while withholding its selection event
    // until the pending focus work has had a chance to restore the old caret.
    await page.evaluate(() => { window.holdComposerSelectionEvents = true })
    if (macWebKit) await page.keyboard.down('Meta')
    await page.keyboard.down(home)
    const nativeLineStart = await readTextCaret(composer)
    expect(nativeLineStart).not.toBeNull()
    if (shape === 'one line') expect(nativeLineStart).toBe(0)
    else expect(nativeLineStart).toBeGreaterThan(0)
    expect(nativeLineStart).toBeLessThan(draft.length)
    await page.clock.runFor(100)
    await page.evaluate(() => { window.holdComposerSelectionEvents = false })
    await page.keyboard.up(home)
    if (macWebKit) await page.keyboard.up('Meta')

    await expectTextCaret(composer, nativeLineStart)
    await page.keyboard.insertText('!')
    await expect(composer).toHaveText(`${draft.slice(0, nativeLineStart)}!${draft.slice(nativeLineStart)}`)
  })
}

test('uses native line-start and line-end keys on the current composer line', async ({ browserName, page }) => {
  const macWebKit = browserName === 'webkit' && process.platform === 'darwin'
  const home = macWebKit ? 'Meta+ArrowLeft' : 'Home'
  const end = macWebKit ? 'Meta+ArrowRight' : 'End'
  const firstLine = 'First line'
  const secondLine = 'Second line'
  const draft = `${firstLine}\n${secondLine}`
  await page.addInitScript(() => {
    document.addEventListener('selectionchange', () => {
      const editor = document.activeElement
      if (editor?.matches('.chat-composer-editor') && editor.contains(getSelection()?.focusNode ?? null)) {
        window.observedComposerSelection = true
      }
    })
  })
  await page.goto(`/scripts/fixtures/chat-composer.html?draft=${encodeURIComponent(draft)}`)
  const composer = page.getByRole('textbox')
  await expectTextCaret(composer, draft.length)
  await page.waitForFunction(() => window.observedComposerSelection)
  await page.keyboard.press(home)
  await expectTextCaret(composer, firstLine.length + 1)
  await page.keyboard.press(end)
  await expectTextCaret(composer, draft.length)
})

test('collapses a selected slash command at its right edge on macOS', async ({ page }) => {
  test.skip(process.platform !== 'darwin', 'Uses the macOS line navigation shortcut')
  const draft = '/plan Some plain text\nMore'
  await page.goto(`/scripts/fixtures/chat-composer.html?draft=${encodeURIComponent(draft)}`)
  const editor = page.getByRole('textbox')
  const token = editor.locator('.chat-composer-command')
  await expect(token).toHaveText('/plan')
  const position = await editor.evaluate(element => {
    const text = [...element.childNodes].find(node => node.textContent.startsWith(' Some'))
    const range = document.createRange()
    range.setStart(text, 1)
    range.collapse(true)
    const bounds = range.getBoundingClientRect()
    return { x: bounds.left, y: (bounds.top + bounds.bottom) / 2 }
  })
  await page.mouse.click(position.x, position.y)
  await expectTextCaret(editor, 6)
  await page.keyboard.press('Meta+ArrowLeft')
  await expectTextCaret(editor, 0)
  await page.keyboard.press('ArrowRight')
  await expect(token).toHaveClass(/ProseMirror-selectednode/)
  await page.keyboard.press('Meta+ArrowRight')
  await expectTextCaret(editor, 5)
  await expect(token).not.toHaveClass(/ProseMirror-selectednode/)
})

for (const key of ['Home', 'End']) {
  test(`keeps the caret while physical ${key} scrolls a long draft in macOS Chromium`, async ({ browserName, page }) => {
    test.skip(browserName !== 'chromium' || process.platform !== 'darwin', 'Uses the Chromium macOS editing and scroll bindings')
    const draft = Array.from({ length: 30 }, (_, line) => `Line ${line + 1} Words`).join('\n')
    const caret = draft.indexOf('Line 16') + 6
    await page.goto(`/scripts/fixtures/chat-composer.html?draft=${encodeURIComponent(draft)}`)
    const editor = page.getByRole('textbox')
    await expect(editor).toBeFocused()
    const position = await editor.evaluate((element, offset) => {
      const range = document.createRange()
      range.setStart(element.firstChild, offset)
      range.collapse(true)
      element.scrollTop += range.getBoundingClientRect().top - element.getBoundingClientRect().top - element.clientHeight / 2
      const bounds = range.getBoundingClientRect()
      return { x: bounds.left, y: (bounds.top + bounds.bottom) / 2 }
    }, caret)
    await page.mouse.click(position.x, position.y)
    await expectTextCaret(editor, caret)
    await page.keyboard.press(key)
    const remainingScroll = () => editor.evaluate((element, home) => (
      home ? element.scrollTop : element.scrollHeight - element.clientHeight - element.scrollTop
    ), key === 'Home')
    await expect.poll(remainingScroll).toBeLessThan(1)
    await expectTextCaret(editor, caret)
  })
}

test('shows the local agent icon or the Kivio mascot beside the empty chat greeting', async ({ page }) => {
  await page.addInitScript(() => {
    localStorage.setItem('kivio.chat.lastAgentRuntime', JSON.stringify({ kind: 'external', externalAgentId: 'codex' }))
  })
  await page.goto('/#chat')
  const icon = page.locator('.chat-empty-hero-heading img')
  const mascot = page.getByRole('button', { name: '墨墨 · Momo' })
  await expect(icon).toHaveAttribute('src', '/agent-icons/codex.svg')
  await expect(mascot).toHaveCount(0)
  await page.locator('.kv-agent-picker > button').click()
  await page.getByRole('radio', { name: 'Kivio Chat', exact: true }).click()
  await expect(mascot).toBeVisible()
  await expect(icon).toHaveCount(0)
  await page.getByRole('radio', { name: 'Kivio Agent', exact: true }).click()
  await expect(mascot).toBeVisible()
  await expect(icon).toHaveCount(0)
})

test('keeps the empty chat centered when the window gets shorter', async ({ page }) => {
  await page.emulateMedia({ reducedMotion: 'reduce' })
  await page.addInitScript(() => {
    localStorage.setItem('kivio.chat.lastAgentRuntime', JSON.stringify({ kind: 'builtin' }))
    localStorage.setItem('kivio-chat-dock-open', '1')
  })
  await page.setViewportSize({ width: 1055, height: 600 })
  await page.goto('/#chat')
  const hero = page.locator('.chat-empty-hero')
  const stack = hero.locator('.chat-empty-hero-stack')
  const editor = hero.getByRole('textbox')
  await expect(editor).toBeVisible()
  await expect(page.getByRole('button', { name: /^(面板|关闭面板)$/ })).toHaveAttribute('aria-expanded', 'true')
  const centerOffset = () => stack.evaluate(element => {
    const { top, height } = element.getBoundingClientRect()
    const pane = element.parentElement.getBoundingClientRect()
    return top + height / 2 - (pane.top + pane.height / 2)
  })
  const normalOffset = await centerOffset()

  for (const height of [550, 480, 400, 600]) {
    await page.setViewportSize({ width: 1055, height })
    await expect.poll(async () => Math.abs(await centerOffset() - normalOffset)).toBeLessThanOrEqual(2)
    await expect(editor).toBeInViewport({ ratio: 1 })
  }
})

test('sends the renumbered image reference with the remaining files', async ({ page }) => {
  await page.addInitScript(() => {
    const paths = ['C:/screenshots/first.png', 'C:/screenshots/second.png', 'C:/screenshots/notes.pdf']
    const image = 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/p9sAAAAASUVORK5CYII='
    window.__TAURI_INTERNALS__ = {
      metadata: { currentWindow: { label: 'chat' }, currentWebview: { label: 'chat' } },
      transformCallback: () => 1,
      invoke(command, args) {
        if (command === 'plugin:dialog|open') return Promise.resolve(paths)
        if (command === 'chat_read_clipboard_files') return Promise.resolve({
          success: true, files: [{ path: paths[2] }],
        })
        if (command === 'chat_inspect_attachment_paths') return Promise.resolve(args.paths.map(path => ({
          path, name: path.split('/').at(-1), type: path.endsWith('.png') ? 'image' : 'file', sizeBytes: 2048,
        })))
        if (command === 'chat_read_attachment') return Promise.resolve({ success: true, data: image })
        return Promise.resolve(1)
      },
    }
    window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} }
  })
  await page.goto('/scripts/fixtures/chat-composer.html')
  const composer = page.getByRole('textbox')
  await composer.fill('123')
  await page.getByRole('button', { name: '添加', exact: true }).click()
  await page.getByRole('button', { name: '添加附件', exact: true }).click()
  await expect(page.getByRole('button', { name: '预览图片' })).toHaveCount(2)
  const composerFontSize = await composer.evaluate(element => getComputedStyle(element).fontSize)
  await expect(composer.getByTitle('first.png', { exact: true })).toHaveText('first.png 2.0 KB')
  await expect(composer.getByText('first.png', { exact: true })).toHaveCSS('font-size', composerFontSize)
  await expect(composer.getByTitle('second.png', { exact: true })).toHaveText('second.png 2.0 KB')
  await expect(composer.getByText('notes.pdf')).toBeVisible()
  await expect(page.getByText('#2', { exact: true })).toBeVisible()

  await page.getByRole('button', { name: '移除', exact: true }).first().click()
  await expect(composer.getByTitle('second.png', { exact: true })).toBeVisible()
  await expect(composer.getByTitle('first.png', { exact: true })).toHaveCount(0)

  await composer.focus()
  await page.keyboard.press('End')
  await page.keyboard.insertText(' 看这张')
  await page.getByRole('button', { name: '发送', exact: true }).click()
  const sent = await page.evaluate(() => window.chatComposerSent)
  expect(sent.content).toBe('123[图片 #1] 看这张')
  expect(sent.attachments.map(attachment => attachment.name)).toEqual(['second.png', 'notes.pdf'])
  await expect(composer.getByTitle('second.png', { exact: true })).toHaveCount(0)

  await composer.click()
  await composer.fill('ab')
  await expectTextCaret(composer, 2)
  await page.keyboard.press('ArrowLeft')
  await expectTextCaret(composer, 1)
  await composer.evaluate(editor => {
    const clipboardData = new DataTransfer()
    clipboardData.setData('text/plain', 'C:/screenshots/notes.pdf')
    editor.dispatchEvent(new ClipboardEvent('paste', { clipboardData, bubbles: true, cancelable: true }))
  })
  const fileLabel = composer.getByTitle('notes.pdf', { exact: true })
  await expect(fileLabel).toBeVisible()
  const offset = await fileLabel.evaluate(label => {
    const name = document.createTreeWalker(label, NodeFilter.SHOW_TEXT).nextNode()
    const top = text => {
      const range = document.createRange()
      range.setStart(text, 0)
      range.setEnd(text, 1)
      return range.getBoundingClientRect().top
    }
    return Math.abs(top(name) - top(label.nextSibling))
  })
  expect(offset).toBeLessThanOrEqual(1)
  await expect(composer).toHaveText('anotes.pdf 2.0 KBb')
})

test('arrow keys move through wrapped text before browsing prompt history', async ({ page }) => {
  await page.goto('/scripts/fixtures/chat-composer.html')
  const composer = page.getByRole('textbox')
  const draft = '我想编辑第一行的文字，但这段草稿很长，输入框会自动把它折到下一行。'.repeat(2)
  const clickCaret = async (offset, edge) => {
    const position = await composer.evaluate((editor, { offset, edge }) => {
      const range = document.createRange()
      range.setStart(editor.firstChild, offset)
      range.setEnd(editor.firstChild, offset + 1)
      const rect = range.getBoundingClientRect()
      const bounds = editor.getBoundingClientRect()
      return { x: (edge === 'left' ? rect.left + 1 : rect.right - 1) - bounds.left, y: (rect.top + rect.bottom) / 2 - bounds.top }
    }, { offset, edge })
    await composer.click({ position })
  }
  const caretTop = () => composer.evaluate(editor =>
    getSelection().getRangeAt(0).getBoundingClientRect().top - editor.getBoundingClientRect().top + editor.scrollTop)

  await composer.fill(draft)
  const lastLine = await caretTop()
  await page.keyboard.press('ArrowUp')
  await expect(composer).toHaveText(draft)
  expect(await caretTop()).toBeLessThan(lastLine)

  await clickCaret(0, 'left')
  await page.keyboard.press('ArrowUp')
  await expect(composer).toHaveText(/^这是上一条已经发出的提问/)

  await clickCaret(1, 'left')
  const firstLine = await caretTop()
  await page.keyboard.press('ArrowDown')
  await expect(composer).toHaveText(/^这是上一条已经发出的提问/)
  expect(await caretTop()).toBeGreaterThan(firstLine)

  await clickCaret((await composer.textContent()).length - 1, 'right')
  await page.keyboard.press('ArrowDown')
  await expect(composer).toHaveText(draft)
})

test('wraps long text in a narrow composer without a horizontal scrollbar', async ({ page }) => {
  await page.goto('/scripts/fixtures/chat-composer.html')
  await page.locator('#root').evaluate(root => { root.style.width = '320px' })
  const composer = page.getByRole('textbox')
  const draft = 'x'.repeat(800)
  await composer.fill(draft)
  await expect(composer).toHaveText(draft)
  const { clientHeight, offsetHeight, scrollHeight } = await composer.evaluate(editor => ({
    clientHeight: editor.clientHeight,
    offsetHeight: editor.offsetHeight,
    scrollHeight: editor.scrollHeight,
  }))
  expect(scrollHeight).toBeGreaterThan(clientHeight)
  expect(clientHeight).toBe(offsetHeight)
})

test('keeps a long file search error readable in the mention menu', async ({ page }) => {
  await page.goto('/scripts/fixtures/chat-composer.html')
  const error = `Cannot open /workspace/${'longprojectdirectory'.repeat(34)}`
  await page.evaluate(async error => {
    const { dockApi } = await import('/src/chat/dock/api.ts')
    dockApi.resolveCwd = async () => { throw new Error(error) }
  }, error)
  await page.getByRole('textbox').fill('@report')
  const menu = page.getByRole('listbox')
  await expect(menu).toHaveText(error)
  const { clientWidth, scrollWidth } = await menu.evaluate(element => ({
    clientWidth: element.clientWidth,
    scrollWidth: element.scrollWidth,
  }))
  expect(scrollWidth).toBe(clientWidth)
})

test('pastes over the captured selection and keeps later typing after a pending image', async ({ page }) => {
  await page.addInitScript(() => {
    const pending = new Map()
    window.hasPendingImagePaste = name => pending.has(name)
    window.finishImagePaste = name => pending.get(name)()
    window.__TAURI_INTERNALS__ = {
      metadata: { currentWindow: { label: 'chat' }, currentWebview: { label: 'chat' } },
      transformCallback: () => 1,
      invoke(command, args) {
        if (command === 'chat_read_clipboard_files') return Promise.resolve({ success: true, files: [] })
        if (command === 'chat_save_pasted_image') {
          return new Promise(resolve => {
            pending.set(args.name, () => {
              pending.delete(args.name)
              resolve({ success: true, name: args.name, path: `C:/screenshots/${args.name}` })
            })
          })
        }
        return Promise.resolve(1)
      },
    }
    window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} }
  })
  await page.goto('/scripts/fixtures/chat-composer.html')
  const composer = page.getByRole('textbox')
  const paste = async (name, expectedSelection = '') => {
    const selectedText = await composer.evaluate((editor, name) => {
      const selection = editor.ownerDocument.getSelection()
      const selectedText = editor.contains(selection?.anchorNode) && editor.contains(selection?.focusNode)
        ? selection.toString()
        : null
      const clipboardData = new DataTransfer()
      clipboardData.items.add(new File(['image'], name, { type: 'image/png' }))
      editor.dispatchEvent(new ClipboardEvent('paste', { clipboardData, bubbles: true, cancelable: true }))
      return selectedText
    }, name)
    expect(selectedText, `selection before pasting ${name}`).toBe(expectedSelection)
    await expect.poll(() => page.evaluate(name => window.hasPendingImagePaste(name), name)).toBe(true)
  }
  const finish = name => page.evaluate(name => window.finishImagePaste(name), name)

  await composer.fill('前删后')
  await expectTextCaret(composer, 3)
  await page.keyboard.press('ArrowLeft')
  await page.keyboard.press('Shift+ArrowLeft')
  await paste('selection.png', '删')
  await finish('selection.png')
  await expect(composer).toHaveText('前selection.png 5 B后')

  await page.keyboard.press('End')
  await paste('pending-first.png')
  await paste('pending-second.png')
  await page.keyboard.insertText('续写')
  await finish('pending-second.png')
  await expect(composer.getByTitle('pending-second.png', { exact: true })).toBeVisible()
  await finish('pending-first.png')
  await expect(composer).toHaveText('前selection.png 5 B后pending-first.png 5 Bpending-second.png 5 B续写')

  await page.keyboard.press('End')
  await page.keyboard.press('Shift+ArrowLeft')
  await paste('edited-selection.png', '写')
  await page.keyboard.insertText('写的内容')
  await finish('edited-selection.png')
  await expect(composer).toHaveText('前selection.png 5 B后pending-first.png 5 Bpending-second.png 5 B续edited-selection.png 5 B写的内容')
})

test('pastes a selectable attachment at the caret and supports editing on both sides', async ({ page }) => {
  await page.addInitScript(() => {
    const image = 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/p9sAAAAASUVORK5CYII='
    const thumbnailReads = new Map()
    window.thumbnailReadCount = name => thumbnailReads.get(`C:/screenshots/${name}`) ?? 0
    window.__TAURI_INTERNALS__ = {
      metadata: { currentWindow: { label: 'chat' }, currentWebview: { label: 'chat' } },
      transformCallback: () => 1,
      invoke(command, args) {
        if (command === 'chat_read_clipboard_files') return Promise.resolve({ success: true, files: [] })
        if (command === 'chat_read_attachment' && args.thumbnail) {
          const reads = thumbnailReads.get(args.path) ?? 0
          thumbnailReads.set(args.path, reads + 1)
          const result = { success: true, data: image }
          if (reads === 0 && args.path.endsWith('/pasted.png')) {
            return new Promise(resolve => { window.finishThumbnail = () => resolve(result) })
          }
          return Promise.resolve(result)
        }
        if (command === 'chat_save_pasted_image') {
          const saved = { success: true, path: 'C:/screenshots/' + args.name, name: args.name }
          if (args.name !== 'pasted.png') return Promise.resolve(saved)
          return new Promise(resolve => { window.finishImagePaste = () => resolve(saved) })
        }
        return Promise.resolve(1)
      },
    }
    window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} }
  })
  await page.goto('/scripts/fixtures/chat-composer.html')
  const composer = page.getByRole('textbox')
  await composer.click()
  await composer.fill('前后')
  await expectTextCaret(composer, 2)
  await page.keyboard.press('ArrowLeft')
  await expectTextCaret(composer, 1)
  await composer.evaluate(editor => {
    const clipboardData = new DataTransfer()
    clipboardData.items.add(new File(['image'], 'pasted.png', { type: 'image/png' }))
    editor.dispatchEvent(new ClipboardEvent('paste', { clipboardData, bubbles: true, cancelable: true }))
  })
  await expect.poll(() => page.evaluate(() => typeof window.finishImagePaste)).toBe('function')
  await page.keyboard.press('Home')
  await expectTextCaret(composer, 0)
  await page.keyboard.insertText('新')
  await page.keyboard.press('End')
  await expectTextCaret(composer, 3)
  await page.keyboard.insertText('续')
  await page.evaluate(() => window.finishImagePaste())
  const chip = composer.getByTitle('pasted.png', { exact: true })
  await expect(composer).toHaveText('新前pasted.png 5 B后续')
  const inlinePreview = chip.locator('.chat-composer-attachment-preview')
  const inlineThumbnail = inlinePreview.locator('img')
  const fontSize = await composer.evaluate(element => getComputedStyle(element).fontSize)
  await expect(inlinePreview).toHaveCSS('width', fontSize)
  await expect(inlineThumbnail).toBeHidden()
  const chipBeforePreview = await chip.boundingBox()
  await expect.poll(() => page.evaluate(() => typeof window.finishThumbnail)).toBe('function')
  await page.evaluate(() => window.finishThumbnail())
  const preview = page.getByRole('button', { name: '预览图片' }).locator('img')
  await expect(preview).toBeVisible()
  const thumbnailSource = await preview.getAttribute('src')
  await expect(inlineThumbnail).toBeVisible()
  await expect(inlineThumbnail).toHaveJSProperty('naturalWidth', 1)
  expect(await chip.boundingBox()).toEqual(chipBeforePreview)

  await page.keyboard.press('Home')
  await page.keyboard.press('ArrowRight')
  await page.keyboard.press('ArrowRight')
  await expectTextCaret(composer, 2)
  await page.keyboard.insertText('左')
  await expect(composer).toHaveText('新前左pasted.png 5 B后续')
  await expect(preview).toHaveAttribute('src', thumbnailSource)
  await expect(inlineThumbnail).toHaveAttribute('src', thumbnailSource)
  await expect(inlineThumbnail).toHaveCSS('width', fontSize)
  expect(await page.evaluate(() => window.thumbnailReadCount('pasted.png'))).toBe(1)
  await chip.click()
  await expect(chip).toHaveClass(/ProseMirror-selectednode/)
  await page.keyboard.press('ArrowRight')
  await page.keyboard.insertText('右')
  await expect(composer).toHaveText('新前左pasted.png 5 B右后续')

  await page.keyboard.press('ArrowLeft')
  await page.keyboard.press('Shift+ArrowLeft')
  await expect(chip).toHaveClass(/is-selected/)
  await page.keyboard.press('ArrowRight')
  await chip.click()
  await expect(chip).toHaveClass(/ProseMirror-selectednode/)
  await page.keyboard.press('Delete')
  await expect(chip).toHaveCount(0)
  await expect(page.getByRole('button', { name: '预览图片' })).toHaveCount(0)
  await page.keyboard.press('ControlOrMeta+z')
  await expect(composer).toHaveText('新前左pasted.png 5 B右后续')

  await page.keyboard.press('End')
  await page.keyboard.insertText(' 对比图1和图2')
  await page.keyboard.press('Home')
  await expectTextCaret(composer, 0)
  await composer.evaluate(editor => {
    const clipboardData = new DataTransfer()
    clipboardData.items.add(new File(['image'], 'inserted-first.png', { type: 'image/png' }))
    editor.dispatchEvent(new ClipboardEvent('paste', { clipboardData, bubbles: true, cancelable: true }))
  })
  await expect(composer.getByTitle('inserted-first.png', { exact: true })).toHaveText('inserted-first.png 5 B')
  await expect(composer.getByTitle('pasted.png', { exact: true })).toHaveText('pasted.png 5 B')
  await page.getByRole('button', { name: '发送', exact: true }).click()
  const sent = await page.evaluate(() => window.chatComposerSent)
  expect(sent.content).toBe('[图片 #1]新前左[图片 #2]右后续 对比图1和图2')
  expect(sent.attachments.map(attachment => attachment.name)).toEqual(['inserted-first.png', 'pasted.png'])
})
