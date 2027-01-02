import type { Member, PendingRecovery } from '../lib/node.ts'

/** Join, recovery and device copy the web and the phone show word for word. */
export const joinCopy = {
  waiting: '等待批准',
  checkingDelivery: '正在确认申请是否送达…',
  acceptOnComputer: '请在电脑上接受申请',
  acceptOnComputerHint: '在电脑端的「设备」页刷新加入请求，找到这条申请并开始比对安全码。网页版点「显示安全码」。',
  acceptOnManager: '请在管理设备上接受申请',
  acceptOnManagerHint: '在管理设备的「设备」页找到这条申请，开始比对安全码。网页版点「显示安全码」。',
  /** The join request reached one of the person's devices. */
  reached: '已连上你的设备',
  showCode: '正在生成安全码…',
  compareCode: (admin?: string) => `两边的安全码一致时，请在${admin ? `「${admin}」` : '管理设备'}上允许加入。`,
  reconnecting: '正在重新连接。连上后会继续查这条申请。',
  stopWaiting: '退出等待',
  offlineExit: '退出后，如果管理设备上还有这条申请，请在那台设备上拒绝。',
  linkSource: (from = '已有设备') => `链接来自${from}上的“添加设备”`,
  byLink: '使用加入链接',
  scan: '扫码加入',
  paste: '或粘贴加入链接',
  pasteFirst: '粘贴加入链接',
  /** Scanner escape. Do not merge into `paste` or `pasteFirst`. */
  pasteInstead: '不扫了，粘贴链接',
  linkFilled: '已填入加入链接',
  /** This computer is not the manager currently comparing the safety code. */
  elsewhere: '正在另一台管理设备上处理',
  /** A manager turned this join down; the link it came with is spent. */
  rejected: '管理设备拒绝了这次加入。确认是自己的设备后，在管理设备上重新生成链接再试。',
  notLink: '这不是有效的加入链接',
  deviceName: '这台设备的名字',
  join: '加入',
  joining: '加入中',
  /** Button that starts comparing the safety code. Do not merge into `showCode`. */
  showCodeAction: '显示安全码',
  allowWhenMatched: '一致，允许',
  working: '处理中',
  reject: '拒绝',
  rejoinTitle: '需要重新加入',
  /** Lost-key restart. Do not merge into the in-progress title「正在重新开始」. */
  restart: '重新开始',
  noComputer: '还没有运行中的节点？',
  installFirst: '在电脑或服务器上安装并启动 Vibeface 节点',
  installGuide: 'https://github.com/leaperone/vibeface/blob/main/packages/docs/install.md',
}

/**
 * Why this computer's join ended and what to do next, from the `reason` the Node reports. The patterns and words follow
 * `join_failure_text` in apps/cli/src/main.rs, which `vibeface join` prints; only the next step is the page's own.
 */
export const nodeJoinCopy = {
  used: '这条加入链接已经用过了。在管理设备上点“添加设备”重新生成，再粘贴新链接。',
  expired: '这条加入链接已过期。在管理设备上点“添加设备”重新生成，再粘贴新链接。',
  failed: '没能加入。检查网络后再点“加入”，会接着上次的请求，不会重复提交。',
  /** The page lost the computer's answer; the join may still be running there. */
  unreachable: '连不上这个 Vibeface 节点。加入可能还在进行：确认它在运行后再点“加入”，会接着上次的请求，不会重复提交。',
}
const nodeJoinReasons: [string, string][] = [
  ['already been used', nodeJoinCopy.used],
  ['expired', nodeJoinCopy.expired],
  ['Rejected', '管理设备拒绝了这次加入。确认是自己的节点后，在管理设备上重新生成链接再试。'],
  ['Withdrawn', '这次加入已撤回。在管理设备上重新生成链接再试。'],
  ['approval timed out', '等了很久也没有批准。在管理设备上重新生成链接再试。'],
  ['already belongs to a personal network', '这个节点已经在一个网络里了，不用再加入。'],
  ['another join is already running', '这个节点正在用终端命令加入。等它结束后再试。'],
  ['another join is in progress', '这条链接上次用的是另一个名字。改回上次的名字再加入，会接着等批准。'],
  ['invite link', '这不是有效的加入链接。到管理设备的“添加设备”重新复制。'],
  ['Vibeface ticket', '这不是有效的加入链接。到管理设备的“添加设备”重新复制。'],
]
export const nodeJoinFailure = (reason: string) => nodeJoinReasons.find(([pattern]) => reason.includes(pattern))?.[1] ?? nodeJoinCopy.failed

