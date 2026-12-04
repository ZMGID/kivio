import { randomUUID } from 'node:crypto'
import fs from 'node:fs'
import path from 'node:path'

export async function withProbeRequest(directory, request, claimTimeoutMs, wait) {
  const slot = path.join(directory, 'request.json')
  const owner = path.join(directory, `.request-owner-${randomUUID()}`)
  const claimBeforeMs = Date.now() + Math.ceil(claimTimeoutMs)
  const file = fs.openSync(owner, 'wx')
  try {
    try {
      fs.writeFileSync(file, JSON.stringify({ ...request, claimBeforeMs }))
    } finally {
      fs.closeSync(file)
    }
    const { dev, ino } = fs.statSync(owner, { bigint: true })
    // Publish the complete request without overwriting a pending request.
    fs.linkSync(owner, slot)
    const claimed = () => {
      const current = fs.statSync(slot, { bigint: true, throwIfNoEntry: false })
      return current?.dev !== dev || current.ino !== ino
    }
    try {
      return await wait(claimed)
    } finally {
      // Timeout revokes the original inode, even if the slot was reused since the check.
      if (!claimed()) fs.truncateSync(owner, 0)
    }
  } finally {
    fs.unlinkSync(owner)
  }
}
