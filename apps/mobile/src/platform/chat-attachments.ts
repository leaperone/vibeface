import { sha256Hex } from '@vibeface/client/lib/byte-codec.ts'
import type { Attachment } from '@vibeface/client/chat/types.ts'

type AttachmentPage = { bytes: Uint8Array; next_offset: number | null; size: number }
export type ReadAttachment = (attachment: Attachment, offset: number) => Promise<AttachmentPage>
const limit = 64 * 1024 * 1024
const nameEncoder = new TextEncoder()

export function validAttachment(attachment: Attachment) {
  return /^[a-f0-9]{64}$/.test(attachment.hash) && Number.isSafeInteger(attachment.size) && attachment.size > 0 && attachment.size <= limit
    && attachment.name.length > 0 && nameEncoder.encode(attachment.name).length <= 255 && !/[/\\\p{Cc}\p{Cs}]/u.test(attachment.name)
}
export async function verifyAttachment(attachment: Attachment, bytes: Uint8Array) {
  if (!validAttachment(attachment) || bytes.length !== attachment.size || await sha256Hex(bytes) !== attachment.hash) throw new Error('附件内容与消息记录不符，请重新下载。')
  return bytes
}
/** The callback is scoped by the route to its network and conversation. No URL is inferred from a hash. */
export async function downloadAttachment(attachment: Attachment, read: ReadAttachment, progress?: (received: number) => void) {
  if (!validAttachment(attachment)) throw new Error('附件记录无效，无法打开。')
  const bytes = new Uint8Array(attachment.size)
  let offset = 0
  while (offset < attachment.size) {
    const page = await read(attachment, offset)
    const end = offset + page.bytes.length
    if (page.size !== attachment.size || end > attachment.size || end <= offset || (page.next_offset !== null && (!Number.isSafeInteger(page.next_offset) || page.next_offset !== end || end === attachment.size)) || (page.next_offset === null && end !== attachment.size)) throw new Error('附件下载不完整，请重试。')
    bytes.set(page.bytes, offset)
    offset = end
    progress?.(offset)
  }
  return verifyAttachment(attachment, bytes)
}
/** Only formats identified from verified bytes can enter native Image. SVG and web content stay files. */
export function attachmentImageType(bytes: Uint8Array): 'image/png' | 'image/jpeg' | 'image/gif' | 'image/webp' | null {
  if (bytes.length >= 8 && bytes[0] === 137 && bytes[1] === 80 && bytes[2] === 78 && bytes[3] === 71 && bytes[4] === 13 && bytes[5] === 10 && bytes[6] === 26 && bytes[7] === 10) return 'image/png'
  if (bytes.length >= 3 && bytes[0] === 255 && bytes[1] === 216 && bytes[2] === 255) return 'image/jpeg'
  if (bytes.length >= 6 && bytes[0] === 71 && bytes[1] === 73 && bytes[2] === 70 && bytes[3] === 56 && (bytes[4] === 55 || bytes[4] === 57) && bytes[5] === 97) return 'image/gif'
  if (bytes.length >= 12 && bytes[0] === 82 && bytes[1] === 73 && bytes[2] === 70 && bytes[3] === 70 && bytes[8] === 87 && bytes[9] === 69 && bytes[10] === 66 && bytes[11] === 80) return 'image/webp'
  return null
}
export function attachmentSize(size: number) {
  return size < 1000 ? `${size} 字节` : size < 1000000 ? `${(size / 1000).toFixed(1)} KB` : `${(size / 1000000).toFixed(1)} MB`
}