/** A computer's own page before it belongs anywhere: two equal ways on, so a second computer does not start a second network. */
export const startCopy = {
  create: '新建我的网络',
  createNote: '第一次用 Vibeface',
  join: '加入已有网络',
  joinNote: '有加入链接',
}

/** The computer this device reaches its network through does not answer; `name`: that computer as the person named it. */
export const offlineCopy = {
  title: (name: string) => `连不上${name || '你的节点'}`,
  hint: '确认它开着',
  retry: '重试',
  retryConnect: '重试连接',
}

/** 手动填写地址, under 详细信息: a device ID pins which computer answers there. */
export const manualCopy = {
  optional: '当前节点可不填',
  where: '在我的设备 → 那台设备 → 详细信息里复制',
}

/**
 * 添加设备: a phone scans the code. Another computer opens the link on its own Vibeface page, or runs one command there,
 * running or not; both ways show without opening the raw link.
 */
export const addDeviceCopy = {
  client: '客户端',
  clientHint: '手机 App／浏览器',
  node: '节点',
  copyCommand: '复制命令',
  openThere: '在新节点的 Vibeface 网页选“加入已有网络”，粘贴',
  installThere: '先在电脑或服务器上安装并启动 Vibeface 节点',
  installHow: '怎么装',
  orCommand: '或在新节点所在的电脑或服务器上运行命令',
  /** The browser could not write to the clipboard; the text below opens selected instead. */
  copyFailed: '没能复制，手动选中下面的内容',
  compare: '新设备出现安全码后，回这里比对',
  /** After a computer joins: its AI is the next thing to set up. */
  setUpAi: '去配置它的 AI',
  addAnother: '再添加一台',
  /** A joined client that is not a manager. Do not merge into `deviceCopy.addedManager`. */
  added: (name: string) => `已添加「${name}」`,
  scanWithPhone: '用手机 App 扫码',
  /** Button that spends the current link and makes a new one. Do not merge into `joinCopy.rejected`. */
  regenerateLink: '重新生成链接',
  /** Short expired status. Do not merge into `nodeJoinCopy.expired`. */
  linkExpired: '链接已过期',
  /** Do not merge into `copyCommand`. */
  copyLink: '复制链接',
  /** Do not merge into `regenerateLink` or `waitingCopy.createToken`. */
  generateLink: '生成链接',
  /** The Node numbers a name another device already has, so one suggested name is enough. */
  command: (link: string) => `vibeface join '${link}' --name '我的电脑'`,
}

/** Leaving needs another management device first; `self` names this one (这台手机, 这个浏览器). */
export const onlyManagerText = (self: string) => `${self}是唯一的管理设备，先把另一台设为管理设备再断开`
/** An erase takes this device's management with it; the phone warns before clearing itself. */
export const eraseSoleManagerText = (self: string) => `${self}是唯一的管理设备，清除后这个网络就没有管理设备了。`
/** A join link from another network, opened on a device already in one. */
export const switchCopy = {
  title: '换到新的网络？',
  erase: (self: string) => `${self}会离开当前网络，并清除 Vibeface 应用内数据。已导出的副本和照片、文件原件仍由你保管。`,
  leave: (self: string) => `${self}会离开当前网络`,
  confirm: '换网络',
}
/** The login this device kept only in its own storage is gone; the web and the phone say so the same way. */
export const lostKeyText = (self: string) => `${self}保存的登录信息不见了。用加入链接重新加入，或用恢复文件找回。原任务不会因此重新执行。`

