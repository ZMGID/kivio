import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import test from 'node:test'
import { withProbeRequest } from './probe-request.mjs'

function temporaryInbox(t) {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'kivio-probe-inbox-'))
  t.after(() => fs.rmSync(directory, { recursive: true, force: true }))
  return directory
}

function legacyConsume(directory) {
  const slot = path.join(directory, 'request.json')
  const raw = fs.readFileSync(slot, 'utf8')
  fs.renameSync(slot, path.join(directory, 'request.consumed'))
  try {
    const { id, prompt } = JSON.parse(raw)
    return typeof prompt === 'string' ? { id, prompt } : null
  } catch (error) {
    if (error instanceof SyntaxError) return null
    throw error
  }
}

test('independent producers contend for the legacy slot and detect its immediate reuse', { timeout: 10_000 }, async (t) => {
  const directory = temporaryInbox(t)
  const first = { id: 'same-id', prompt: 'first' }
  const replacement = { id: 'same-id', prompt: 'replacement' }
  const moduleUrl = new URL('./probe-request.mjs', import.meta.url).href
  const producer = spawn(process.execPath, ['--input-type=module', '-e', `
    import { once } from 'node:events'
    import { withProbeRequest } from ${JSON.stringify(moduleUrl)}
    let claimedAfterReuse
    await withProbeRequest(process.argv[1], ${JSON.stringify(first)}, 9000, async (claimed) => {
      process.send('published')
      await once(process, 'message')
      claimedAfterReuse = claimed()
      throw new Error('producer wait failed')
    }).catch((error) => {
      if (error.message !== 'producer wait failed') throw error
    })
    process.send({ claimedAfterReuse }, () => process.disconnect())
  `, directory], { stdio: ['ignore', 'ignore', 'inherit', 'ipc'] })
  const exited = once(producer, 'exit')
  t.after(() => producer.kill())

  const [published] = await once(producer, 'message')
  assert.equal(published, 'published')
  await assert.rejects(withProbeRequest(directory, replacement, 9000, async () => {}), { code: 'EEXIST' })
  assert.deepEqual(legacyConsume(directory), first)
  await withProbeRequest(directory, replacement, 9000, async () => {
    const observed = once(producer, 'message')
    producer.send('stop waiting')
    const [receipt] = await observed
    assert.deepEqual(receipt, { claimedAfterReuse: true })
    assert.deepEqual(await exited, [0, null])
    assert.deepEqual(legacyConsume(directory), replacement)
  })
  assert.deepEqual(fs.readdirSync(directory), ['request.consumed'])
})

test('legacy watcher can reopen after a timed-out request without executing it', async (t) => {
  const directory = temporaryInbox(t)
  await assert.rejects(withProbeRequest(directory, { id: 'timed-out', prompt: 'must not run' }, 10, async () => {
    await new Promise((resolve) => setTimeout(resolve, 10))
    throw new Error('claim timed out')
  }), /claim timed out/)
  assert.equal(legacyConsume(directory), null)
})
