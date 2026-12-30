import { AppState, Platform as Native } from 'react-native'
import { File } from 'expo-file-system'
import * as DocumentPicker from 'expo-document-picker'
import * as Network from 'expo-network'
import * as Notifications from 'expo-notifications'
import * as SecureStore from 'expo-secure-store'
import * as Sharing from 'expo-sharing'
import { storage, store } from './storage'
import { lan as nativeLan, secure, type NativeIdentity } from '@vibeface/secure-native'
import { mobileOutbox } from './outbox'
import type { Lan, Notifier, Permission, Platform } from '@vibeface/client/lib/platform.ts'
import { createTransport, type DeviceKeys } from '@vibeface/client/lib/transport.ts'
import { clearLogs } from '@vibeface/client/lib/web-log.ts'
import { lostKeyText } from '@vibeface/client/identity/copy.ts'
import { notificationPreferences } from '@vibeface/client/workspace/system-notifications.ts'
import { clearConversationCacheMemory } from '@vibeface/client/workspace/conversation-cache.ts'
import LanBrowser from '../../modules/lan-browser'
import { privateFiles } from './files'
import { removeAssistantKey } from './assistant-key'
import { runEraseHooks } from './erase-hooks'
import { notificationOpenings } from './notification-opens'
import { nativeDeliveryReservations } from './delivery-reservations'
import { remoteNotifications } from './remote-notifications'

const secretKey = 'vibeface.device-secret'
const createdKey = 'vibeface.device-created'
const outbox = mobileOutbox(store, secure, privateFiles)
/** The same app runs on iPad, which calls itself a tablet, as the shared device forms do. */
export const tablet = Native.OS === 'ios' && Native.isPad
export const self = tablet ? '这台平板' : '这台手机'
export const defaultName = tablet ? '我的 iPad' : '我的手机'
const lostKeyMessage = lostKeyText(self)

let identity: NativeIdentity | undefined
/** The device secret lives in the Keychain / Keystore, readable only by this app on this device. */
const phoneKeys: DeviceKeys = {
  async load({ replaceLostKey, existingOnly }) {
    const saved = await SecureStore.getItemAsync(secretKey)
    if (saved) identity = secure.Identity.fromSecretHex(saved)
    else {
      if (existingOnly || store.getString(createdKey) === 'true' && !replaceLostKey) throw Object.assign(new Error(lostKeyMessage), { code: 'key_lost' })
      const created = secure.Identity.generate()
      await SecureStore.setItemAsync(secretKey, created.secretHex(), { keychainAccessible: SecureStore.AFTER_FIRST_UNLOCK_THIS_DEVICE_ONLY })
      store.set(createdKey, 'true')
      identity = created
    }
    return { deviceId: identity.deviceId() }
  },
  async remove() {
    await SecureStore.deleteItemAsync(secretKey)
    identity?.free()
    identity = undefined
  },
  async sign(message) {
    if (!identity) throw new Error(`${self}还没准备好，重新打开 Vibeface 再试。`)
    return identity.signMessage(message)
  },
}

Notifications.setNotificationHandler({
  // Expo asks how to present a foreground delivery. The live workspace owns that UI.
  handleNotification: async () => ({ shouldShowBanner: false, shouldShowList: false, shouldPlaySound: false, shouldSetBadge: false }),
})
// Its own Android channel, so system settings show Vibeface's name for these alerts; iOS ignores channels.
const channelId = 'vibeface'
const silentChannelId = 'vibeface-silent'
void Notifications.setNotificationChannelAsync(channelId, { name: '回答与进展', importance: Notifications.AndroidImportance.HIGH, sound: 'default' }).catch(() => {})
void Notifications.setNotificationChannelAsync(silentChannelId, { name: '回答与进展（静音）', importance: Notifications.AndroidImportance.HIGH, sound: null, enableVibrate: false }).catch(() => {})
const openings = notificationOpenings(storage)
const receiveOpening = (response: Notifications.NotificationResponse) => {
  const { request } = response.notification
  openings.receive(`${request.identifier}:${response.notification.date}:${response.actionIdentifier}`, request.content.data?.destination)
}
// Android 13+ reports a never-asked permission as denied; canAskAgain tells it apart from a real refusal.
const permission = ({ status, canAskAgain }: { status: string; canAskAgain: boolean }): Permission =>
  status === 'undetermined' || (status === 'denied' && canAskAgain) ? 'default' : status as Permission

const notifier: Notifier = {
  name: '系统通知',
  permission: async () => permission(await Notifications.getPermissionsAsync()),
  request: async () => permission(await Notifications.requestPermissionsAsync()),
  watchOpen(listener) {
    const stop = openings.watch(listener)
    const response = Notifications.addNotificationResponseReceivedListener(receiveOpening)
    const foreground = AppState.addEventListener('change', state => { if (state === 'active') void openings.flush() })
    let active = true
    void Notifications.getLastNotificationResponseAsync().then(response => { if (active && response) receiveOpening(response) }, () => {})
    return () => { active = false; response.remove(); foreground.remove(); stop() }
  },
  replayOpen() { void openings.flush() },
  async show({ title, body, tag, destination }) {
    const settings = notificationPreferences(storage, destination.network_id).read()
    await privateFiles.run(async (current) => {
      if (!current()) throw new Error('应用内数据正在清除。')
      if (AppState.currentState !== 'background') return
      await Notifications.scheduleNotificationAsync({ identifier: tag, content: { title, body, data: { destination }, ...(settings.sound ? { sound: 'default' } : {}) }, trigger: { channelId: settings.sound ? channelId : silentChannelId } })
    })
  },
}

