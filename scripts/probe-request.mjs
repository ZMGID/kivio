import fs from 'node:fs'
import path from 'node:path'

export function publishRequest(directory, request) {
  const temporary = path.join(directory, `${request.id}.tmp`)
  fs.writeFileSync(temporary, JSON.stringify(request), { flag: 'wx' })
  try {
    // A hard link publishes a complete file and refuses to replace a pending request.
    fs.linkSync(temporary, path.join(directory, 'request.json'))
  } finally {
    fs.unlinkSync(temporary)
  }
}
