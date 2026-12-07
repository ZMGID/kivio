// Read the same settled revision used by desktop history probes.
import fs from 'node:fs'
import path from 'node:path'
import { createRequire } from 'node:module'

const require = createRequire(import.meta.url)

export function readConversation(dataDir, id) {
  const file = path.join(dataDir, 'conversations', id)
  if (fs.existsSync(file + '.sqlite3')) {
    const { DatabaseSync } = require('node:sqlite')
    const db = new DatabaseSync(file + '.sqlite3', { readOnly: true })
    try {
      return JSON.parse(db.prepare('SELECT payload FROM conversation_document').get().payload)
    } finally {
      db.close()
    }
  }
  try { return JSON.parse(fs.readFileSync(file + '.json', 'utf8')) }
  catch (error) {
    if (error.code === 'ENOENT') return null
    throw error
  }
}
