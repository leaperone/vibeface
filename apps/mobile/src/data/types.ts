import type { ReplyPresence } from '@vibeface/client/chat/presence.ts'
import type { OwnedPickedFile } from '../platform/files'
import type { ChatMessage as TranscriptChatMessage } from '@vibeface/client/chat/types.ts'
import type { useDevice } from '@vibeface/client/identity/context.tsx'
import type { ConnectionPath } from '@vibeface/client/lib/entrances.ts'
import type { AnswerResult, BotReadiness, BotRecord, InputOptions, Question } from '@vibeface/client/workspace/types.ts'

export type { Question }

/**
 * How this phone reaches its network right now. `entry`: the device it goes through, as the person named it; `path`: on
 * the LAN, straight across networks or through a Gateway, null with no session; `retryAt`: when the next reconnect starts.
 */
export type Connection = { state: 'connecting' | 'reconnecting' | 'online' | 'syncing' | 'offline'; entry: string; path: ConnectionPath | null; retryAt: number | null }

/**
 * Where this phone stands with the network. `joining`: the invitation went out and an admin must allow it;
 * `code` is the safety code both screens show, null until the admin starts the comparison.
 */
export type Session =
  | { phase: 'unjoined' }
  | { phase: 'joining'; code: string | null; admin?: string }
  | { phase: 'ready' }

/** The shared chat message; `detail`: a failed reply's original error from the device. */
export type ChatMessage = TranscriptChatMessage & { detail?: string }

/**
 * One bot's chat as the screen draws it. `presence`: what is recorded about the reply to the newest message, from the send onward.
 * `stoppable`: the running reply can be cancelled. `blocked`: why sending is off right now, or null when it is allowed.
 */
export type Conversation = {
  origin: { kind: 'cache'; savedAt: number } | { kind: 'network' }
  messages: ChatMessage[]
  /** Questions before the message written after them, and those asked after the last. */
  before: ReadonlyMap<string, Question[]>
  rest: Question[]
  /** Question ID to the message answering it; `hidden`: those messages, which show inside their question. */
  answers: ReadonlyMap<string, string>
  hidden: ReadonlySet<string>
  /** The row 新消息 sits above: what this chat's badge counted, from its first in the order shown. */
  unread: string | null
  replying: boolean
  presence: ReplyPresence | null
  stoppable: boolean
  blocked: string | null
}

export type Attachment = { uri: string; name: string; size: number | null; mimeType: string | null }
export type PickedAttachment = Attachment & Omit<OwnedPickedFile, 'size'>
type OutgoingAttachment = Pick<PickedAttachment, 'name' | 'arrayBuffer'>

/** `bot`: how the device's bot stands right now, `null` with none; removing it stops that bot. `online`: known for computers only. */
export type Member = { device_id: string; name: string; kind: 'node' | 'client'; admin: boolean; online: boolean | undefined; current: boolean; entry: boolean; bot: BotReadiness | null }

/**
 * How the main chat composer can send right now:
 * - `full`: online and writable; text, attachments, new tasks and all targets are accepted.
 * - `queue_main_text`: offline, reconnecting or aligning; plain `bot_main` text inputs (`intent: 'continue'`, no attachments) are signed and queued locally.
 * - `blocked`: sending is disabled for the given reason.
 */
export type MainSendMode =
  | { kind: 'full' }
  | { kind: 'queue_main_text'; reason: 'offline' | 'syncing' }
  | { kind: 'blocked'; reason: string }

type WorkspaceSnapshot = {
  networkId: string | null
  deviceId: string | null
  session: Session
  connection: Connection
  mainSendMode: MainSendMode
  bots: BotRecord[]
  /** The primary bot's conversation. */
  primary: string | null
  /** Unread replies and questions waiting on the person, per conversation. */
  unread: Record<string, number>
  /** Every question this network holds, answered ones included. */
  questions: Question[]
  members: Member[]
  /** Loaded chats by conversation; a chat appears once `open` has loaded it. */
  conversations: Record<string, Conversation>
}

export type WorkspaceActions = {
  join: ReturnType<typeof useDevice>['join']
  cancelJoin(): void
  /** Loads the chat and keeps it live while on screen; reading it acknowledges its notifications. */
  open(conversationId: string): () => void
  send(conversationId: string, text: string, attachments: readonly OutgoingAttachment[], options?: InputOptions): Promise<void>
  answer(question: Question, text: string): Promise<AnswerResult>
  /** Takes this phone out of the network; coming back takes a join link. */
  leave(): Promise<void>
}

export type Workspace = WorkspaceSnapshot & { actions: WorkspaceActions }
