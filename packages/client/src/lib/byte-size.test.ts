import assert from 'node:assert/strict'
import test from 'node:test'
import { formatByteSize, utf8ByteLength } from './byte-size.ts'

test('utf8ByteLength matches TextEncoder for ASCII, CJK, emoji and unpaired surrogates', () => {
  const encoder = new TextEncoder()
  const samples = [
    '',
    'a',
    'hello',
    '中',
    '模型列表',
    '🙂',
    'a🙂中',
    '\uD800',
    '\uD800a',
    'a\uD800',
    '\uDC00',
    '\uD800\uDC00',
    'surrogate \uD800 pair \uD83D\uDE00 end',
  ]
  for (const sample of samples) {
    assert.equal(utf8ByteLength(sample), encoder.encode(sample).length, sample)
  }
})

test('formatByteSize keeps decimal units', () => {
  assert.equal(formatByteSize(0), '0 字节')
  assert.equal(formatByteSize(999), '999 字节')
  assert.equal(formatByteSize(1000), '1.0 KB')
})
