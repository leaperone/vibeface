const units = ["字节", "KB", "MB", "GB"]

/** UTF-8 byte length of a JS string without allocating a TextEncoder buffer. Unpaired surrogates count as U+FFFD (3 bytes), matching TextEncoder. */
export function utf8ByteLength(value: string): number {
  let count = 0
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i)
    if (code < 0x80) count += 1
    else if (code < 0x800) count += 2
    else if (code >= 0xd800 && code <= 0xdbff) {
      if (i + 1 < value.length) {
        const next = value.charCodeAt(i + 1)
        if (next >= 0xdc00 && next <= 0xdfff) {
          count += 4
          i += 1
          continue
        }
      }
      count += 3
    } else count += 3
  }
  return count
}

/** Decimal file sizes. Use floor for a limit so the label never promises more bytes than fit. */
export function formatByteSize(bytes: number, { rounding = "nearest" }: { rounding?: "nearest" | "floor" } = {}): string {
  let unit = 0
  let divisor = 1
  while (unit < units.length - 1 && bytes >= divisor * 1000) {
    unit += 1
    divisor *= 1000
  }
  if (unit === 0) return `${bytes} ${units[unit]}`

  const value = bytes / divisor
  const digits = value < 10 ? 1 : 0
  const scale = 10 ** digits
  const displayed = rounding === "floor" ? Math.floor(bytes / (divisor / scale)) / scale : value
  return `${displayed.toFixed(digits)} ${units[unit]}`
}