/** Nodes on this LAN over mDNS, browsed only while the app is in the foreground. */
const lan: Lan = {
  watch(listener) {
    let browsing: { remove(): void } | null = null
    const follow = (state: string | null | undefined) => {
      if (state === 'active' && !browsing) { nativeLan.prepare(); browsing = LanBrowser.addListener('onChange', ({ services }) => listener(services)) }
      if (state === 'background' && browsing) { browsing.remove(); browsing = null; listener([]) }
    }
    follow(AppState.currentState)
    const app = AppState.addEventListener('change', follow)
    return () => { app.remove(); browsing?.remove() }
  },
  names: nativeLan.names,
}

const transport = createTransport(secure, phoneKeys, nativeLan.dial)
const inputLocks = new Map<string, Promise<unknown>>()
async function inputLock<T>(name: string, save: () => Promise<T>): Promise<T> {
  const prior = inputLocks.get(name) ?? Promise.resolve()
  const run = prior.catch(() => {}).then(save)
  inputLocks.set(name, run)
  try { return await run }
  finally { if (inputLocks.get(name) === run) inputLocks.delete(name) }
}

export const mobilePlatform: Platform = {
  conversationCache: true,
  explicitMessageRead: true,
  secure,
  transport,
  storage,
  reserveDeliveryIntent: nativeDeliveryReservations,
  outbox,
  inputLock,
  notifier,
  sessionNotifications: false,
  onForeground(listener) {
    const subscription = AppState.addEventListener('change', (state) => { if (state === 'active') listener() })
    return () => subscription.remove()
  },
  onBackground(listener) {
    const subscription = AppState.addEventListener('change', (state) => { if (state !== 'active') listener() })
    return () => subscription.remove()
  },
  foreground: () => AppState.currentState === 'active',
  onNetworkChange(listener) {
    let last: string | null = null
    const subscription = Network.addNetworkStateListener(({ type, isConnected }) => {
      const now = `${type} ${isConnected}`
      if (now === last) return
      last = now
      try { nativeLan.networkChange() } catch {}
      listener(isConnected !== false)
    })
    return () => subscription.remove()
  },
  native: { endpointId: nativeLan.endpointId },
  recoveryStorage: privateFiles.recoveryStorage,
  async saveRecovery(bytes, name) {
    await privateFiles.run(async (current) => {
      privateFiles.recovery.create({ idempotent: true, intermediates: true })
      const file = new File(privateFiles.recovery, name)
      await file.write(bytes)
      if (!current()) return
      if (!await Sharing.isAvailableAsync()) throw new Error('这个设备无法打开分享。应用内已保留恢复副本，请稍后重新另存。')
      if (current()) await Sharing.shareAsync(file.uri, { mimeType: 'application/json', dialogTitle: '另存恢复文件副本' })
    })
  },
  files: {
    async pick() {
      return privateFiles.run(async (current) => {
        const picked = await DocumentPicker.getDocumentAsync({ copyToCacheDirectory: true, multiple: false })
        const asset = picked.assets?.[0]
        if (picked.canceled || !asset) return null
        let candidate: File | undefined
        try {
          try {
            if (!current()) return null
            const file = await privateFiles.retain(asset.uri)
            candidate = file
            if (!current()) { privateFiles.release(file.uri); candidate = undefined; return null }
            return { ...privateFiles.ownedFile(file), name: asset.name }
          } finally { privateFiles.releasePicker(asset.uri) }
        } catch (cause) {
          try { if (candidate) privateFiles.release(candidate.uri) }
          catch (cleanup) { throw new AggregateError([cause, cleanup], '未能选择文件或清理选择副本。') }
          throw cause
        }
      })
    },
    async save(bytes, name) {
      return privateFiles.run<'saved'>(async (current) => {
        const directory = privateFiles.transfers
        directory.create({ idempotent: true, intermediates: true })
        const file = new File(directory, `${crypto.randomUUID()}-${name}`)
        file.create()
        await file.write(bytes)
        const saved = await file.bytes()
        if (saved.length !== bytes.length) throw new Error('保存后的文件对不上，重新取回再试。')
        for (let i = 0; i < saved.length; i += 1) {
          if (saved[i] !== bytes[i]) throw new Error('保存后的文件对不上，重新取回再试。')
        }
        if (current() && await Sharing.isAvailableAsync() && current()) await Sharing.shareAsync(file.uri, { mimeType: 'application/octet-stream', dialogTitle: '导出文件副本' })
        return 'saved'
      })
    },
  },
  self,
  lan,
  async erase() {
    await privateFiles.erase(async () => {
      await removeAssistantKey()
      await transport.forgetClient()
      await Notifications.dismissAllNotificationsAsync()
      await Notifications.clearLastNotificationResponseAsync()
      openings.clear()
      Sharing.clearSharedPayloads()
      store.clearAll()
      if (typeof clearConversationCacheMemory === 'function') clearConversationCacheMemory(storage)
      if (typeof remoteNotifications?.reset === 'function') remoteNotifications.reset()
      if (typeof runEraseHooks === 'function') runEraseHooks()
      clearLogs()
    })
    outbox.reset()
  },
}