/** Leaving would take the last way to approve devices and settings with it, so both apps explain instead of offering it. */
export const soleManager = (members: readonly Member[], me: string | undefined) =>
  members.some((member) => member.device_id === me && member.manage) && !members.some((member) => member.device_id !== me && member.manage)

/** A manager may remove any other device, managers included; this device and the node it connects through stay. */
export const removable = (deviceId: string, me: string | undefined, entry: string | undefined) =>
  Boolean(me && entry) && deviceId !== me && deviceId !== entry

/** Hours until `at`, at least one while it has not passed. */
export const hoursUntil = (at: number, now = Date.now()) => Math.max(1, Math.ceil((at - now) / 3_600_000))

/** A time within the next days as people say it: 今天、明天、后天 and the clock, later ones with their date. */
export function whenText(at: number, now = Date.now()) {
  const date = new Date(at), today = new Date(now)
  const day = (value: Date) => Date.UTC(value.getFullYear(), value.getMonth(), value.getDate()) / 86_400_000
  const pad = (value: number) => String(value).padStart(2, '0')
  const clock = `${pad(date.getHours())}:${pad(date.getMinutes())}`
  const ahead = day(date) - day(today)
  return ahead >= 0 && ahead <= 2 ? `${['今天', '明天', '后天'][ahead]} ${clock}` : `${date.getMonth() + 1}月${date.getDate()}日 ${clock}`
}

export const recoveryCopy = {
  scope: '找回后，对话会从你的其他节点同步过来',
  whichLost: '哪台设备丢了？',
  delay: '默认 2 天后生效，管理设备可确认立即生效，也可拦下',
  cancelLate: '如果已经提交，取消不会撤回。',
  connectTo: '连接到哪个节点',
  manual: '手动填写',
  byPhone: '在手机上完成找回',
  qr: '找回二维码',
  scanHint: '在手机 App 的“用恢复文件找回”里点“指定节点”再扫码',
  scan: '扫找回二维码',
  scanWhere: '找回二维码和链接在管理设备网页的设置 → 安全 → 在手机上完成找回（桌面端在本机节点 → 安全）里',
  paste: '或粘贴找回链接',
  pasteLabel: '找回链接',
  notRecoveryLink: '这不是找回链接，到管理设备网页的设置 → 安全 → 在手机上完成找回（桌面端在本机节点 → 安全）里复制',
  target: '要连的节点',
  autoTarget: '自动查找',
  autoTargetHint: '会自动连接恢复文件里记录的节点',
  pickTarget: '指定节点',
  useAutoTarget: '改回自动查找',
  noNode: '连不上恢复文件里记录的节点。确认节点在运行，或手动指定一个节点。',
  replaceHint: '要用现在的恢复文件和它的密码，换后旧文件作废',
  replaced: '已换密码，旧恢复文件已失效',
  rotatePending: '换密码还没完成',
  rotateUnknown: '还不确定换密码是否生效。连上后会自动查询，确认生效后才能保存新恢复文件。',
  rotateMissing: '这次换密码还没生效。点“继续换密码”完成它，不会重复更换。',
  rotateResume: '继续换密码',
  rotateBusy: '正在换密码，请稍等。',
  rotateUnfinished: '上次换密码还没完成，先继续那一次。',
  rotateNotSent: '连接已断开，密码没有更换。连上后再试。',
  rotateOffline: '还没连上你的设备，连上后再继续换密码。',
  rotateFailed: '密码没有更换，原来的恢复文件仍然有效。',
  rotateConflict: '恢复文件已在别处更换，这次换密码没有生效。',
  rotateOutdated: '恢复文件已在别处更换，这里的副本已作废。',
  rotateGone: '没有待完成的换密码操作。',
  rotateBeforeLeave: '先到设置里完成换密码并保存新的恢复文件，再断开。',
  waiting: '找回等待生效',
  left: (at: number, now = Date.now()) => at > now ? `剩余 ${hoursUntil(at, now)} 小时` : '马上生效',
  autoEnter: '生效后自动进入',
  managersSee: '你的管理设备会看到提醒，可确认立即生效',
  closeOk: '可以关掉页面，到时在这个网址打开',
  closeAppOk: '可以关掉 App，到时重新打开就能进入',
  samePassword: '密码不变，生效后旧文件作废',
  stopped: '这次找回被拦下了',
  stoppedNote: '新恢复文件用不了，旧文件仍然有效',
  saveNew: '保存新的恢复文件',
  recovered: '已找回，旧文件已作废',
  why: '设备都丢了时，用它和恢复密码找回',
  /** Beside 用恢复文件找回 on the way in: a browser that only cleared its data joins again by link instead. */
  whenLost: '设备都丢了时',
  passwordWhy: '设备都丢了时，用它和恢复文件找回',
  onlyCopy: '只能在这一步下载，之后补不回',
  keptApart: '已把文件和密码分开保存',
  noCopy: '这里没有恢复文件的副本了。已经另存就确认后继续；没存的话，用手上的恢复文件在下面换一份新的。',
  pending: '有人正在用恢复文件找回',
  effectiveIn: (at: number, now = Date.now()) => `${hoursUntil(at, now)} 小时后生效`,
  outIfNotStopped: '不拦下，到时划掉的设备会被移出',
  added: '新设备',
  confirm: '立即生效',
  confirmAsk: '现在让这次找回立即生效？',
  confirmNote: '请先确认是你在找回。新设备会立即获得管理权限，标为丢失的设备会被移出。',
  confirmDone: '已立即生效',
  itsMe: '是我，收起提醒',
  /** 是我 only hides the reminder here; the recovery still takes effect when its wait ends. */
  itsMeDone: (at: number, now = Date.now()) => `已收起提醒。找回仍会在${whenText(at, now)} 生效`,
  stop: '拦下',
  stopAsk: '拦下这次找回？',
  stopNote: '拦下后对方的新恢复文件用不了，设备保持不变',
  stopDone: '已拦下',
  leaked: '恢复文件可能泄露了',
  leakedNote: '对方还能再试，换密码让旧文件作废',
  later: '以后再说',
  rotate: '换恢复密码',
  file: '恢复文件',
  pickFile: '选一个恢复文件。',
  restoreTitle: '用恢复文件找回',
  /** Pending-recovery row after the wait ends. Do not merge into `autoEnter`. */
  removeAfterEffective: '生效后移出',
  /** Rotate-password field. Do not merge into `passwordCopy.again` or the thrown `还没输入旧密码。`. */
  oldPassword: '旧密码',
  newPassword: '新密码',
  codeLabel: '识别码',
  day: (at: number) => new Date(at).toLocaleDateString('zh-CN'),
}

