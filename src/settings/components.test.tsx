import { act, fireEvent, render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, expect, it, vi } from 'vitest'
import { Checkbox, FieldBlock, SearchInput, Select, TextArea, Toggle } from './components'

describe('Toggle', () => {
  it('reflects checked state and toggles on click', async () => {
    const user = userEvent.setup()
    const onChange = vi.fn()
    render(<Toggle checked={false} onChange={onChange} />)
    const toggle = screen.getByRole('switch')
    expect(toggle).toHaveAttribute('aria-checked', 'false')
    await user.click(toggle)
    expect(onChange).toHaveBeenCalledWith(true)
  })
})

describe('Select', () => {
  it.each([
    { width: 460, height: 243, x: 300, y: 108 },
    { width: 180, height: 120, x: 60, y: 60 },
  ])('keeps compact menus inside the viewport and aligned to the trigger ($width × $height)', ({ width, height, x, y }) => {
    vi.stubGlobal('innerWidth', width)
    vi.stubGlobal('innerHeight', height)
    try {
      render(<Select size="sm" triggerLabel="Language" value="en" onChange={() => undefined}
        options={[{ value: 'en', label: 'English' }, { value: 'ja', label: 'Japanese' }]} />)
      const trigger = screen.getByRole('button')
      vi.spyOn(trigger, 'getBoundingClientRect').mockReturnValue(new DOMRect(x, y, 120, 22))
      fireEvent.click(trigger)
      const menu = screen.getByRole('listbox')
      const left = Number.parseFloat(menu.style.left)
      const menuWidth = Number.parseFloat(menu.style.width)
      const maxHeight = Number.parseFloat(menu.style.maxHeight)
      const bottom = Number.parseFloat(menu.style.bottom)
      expect(left).toBeGreaterThanOrEqual(8)
      expect(left + menuWidth).toBeLessThanOrEqual(Math.min(width - 8, x + 120))
      if (Number.isFinite(bottom)) {
        expect(height - bottom - maxHeight).toBeGreaterThanOrEqual(8)
      } else {
        expect(Number.parseFloat(menu.style.top) + maxHeight).toBeLessThanOrEqual(height - 8)
      }
    } finally {
      vi.unstubAllGlobals()
      vi.restoreAllMocks()
    }
  })

  it.each(['text', 'icon', 'labeled-icon'])('opens menu and selects an option (%s trigger)', async (mode) => {
    const user = userEvent.setup()
    const onChange = vi.fn()
    render(
      <Select
        ariaLabel="Option A"
        triggerIcon={mode !== 'text' ? <span aria-hidden>+</span> : undefined}
        triggerLabel={mode === 'labeled-icon' ? 'Current option' : undefined}
        value="a"
        onChange={onChange}
        options={[
          { value: 'a', label: 'Option A' },
          { value: 'b', label: 'Option B' },
        ]}
      />,
    )
    expect(screen.getByRole('button', { name: /Option A/i })).toBeInTheDocument()
    if (mode === 'labeled-icon') {
      expect(within(screen.getByRole('button', { name: 'Option A' })).getByText('Current option')).toBeVisible()
    }
    await user.click(screen.getByRole('button', { name: /Option A/i }))
    await user.click(screen.getByRole('option', { name: 'Option B' }))
    expect(onChange).toHaveBeenCalledWith('b')
  })

  it.each(['text', 'icon', 'labeled-icon'])('cannot open or change an option while its fieldset is disabled (%s trigger)', (mode) => {
    const onChange = vi.fn()
    const options = [{ value: 'a', label: 'Option A' }, { value: 'b', label: 'Option B' }]
    const triggerProps = { ariaLabel: 'Option A', triggerIcon: mode !== 'text' ? <span aria-hidden>+</span> : undefined, triggerLabel: mode === 'labeled-icon' ? 'Current option' : undefined }
    const view = render(<fieldset><Select {...triggerProps} value="a" onChange={onChange} options={options} /></fieldset>)
    const trigger = screen.getByRole('button', { name: 'Option A' })
    fireEvent.click(trigger)
    expect(screen.getByRole('listbox')).toBeInTheDocument()

    view.rerender(<fieldset disabled><Select {...triggerProps} value="a" onChange={onChange} options={options} /></fieldset>)
    expect(trigger).toBeDisabled()
    expect(screen.queryByRole('listbox')).not.toBeInTheDocument()
    fireEvent.keyDown(trigger, { key: 'ArrowDown' })
    fireEvent.click(trigger)
    expect(screen.queryByRole('listbox')).not.toBeInTheDocument()
    expect(onChange).not.toHaveBeenCalled()
  })

  it('clamps menu geometry within an open native dialog and closes only the menu on Escape even when dialog stops propagation', () => {
    vi.stubGlobal('innerWidth', 1280)
    vi.stubGlobal('innerHeight', 1080)
    const onDialogCancel = vi.fn()
    try {
      render(
        <dialog
          open
          aria-label="Host dialog"
          onKeyDown={(event) => {
            if (!event.currentTarget.querySelector('[data-own-escape]')) event.stopPropagation()
          }}
          onCancel={onDialogCancel}
        >
          <Select
            ariaLabel="Receiving topic"
            menuMinWidth={240}
            value=""
            placeholder="Choose topic"
            onChange={() => undefined}
            options={[
              { value: '1', label: 'Topic One' },
              { value: '2', label: 'Topic Two' },
              { value: '3', label: 'Topic Three' },
            ]}
          />
        </dialog>,
      )
      const dialog = screen.getByRole('dialog', { name: 'Host dialog' })
      const trigger = screen.getByRole('button', { name: 'Receiving topic' })
      vi.spyOn(dialog, 'getBoundingClientRect').mockReturnValue(new DOMRect(320, 200, 640, 680))
      // Trigger near bottom of 680px dialog (y=836..864), while outer viewport still has 216px below.
      vi.spyOn(trigger, 'getBoundingClientRect').mockReturnValue(new DOMRect(760, 836, 110, 28))

      fireEvent.click(trigger)
      const menu = screen.getByRole('listbox')
      const left = Number.parseFloat(menu.style.left)
      const width = Number.parseFloat(menu.style.width)
      const bottom = Number.parseFloat(menu.style.bottom)
      const maxHeight = Number.parseFloat(menu.style.maxHeight)

      expect(width).toBe(240)
      expect(left).toBeGreaterThanOrEqual(328)
      expect(left + width).toBeLessThanOrEqual(952)
      // Flips upward because space below inside dialog (872 - 864 - 6 = 2px) < desiredHeight.
      expect(Number.isFinite(bottom)).toBe(true)
      expect(1080 - bottom - maxHeight).toBeGreaterThanOrEqual(208)

      const firstOption = screen.getByRole('option', { name: 'Topic One' })
      expect(firstOption).toHaveFocus()
      const escapeEvent = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true })
      act(() => { firstOption.dispatchEvent(escapeEvent) })
      expect(escapeEvent.defaultPrevented).toBe(true)
      expect(onDialogCancel).not.toHaveBeenCalled()
      expect(trigger).toHaveAttribute('aria-expanded', 'false')
      expect(trigger).toHaveFocus()
    } finally {
      vi.unstubAllGlobals()
      vi.restoreAllMocks()
    }
  })

  it('closes the open menu and preserves trigger focus when an ancestor scroll container scrolls it out of view', () => {
    render(
      <div data-testid="scroller">
        <Select
          ariaLabel="Topic"
          value="a"
          onChange={() => undefined}
          options={[{ value: 'a', label: 'Option A' }]}
        />
      </div>,
    )
    const scroller = screen.getByTestId('scroller')
    const trigger = screen.getByRole('button', { name: 'Topic' })
    vi.spyOn(scroller, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 100, 400, 300))
    vi.spyOn(trigger, 'getBoundingClientRect').mockReturnValue(new DOMRect(20, 200, 180, 28))

    fireEvent.click(trigger)
    expect(screen.getByRole('option', { name: 'Option A' })).toHaveFocus()

    // Trigger scrolls above scroller top (bottom=95 <= top=100)
    vi.spyOn(trigger, 'getBoundingClientRect').mockReturnValue(new DOMRect(20, 67, 180, 28))
    fireEvent.scroll(scroller)
    expect(trigger).toHaveAttribute('aria-expanded', 'false')
    expect(trigger).toHaveFocus()
    vi.restoreAllMocks()
  })
})

