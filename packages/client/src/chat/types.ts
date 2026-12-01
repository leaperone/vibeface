import type { FailureKind } from "../lib/errors.ts"
import type { InputIntent, InputReceipt, InputTarget, SteerOutcome } from "../workspace/types.ts"
import type { OutboxRecord } from "../lib/outbox.ts"

export type ReplyStatus = "completed" | "stopped" | "interrupted" | "failed"
/** A file on a user's message: hex SHA-256, byte size and its cleaned file name. */
export type Attachment = { hash: string; size: number; name: string }
export type TranscriptMessage = {
  message_id: string
  role: string
  text: string
  event_hash: string
  /** The verified event author; absent on an input that is only held locally. */
  author?: string
  created_at_ms: number
  in_reply_to?: string
  status?: ReplyStatus
  /** On a failed or interrupted reply: why, as a kind; the original text stays on its device. */
  failure?: FailureKind
  attachments?: Attachment[]
  /** On a user message: the question it answers. */
  answers?: string
  /** Its place in the conversation's shared order. */
  rank?: string
  /** On a `bot` message: the other bot that wrote it. */
  sender?: { conversation_id: string; name: string }
  target?: InputTarget
  /** The message_id of an earlier message in this conversation that this one replies to. */
  quotes?: string
  /** The start of the quoted message, at most 200 characters; absent when this device does not hold it. */
  quoted?: QuotedMessage
}
export type QuotedMessage = { role: string; text: string }
/**
 * A transcript message as a chat draws it, or one shown before the network holds it: `sending`, `streaming` or `interrupted`,
 * or a message waiting behind the running reply (`queued`), being taken into it (`merging`), or `merged` with `merged` as the outcome.
 */
export type ChatMessage = TranscriptMessage & { state?: 'sending' | 'streaming' | 'interrupted' | 'queued' | 'merging' | 'merged'; merged?: SteerOutcome }
export type PendingMessage = {
  message_id: string
  conversation_id: string
  text: string
  report_results: boolean
  target: InputTarget
  intent: InputIntent
  sequence: number
  expected_revision?: number
  attachments?: Attachment[]
  quotes?: string
  created_at_ms: number
  delivery: 'saved' | 'uploading' | 'submitting' | 'accepted' | 'unknown'
  receipt?: InputReceipt
  /** The entry's refusal, kept so the person can drop it; a lost answer leaves this unset. */
  rejected?: string
  rejection_code?: OutboxRecord<'message'>['rejection_code']
} & Pick<OutboxRecord<'message'>, 'entry_device_id' | 'release_expected_event' | 'release_command_id'>
export type MessageRequest = Pick<PendingMessage, "conversation_id" | "message_id" | "text" | "report_results" | "target" | "intent" | "sequence" | "expected_revision" | "attachments" | "quotes">
