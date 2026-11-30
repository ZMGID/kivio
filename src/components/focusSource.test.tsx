import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it, beforeAll } from 'vitest'

const bootstrapSource = readFileSync(resolve(process.cwd(), 'public/input-bootstrap.js'), 'utf8')

describe('input-bootstrap focus source tracking', () => {
  beforeAll(() => {
    window.eval(bootstrapSource)
  })

  it('starts in pointer mode and ignores typing, Enter, Escape, and text caret arrows', () => {
    const root = document.documentElement
    root.dispatchEvent(new Event('pointerdown', { bubbles: true }))
    expect(root.dataset.focusSource).toBe('pointer')

    const textInput = document.createElement('input')
    textInput.type = 'text'
    const textarea = document.createElement('textarea')
    const editable = document.createElement('div')
    Object.defineProperty(editable, 'isContentEditable', { value: true })
    document.body.append(textInput, textarea, editable)

    try {
      for (const key of ['a', 'Enter', 'Escape', 'Backspace', ' ']) {
        textInput.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true }))
        expect(root.dataset.focusSource).toBe('pointer')
      }
      for (const el of [textInput, textarea, editable]) {
        for (const key of ['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Home', 'End']) {
          el.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true }))
          expect(root.dataset.focusSource).toBe('pointer')
        }
      }
      document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))
      document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))
      expect(root.dataset.focusSource).toBe('pointer')
    } finally {
      textInput.remove()
      textarea.remove()
      editable.remove()
    }
  })

  it('enters keyboard mode on Tab and non-text navigation keys, and returns on pointerdown', () => {
    const root = document.documentElement
    const textInput = document.createElement('input')
    textInput.type = 'text'
    const checkbox = document.createElement('input')
    checkbox.type = 'checkbox'
    const button = document.createElement('button')
    document.body.append(textInput, checkbox, button)

    try {
      root.dispatchEvent(new Event('pointerdown', { bubbles: true }))
      textInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true }))
      expect(root.dataset.focusSource).toBe('keyboard')

      root.dispatchEvent(new Event('pointerdown', { bubbles: true }))
      expect(root.dataset.focusSource).toBe('pointer')

      button.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }))
      expect(root.dataset.focusSource).toBe('keyboard')

      root.dispatchEvent(new Event('pointerdown', { bubbles: true }))
      checkbox.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }))
      expect(root.dataset.focusSource).toBe('keyboard')

      root.dispatchEvent(new Event('pointerdown', { bubbles: true }))
      button.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', ctrlKey: true, bubbles: true }))
      expect(root.dataset.focusSource).toBe('pointer')
    } finally {
      textInput.remove()
      checkbox.remove()
      button.remove()
    }
  })
})