describe('TextArea', () => {
  it('copies the selected text from its context menu', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined)
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: { writeText, readText: vi.fn().mockResolvedValue('pasted') },
    })

    render(<TextArea value="hello world" onChange={() => undefined} />)
    const field = screen.getByRole('textbox') as HTMLTextAreaElement

    field.setSelectionRange(0, 5)
    fireEvent.contextMenu(field, { clientX: 12, clientY: 20 })
    expect(screen.getByRole('menuitem', { name: '复制' })).toBeTruthy()
    expect(screen.getByRole('menuitem', { name: '剪切' })).toBeTruthy()
    expect(screen.getByRole('menuitem', { name: '粘贴' })).toBeTruthy()
    expect(screen.getByRole('menuitem', { name: '全选' })).toBeTruthy()

    fireEvent.click(screen.getByRole('menuitem', { name: '复制' }))
    expect(writeText).toHaveBeenCalledWith('hello')
  })

  it('associates its label with the textarea and exposes its description', async () => {
    const user = userEvent.setup()
    render(<FieldBlock label="Prompt" htmlFor="prompt">
      <TextArea id="prompt" value="hello" onChange={() => undefined} aria-describedby="hint" />
      <p id="hint">Describe the task</p>
    </FieldBlock>)
    const field = screen.getByRole('textbox', { name: 'Prompt', description: 'Describe the task' })
    await user.click(screen.getByText('Prompt'))
    expect(field).toHaveFocus()
  })

  it('keeps its context menu inside the closest open dialog and disables edits when read-only', () => {
    render(<dialog open aria-label="Outer"><dialog open aria-label="Editor">
      <TextArea value="hello" onChange={() => undefined} readOnly />
    </dialog></dialog>)
    const field = screen.getByRole('textbox') as HTMLTextAreaElement
    field.setSelectionRange(0, 5)
    fireEvent.contextMenu(field)
    const menu = screen.getByRole('menu')
    expect(menu.parentElement).toBe(screen.getByRole('dialog', { name: 'Editor' }))
    expect(screen.getByRole('menuitem', { name: '剪切' })).toBeDisabled()
    expect(screen.getByRole('menuitem', { name: '粘贴' })).toBeDisabled()
    expect(screen.getByRole('menuitem', { name: '复制' })).toBeEnabled()
  })

  it('does not offer editing actions when disabled', () => {
    render(<TextArea value="hello" onChange={() => undefined} disabled />)
    const field = screen.getByRole('textbox')
    expect(field).toBeDisabled()
    fireEvent.contextMenu(field)
    expect(screen.queryByRole('menu')).not.toBeInTheDocument()
  })

  it('closes a context menu when its fieldset becomes disabled', () => {
    const view = render(<fieldset><TextArea value="hello" onChange={() => undefined} /></fieldset>)
    fireEvent.contextMenu(screen.getByRole('textbox'))
    expect(screen.getByRole('menu')).toBeInTheDocument()
    view.rerender(<fieldset disabled><TextArea value="hello" onChange={() => undefined} /></fieldset>)
    expect(screen.getByRole('textbox')).toBeDisabled()
    expect(screen.queryByRole('menu')).not.toBeInTheDocument()
  })

  it('does not apply an outstanding paste after its fieldset becomes disabled', async () => {
    let resolvePaste!: (text: string) => void
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: { readText: () => new Promise<string>(resolve => { resolvePaste = resolve }) },
    })
    const onChange = vi.fn()
    const view = render(<fieldset><TextArea value="hello" onChange={onChange} /></fieldset>)
    fireEvent.contextMenu(screen.getByRole('textbox'))
    fireEvent.click(screen.getByRole('menuitem', { name: '粘贴' }))
    view.rerender(<fieldset disabled><TextArea value="hello" onChange={onChange} /></fieldset>)
    await act(async () => { resolvePaste('pasted') })
    expect(screen.getByRole('textbox')).toHaveValue('hello')
    expect(onChange).not.toHaveBeenCalled()
  })
})

