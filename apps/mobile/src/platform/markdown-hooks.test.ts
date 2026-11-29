import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import { fileURLToPath } from 'node:url'

test('Markdown keeps useMarkdown in a child so a live reply landing cannot change its hook count', () => {
  const source = readFileSync(fileURLToPath(new URL('../features/chat/markdown.tsx', import.meta.url)), 'utf8')
  const markdown = source.slice(source.indexOf('export function Markdown'), source.indexOf('const Parsed'))
  assert.equal(/useMarkdown\(/.test(markdown), false, 'useMarkdown must not run in Markdown after the streaming return')
  assert.match(source, /const Parsed = memo\(function Parsed/)
  assert.match(source, /useMarkdown\(text, options\)/)
  assert.match(markdown, /if \(streaming\) return/)
})
