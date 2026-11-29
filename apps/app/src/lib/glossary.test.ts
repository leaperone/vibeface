import assert from 'node:assert/strict'
import { readdirSync, readFileSync, statSync } from 'node:fs'
import { join } from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'

const glossaryFile = fileURLToPath(new URL('./glossary.ts', import.meta.url))
const keys = [...readFileSync(glossaryFile, 'utf8').matchAll(/^\s{2}([A-Za-z][A-Za-z0-9]*)\s*:/gm)].map((match) => match[1])

function sources(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const path = join(dir, name)
    if (statSync(path).isDirectory()) return sources(path)
    return /\.tsx?$/.test(name) && path !== glossaryFile ? [path] : []
  })
}

test('every glossary term has an importer', () => {
  const text = sources(fileURLToPath(new URL('..', import.meta.url))).map((file) => readFileSync(file, 'utf8')).join('\n')
  assert.deepEqual(keys.filter((key) => !text.includes(`terms.${key}`)), [])
})