describe('Select keyboard navigation', () => {
  const options = [
    { value: 'a', label: 'Alpha' },
    { value: 'b', label: 'Beta' },
    { value: 'c', label: 'Gamma' },
  ]

  it('opens on the current option, moves with the arrow keys and picks with Enter', async () => {
    const user = userEvent.setup()
    const onChange = vi.fn()
    render(<Select ariaLabel="Greek" value="a" onChange={onChange} options={options} />)
    const trigger = screen.getByRole('button', { name: 'Greek' })
    trigger.focus()
    await user.keyboard('{ArrowDown}')
    expect(screen.getByRole('option', { name: 'Alpha' })).toHaveFocus()
    await user.keyboard('{ArrowDown}{ArrowDown}{ArrowDown}')
    expect(screen.getByRole('option', { name: 'Gamma' })).toHaveFocus()
    await user.keyboard('{Home}b')
    expect(screen.getByRole('option', { name: 'Beta' })).toHaveFocus()
    await user.keyboard('{Enter}')
    expect(onChange).toHaveBeenCalledWith('b')
    expect(trigger).toHaveFocus()
  })

  it('closes on Tab and Escape and returns focus to the trigger without changing the value', async () => {
    const user = userEvent.setup()
    const onChange = vi.fn()
    render(<Select ariaLabel="Greek" value="a" onChange={onChange} options={options} />)
    const trigger = screen.getByRole('button', { name: 'Greek' })
    for (const closeKey of ['{Tab}', '{Escape}']) {
      await user.click(trigger)
      expect(trigger).toHaveAttribute('aria-expanded', 'true')
      await user.keyboard(`{ArrowDown}${closeKey}`)
      expect(trigger).toHaveAttribute('aria-expanded', 'false')
      expect(trigger).toHaveFocus()
    }
    expect(onChange).not.toHaveBeenCalled()
  })
})