/** What a pending recovery would change: the devices it brings in, then the ones here it would remove. */
export function recoveryChanges(pending: PendingRecovery, current: Member[]) {
  const kept = new Set(pending.members.map((member) => member.device_id))
  const known = new Set(current.map((member) => member.device_id))
  return [
    ...pending.members.filter((member) => !known.has(member.device_id)).map((member) => ({ member, added: true })),
    ...current.filter((member) => !kept.has(member.device_id)).map((member) => ({ member, added: false })),
  ]
}

export const deviceCopy = {
  offline: '确认它开着，并且已联网',
  manage: '设为管理设备',
  manageHint: '能添加、移除设备，改设置，拦下找回',
  members: '已加入的设备',
  manager: '管理设备',
  connected: '当前连接',
  remove: '移除',
  removeNamed: (name: string) => `移除「${name}」`,
  removeAsk: (name: string) => `移除「${name}」？`,
  removed: (name: string) => `已移除「${name}」`,
  /** Turning management off waits for a confirmation; `left`: management devices after it. */
  unmanageAsk: (name: string) => `取消「${name}」的管理权限？`,
  unmanageNote: (left: number) => left === 1 ? '之后只剩 1 台管理设备。它丢了或清了数据，就只能用恢复文件找回' : `之后还有 ${left} 台管理设备`,
  unmanage: '取消管理',
  /** Under a request's safety code, on the web and the phone alike. */
  compareCode: '和新设备上的比对，不一致就拒绝，可能不是你的设备',
  startCode: '点「显示安全码」，新设备上也会出现同一组数字。',
  waitForCode: '请在新设备上保持加入页面打开，等安全码出现。',
  rejected: (name: string) => `已拒绝「${name}」`,
  addedManager: (name: string) => `已添加「${name}」为管理设备`,
  connectedTo: (name: string) => `连在「${name}」上`,
  unnamed: (index: number) => `设备 ${index + 1}`,
  /** Fallback when a pending bot still names a device that is no longer listed. */
  originalDevice: '原来的设备',
  /** Empty-state title. Do not merge into the thrown `找不到这个设备。刷新后重试。` */
  notFound: '找不到这个设备',
  switchToIt: '切换到它',
  /** 可用文件夹: what it is. */
  folders: '允许 AI 读写的项目目录',
  /** Path field a11y. Do not merge into `folders`. */
  folderPath: '文件夹路径',
  /** Placeholder once some folders already exist. */
  otherFolder: '其他文件夹',
  /** A computer's bot as `botReadiness` reports it; `null`: it has none set up. */
  botStatus: { ready: 'Bot 就绪', unverified: 'Bot 可用', starting: 'Bot 启动中', needs_setup: 'Bot 需配置', none: '未配 AI', unknown: '设备离线' },
  /** An offline computer reports nothing, so no bot there is unknown rather than none. */
  botState: (bot: 'ready' | 'unverified' | 'starting' | 'needs_setup' | null | undefined, online: boolean | undefined) => bot ?? (online === false ? 'unknown' as const : 'none' as const),
  /** This computer has a provider installed but no use of any turned on, as a computer that just joined starts. */
  aiOff: '这个节点的 AI 还没开',
  /** Ends on what removal cannot do: whatever already reached that device stays there. */
  removeNotice: '移除后它无法再连接，要再用需重新加入。它已经拿到的内容删不掉。',
  /**
   * Plain-language explanation of the two jobs on a node: one AI handles conversation & coordination, any number execute tasks.
   */
  roles: {
    bot: { label: '对话协调', note: '选 1 个', hint: (provider: string) => `用 ${provider} 回复消息和拆分任务` },
    /** A task reaches a device as its bot's turn, so turning this on with no bot runs one too. */
    execution: { label: '执行任务', note: '可多选', hint: (provider: string) => `允许 ${provider} 执行代码和命令任务` },
  },
  /** How Codex work reaches an App Server: the one already running on that computer, or one Vibeface starts. */
  appServer: { system: '用已在运行的', spawn: '由 Vibeface 启动', useSpawn: '改用内置' },
  /** The bot's model: a choice from the list its provider gives, with 其他… and 从列表选 switching to and from typing it. */
  botModel: { label: '默认模型', default: '自动', other: '手动输入…', pick: '从列表选' },
  /** The model used by dispatched work when a task does not name one. */
  executionModel: { label: '执行模型', default: '自动', other: '手动输入…', pick: '从列表选' },
  /** Concise copy aligned with web-ux.md (≤22-char descriptions, 2–4 char verb buttons) and OpenBot + Orca layout. */
  ai: {
    simpleTitle: '主力 AI',
    simpleDescription: '选 1 个 AI 负责回复与执行',
    coordinatorTitle: '对话协调',
    coordinatorDescription: '选 1 个 AI 负责回复与派活',
    toolsTitle: 'AI 工具',
    toolsSimpleDescription: '点一项查看状态或配置',
    toolsMultiDescription: '开启开关即可参与执行任务',
    multiToolTitle: '多工具协作',
    multiToolDescription: '分开选对话与执行，或设备用模型',
    effortLabel: '思考深度',
    backupTitle: '备用模型',
    backupToggle: '自动尝试备用模型',
    backupDescription: '原回合未执行时按顺序尝试一次',
    endpointTitle: '自定义模型服务',
    diagnosticsTitle: '高级设置',
    detectLabel: '检测',
    detectRunning: '正在检测…',
    detectDone: '检测完成',
    detectPartial: '部分未完成，点对应工具重试',
    disableLabel: '停用',
    configureLabel: '配置',
    unsavedRead: '上次修改结果未确认，重新读取后再试。',
    enableAsCoordinator: '开启后同步设为对话 AI',
    loginCommand: (cursor: boolean) => cursor ? '在节点终端运行命令登录 Cursor' : '在节点终端运行登录命令',
    /** Fold label around a login command. Do not merge into `loginCommandTitle`. */
    loginFold: '登录命令',
    loginRefresh: '完成后刷新状态',
    loginSwitch: '在节点终端运行命令切换或重新登录：',
    roleBadge: (multi: boolean) => multi ? '对话' : '主力',
    setAsRole: (multi: boolean) => multi ? '设为对话' : '设为主力',
    checkRecord: '检查记录',
    checkedAt: (ms: number | null) => ms === null ? '尚未检查' : `检查于 ${new Date(ms).toLocaleString()}`,
    partialCatalog: '模型列表可能不完整，可手填。',
    unavailableCatalog: '模型列表暂不可用，可手填模型名。',
    launchFailedReason: '启动失败原因',
    socketPath: '本地连接文件的绝对路径',
    socketHint: (system: boolean) => system ? '填写节点电脑上的绝对路径。' : '仅在同步回复到本地 Codex 会话时填写。',
    saveBeforeTest: '保存后可测试',
    switchedTo: (name: string) => `已切换为 ${name}`,
    coordinatorSwitched: (name: string) => `对话协调已切换为 ${name}`,
    backToSingle: '已切回单 AI',
    disabled: '已停用',
    executionModelLine: (model: string) => `执行模型 · ${model}`,
    codexMode: 'Codex 连接方式',
    socketSystem: '外部连接路径',
    socketLocal: '本地 Codex 路径（可选）',
    codexHome: '节点 Codex 目录',
    codexHomeAuto: '由节点自动创建',
    sessionsDir: '会话目录',
    needsConfig: '需要完成配置',
    savedKeyPlaceholder: '已保存，留空不改',
    emptyKeyPlaceholder: '可留空',
    modelsField: '可用模型（每行或逗号分隔）',
    backupModel: (index: number) => `备用模型 ${index + 1}`,
    /** Provider picker for a backup slot. Do not merge into `backupModel` or `backupTitle`. */
    backupAi: (index: number) => `备用 AI ${index + 1}`,
    deleteNamed: (name: string) => `删除 ${name}`,
    namedValue: (name: string) => `${name} 的值`,
    loginCommandTitle: (name: string) => `${name} 登录命令`,
    /** Binary path field. */
    binPath: '程序路径',
    /** Custom endpoint key field. Do not merge into glossary `密钥`. */
    apiKey: 'API 密钥',
    envVars: '环境变量',
    envName: '变量名',
    /** Placeholder for a new env value. Do not merge into the `值` field label. */
    envPlaceholder: '变量值',
    /** Backup slot count. Do not merge into change-card `skillCount`. */
    backupCount: (n: number) => `${n} 个`,
    inheritLocal: '沿用本机',
    /** Shown when effort is provider-controlled. Do not merge into `effortLabel`. */
    effortAuto: '思考深度：自动',
    noToolsHint: '未检测到 AI 工具，装好后点下方「检测」。',
    /** Empty tools list. Do not merge into `noToolsHint`. */
    noToolsInstalled: '未检测到已安装的 AI 工具。',
    cursorCliLogin: 'Cursor 使用本机 CLI 订阅登录。',
    systemVarsInactive: '用已在运行的 Codex 时，这些变量不生效。',
    /** Picker action. Do not merge into `disableLabel`. */
    disableAi: '停用 AI',
    /** Picker heading in multi-tool mode. Do not merge into `coordinatorTitle` or `roleBadge`. */
    conversationAi: '对话 AI',
    /** Picker heading in single-tool mode. Do not merge into `simpleTitle`. */
    currentPrimary: '当前主力',
    /** Env-var toast. Do not merge into Bot-delete `已删除「${bot.name}」`. */
    savedNamed: (name: string) => `已保存「${name}」`,
    deletedNamed: (name: string) => `已删除「${name}」`,
    /** Backup slot empty. Do not merge into notification `尚未开启`. */
    backupOff: '未开启',
    pickModel: '选择模型',
    modelName: '模型名称',
    /** Folded uninstalled tools. Do not merge into the per-tool `未安装` state label. */
    missingInstalled: (names: readonly string[]) => `未安装 · ${names.join('、')}`,
    /** Primary picker empty option. Do not merge into the file-picker `未选择`. */
    unset: '未选择',
    /** Env-var row with neither a saved nor inherited value. */
    unfilled: '未填',
    /** Env-var replace action. Do not merge into `recoveryCopy.replaced`. */
    replace: '替换',
    fill: '填写',
    /** Endpoint field. Do not merge into `endpointProtocolLabels`. */
    protocol: '协议',
    /** LinkLine prefix after a probe. Do not merge into `detectLabel` or the `测试` button. */
    testPrefix: '测试：',
  },
}

