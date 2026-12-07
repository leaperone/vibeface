const HEX: readonly string[] = Array.from({ length: 256 }, (_, byte) => byte.toString(16).padStart(2, '0'))
const BASE64_ALPHABET = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/'
const BASE64_DECODE = (() => {
  const table = new Int8Array(128).fill(-1)
  for (let i = 0; i < BASE64_ALPHABET.length; i += 1) table[BASE64_ALPHABET.charCodeAt(i)] = i
  return table
})()

/** Encodes independent blocks of complete base64 triplets without a file-sized binary string. */
export function bytesToBase64(bytes: Uint8Array): string {
  const blocks: string[] = []
  const blockBytes = 3 * 8192
  for (let offset = 0; offset < bytes.length; offset += blockBytes) {
    blocks.push(btoa(String.fromCharCode(...bytes.subarray(offset, offset + blockBytes))))
  }
  return blocks.join('')
}

/** Uses the runtime's base64 decoder; domain boundaries decide whether canonical input is required. */
export function base64ToBytes(value: string): Uint8Array<ArrayBuffer> {
  const binary = atob(value)
  const bytes = new Uint8Array(binary.length)
  for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i)
  return bytes
}

/** Single-pass canonical RFC 4648 base64 validator and decoder (returns null on non-canonical input). */
export function decodeCanonicalBase64(value: string): Uint8Array<ArrayBuffer> | null {
  const len = value.length
  if (len === 0) return new Uint8Array(0)
  if ((len & 3) !== 0) return null
  const pad = value.charCodeAt(len - 1) === 61 ? (value.charCodeAt(len - 2) === 61 ? 2 : 1) : 0
  const outLen = (len >> 2) * 3 - pad
  const out = new Uint8Array(outLen)
  const fullEnd = pad > 0 ? len - 4 : len
  let outPos = 0
  for (let i = 0; i < fullEnd; i += 4) {
    const c0 = value.charCodeAt(i)
    const c1 = value.charCodeAt(i + 1)
    const c2 = value.charCodeAt(i + 2)
    const c3 = value.charCodeAt(i + 3)
    if ((c0 | c1 | c2 | c3) > 127) return null
    const a = BASE64_DECODE[c0]
    const b = BASE64_DECODE[c1]
    const c = BASE64_DECODE[c2]
    const d = BASE64_DECODE[c3]
    if ((a | b | c | d) < 0) return null
    out[outPos] = (a << 2) | (b >> 4)
    out[outPos + 1] = ((b & 15) << 4) | (c >> 2)
    out[outPos + 2] = ((c & 3) << 6) | d
    outPos += 3
  }
  if (pad === 1) {
    const c0 = value.charCodeAt(fullEnd)
    const c1 = value.charCodeAt(fullEnd + 1)
    const c2 = value.charCodeAt(fullEnd + 2)
    if ((c0 | c1 | c2) > 127) return null
    const a = BASE64_DECODE[c0]
    const b = BASE64_DECODE[c1]
    const c = BASE64_DECODE[c2]
    if ((a | b | c) < 0 || (c & 3) !== 0) return null
    out[outPos] = (a << 2) | (b >> 4)
    out[outPos + 1] = ((b & 15) << 4) | (c >> 2)
  } else if (pad === 2) {
    const c0 = value.charCodeAt(fullEnd)
    const c1 = value.charCodeAt(fullEnd + 1)
    if ((c0 | c1) > 127) return null
    const a = BASE64_DECODE[c0]
    const b = BASE64_DECODE[c1]
    if ((a | b) < 0 || (b & 15) !== 0) return null
    out[outPos] = (a << 2) | (b >> 4)
  }
  return out
}

export function bytesToHex(bytes: Uint8Array): string {
  let out = ''
  for (let i = 0; i < bytes.length; i += 1) out += HEX[bytes[i]]
  return out
}

export async function sha256Hex(bytes: Uint8Array): Promise<string> {
  const input: Uint8Array<ArrayBuffer> = bytes.buffer instanceof ArrayBuffer
    ? (bytes as Uint8Array<ArrayBuffer>)
    : new Uint8Array(bytes)
  return bytesToHex(new Uint8Array(await crypto.subtle.digest('SHA-256', input)))
}