describe('SearchInput', () => {
  it('shows a clear button only when there is text, clears and refocuses the field', async () => {
    const user = userEvent.setup()
    const onChange = vi.fn()
    const view = render(<SearchInput value="" onChange={onChange} placeholder="Search" clearLabel="Clear" />)
    expect(screen.queryByRole('button', { name: 'Clear' })).not.toBeInTheDocument()
    view.rerender(<SearchInput value="abc" onChange={onChange} placeholder="Search" clearLabel="Clear" />)
    await user.click(screen.getByRole('button', { name: 'Clear' }))
    expect(onChange).toHaveBeenCalledWith('')
    expect(screen.getByPlaceholderText('Search')).toHaveFocus()
  })
})

describe('Checkbox', () => {
  it('toggles through its label and exposes the indeterminate state', async () => {
    const user = userEvent.setup()
    const onChange = vi.fn()
    const view = render(<Checkbox checked={false} onChange={onChange}>Select all</Checkbox>)
    const box = screen.getByRole('checkbox', { name: 'Select all' }) as HTMLInputElement
    await user.click(screen.getByText('Select all'))
    expect(onChange).toHaveBeenCalledWith(true, expect.anything())
    view.rerender(<Checkbox checked={false} indeterminate onChange={onChange}>Select all</Checkbox>)
    expect(box.indeterminate).toBe(true)
  })

  it('does not change while disabled', async () => {
    const user = userEvent.setup()
    const onChange = vi.fn()
    render(<Checkbox checked onChange={onChange} disabled ariaLabel="Locked" />)
    await user.click(screen.getByRole('checkbox', { name: 'Locked' }))
    expect(onChange).not.toHaveBeenCalled()
  })
})