/** Settings → 会话等你时: how a session that needs the person reaches them. `outlets`: where it shows by default. */
const waitingUrlHint = '外部聊天收消息的地址'
const waitingSecretHint = '自己设一串，外部聊天那边填同一串'
export const waitingCopy = {
  title: '会话等你时',
  forward: '转发到外部聊天',
  /** One line under the two fields: what can receive it and where the two values come from. */
  forwardHint: '支持能收 HTTPS 消息的外部聊天，如 Grok Bot',
  urlHint: waitingUrlHint,
  secretHint: waitingSecretHint,
  urlLabel: `地址 · ${waitingUrlHint}`,
  secretLabel: `密钥 · ${waitingSecretHint}`,
  /** Do not merge into `passwordCopy.short`. */
  secretUnset: '至少 16 个字符',
  secretSet: '已设置',
  perFolder: '按文件夹另设',
  showOnce: '只显示这一次',
  howToConnect: '怎么接',
  clearSecret: '清除密钥',
  triageStatus: '分诊状态',
  /** Triage send counts. Do not merge into delivery `recoverable` or presence `已送达，等待处理`. */
  delivered: '已送达',
  retrying: '待重试',
  /** Triage dead-letter count. Do not merge into other failure labels. */
  failed: '失败',
  defaultOutlet: '默认去向',
  copyToken: '复制授权码',
  copiedToken: '已复制授权码',
  /** Create a new triage token. Do not merge into `copyToken` or `tokenName`. */
  createToken: '生成授权码',
  tokenName: '授权码名称',
  unnamedToken: '未命名',
  /** Token revoke a11y. Do not merge the fallback into `unnamedToken`. */
  revokeNamed: (label?: string | null) => `撤销 ${label || '授权码'}`,
  forwardHelp: 'https://github.com/leaperone/vibeface/blob/main/packages/docs/node.md#转发到外部聊天',
  outlets: { record: '只在待处理', both: '也发给外部聊天' },
  /** The home tip after joining: one tap asks the system, closing it keeps it closed. */
  notifyTip: '会话等你时提醒你',
  notifyOn: '打开通知',
}

/** Settings → 安全: how many devices can manage, whether a recovery waits, when the recovery password last changed. */
export const securityCopy = {
  title: '安全',
  managers: '管理设备',
  managerCount: (count: number) => `${count} 台`,
  recovery: '找回',
  reopen: '查看',
  noRecovery: '无待生效',
  recoveryIn: (at: number, now = Date.now()) => `${hoursUntil(at, now)} 小时后生效`,
  password: '恢复密码',
  changedOn: (at: number) => `${new Date(at).toLocaleDateString('zh-CN')} 设置`,
}

/** The strength line under a new recovery password; `weak` ones are refused. `again`/`mismatch`: its retyping, shared by creating and changing it;
 *  `mismatch` stays short because an Arc field error does not wrap, and must fit beside the reveal button on a 320px screen. */
export const passwordCopy = {
  label: { weak: '太弱', fair: '可用', strong: '较强' },
  short: '至少 8 个字符',
  common: '太常见了，换一个',
  simple: '少于 12 个字符时，要混用字母、数字或符号',
  again: '再输入一遍恢复密码',
  mismatch: '两遍不一致，再输入一遍',
}
