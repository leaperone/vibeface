import type { ReadyConnection } from "../lib/node.ts"
import type { NodeInfo, NodeReportSnapshot, NodeSessionPath, SelectedNodePath } from "./types.ts"

export const nodeStatusLabels = {
  online: "在线",
  unreachable: "未响应",
  syncFailed: "上次同步失败",
  unknown: "状态未知",
  checking: "检查中",
  disconnected: "连接已断开",
  stale: "状态已过期",
}

/** Node connection card copy. Do not merge `viaRelay` into capsule `经转发`, or `direct` into `外网连接` / `局域网直连`. */
export const nodeConnectionCopy = {
  recheck: "重新检查",
  viaRelay: "经中继",
  direct: "直连",
  returnPath: "回程路径",
  hopsTitle: "连接路径",
  hopRelay: "中继",
  coreVersion: "Core 版本",
  lastCheck: "最近检查",
  enabled: "已启用",
  disabled: "未启用",
  staleNote: "设备信息来自上次报告。",
} as const

type NodeStatus = keyof typeof nodeStatusLabels

type ConnectionHop = {
  kind: "client" | "gateway" | "relay" | "node"
  name: string
  via?: string
  address?: string
  deviceId?: string
}

type ConnectionTrace = {
  pathLabel: string | null
  hops: ConnectionHop[]
  routeNotice: string | null
  returnPath: { from: string; to: string; path: SelectedNodePath; checkedAt: number } | null
}

export type NodeDiagnostics = ConnectionTrace & {
  deviceId: string
  status: NodeStatus
  checkedAt: number | null
  lastSyncedAt: number | null
  version: string | null
  system: string | null
  relay: boolean | null
  capabilitiesStale: boolean
  /** The transport to this node as the reporting Node measures it; counts stay at zero until something happened. */
  transport: { rttMs: number | null; pathChanges: number; disconnects: number }
}

type NodeTarget = { deviceId: string; name: string; entry: boolean }
type ConnectionOwner = Pick<ReadyConnection, "entry" | "info">

function transportHops(destination: ConnectionHop, path: SelectedNodePath | null, missing: string): ConnectionHop[] {
  if (path?.kind === "relay") return [
    { kind: "relay", name: "转发服务", address: path.url },
    { ...destination, via: "经转发服务" },
  ]
  return [{ ...destination, via: path ? "直连" : missing }]
}

function entryTrace(ready: ConnectionOwner, session: NodeSessionPath | null, clientLabel: string, nameFor: (id: string) => string | undefined): ConnectionTrace {
  const entry = ready.entry
  const client: ConnectionHop = { kind: "client", name: clientLabel }
  const node: ConnectionHop = { kind: "node", name: nameFor(entry.device_id) || ready.info.name, deviceId: entry.device_id }
  if (entry.kind === "lan") return {
    pathLabel: "局域网直连", hops: [client, { ...node, via: "局域网直连" }], routeNotice: null, returnPath: null,
  }
  if (entry.kind === "local" || session?.kind === "local") return {
    pathLabel: "本机连接", hops: [client, { ...node, via: "本机连接" }], routeNotice: null, returnPath: null,
  }
  if (session?.kind === "websocket") return {
    pathLabel: "网页直达节点", hops: [client, { ...node, via: "网页连接", address: entry.address }], routeNotice: null, returnPath: null,
  }
  if (session?.kind === "gateway") return {
    pathLabel: "经转发节点",
    hops: [client, { kind: "gateway", name: "转发节点", via: "网页连接", address: entry.address }, { ...node, via: "网页连接" }],
    routeNotice: null, returnPath: null,
  }
  if (session?.kind === "quic" && session.upstreamDeviceId !== entry.device_id) {
    const gateway: ConnectionHop = {
      kind: "gateway", name: nameFor(session.upstreamDeviceId) || "转发节点", via: "网页连接",
      address: entry.address, deviceId: session.upstreamDeviceId,
    }
    const path = session.returnPath
    return {
      pathLabel: path?.kind === "relay" ? "经转发节点 · 回程经转发服务" : path ? "经转发节点 · 回程直连" : "经转发节点",
      hops: [client, gateway, { ...node, via: "去程传输方式未知" }],
      routeNotice: path ? null : "当前节点到转发节点的回程路径尚未确认。",
      returnPath: path ? { from: node.name, to: gateway.name, path, checkedAt: session.checkedAt } : null,
    }
  }
  return {
    pathLabel: "网页连接 · 路径未知",
    hops: [{ ...client, address: entry.address }, { ...node, via: "路径未知" }],
    routeNotice: "已通过网页地址连接，转发路径尚未确认。", returnPath: null,
  }
}

function nodeStatus(entry: boolean, connected: boolean, node: NodeInfo | undefined, fresh: boolean, checking: boolean): NodeStatus {
  if (entry) return connected ? "online" : "disconnected"
  if (!connected) return "unknown"
  if (!node) return checking ? "checking" : "unknown"
  if (!fresh) return "stale"
  if (node.online) return "online"
  return node.observation?.checkedAt === null ? "syncFailed" : "unreachable"
}

function peerTrace(entry: ConnectionTrace, target: NodeTarget, node: NodeInfo | undefined, entryName: string): ConnectionTrace {
  const path = node?.online ? node.observation?.path ?? null : null
  const destination: ConnectionHop = { kind: "node", name: target.name, deviceId: target.deviceId }
  const skipped = node?.observation?.checkedAt === null
  const unavailable = node?.online === false
  const missing = skipped ? "上次同步失败" : unavailable ? "未收到响应" : "路径未知"
  return {
    pathLabel: path?.kind === "direct" ? "节点间直连" : path ? "节点间经转发服务" : node?.online ? "路径未知" : null,
    hops: [...entry.hops, ...transportHops(destination, path, missing)],
    returnPath: entry.returnPath,
    routeNotice: [
      entry.routeNotice,
      skipped ? `「${entryName}」与「${target.name}」上次同步失败，本次未探测该节点。`
        : unavailable ? `「${entryName}」暂时联系不到「${target.name}」。`
        : `最后一段由「${entryName}」探测${path ? "。" : "，路径尚未确认。"}`,
    ].filter(Boolean).join(" "),
  }
}

const systemNames = new Map([["macos", "macOS"], ["windows", "Windows"], ["linux", "Linux"], ["ios", "iOS"], ["android", "Android"]])

export function describeNode({ target, ready, connected, report, fresh, checking, clientLabel, nameFor }: {
  target: NodeTarget
  ready: ConnectionOwner | null
  connected: boolean
  report: NodeReportSnapshot | null
  fresh: boolean
  checking: boolean
  clientLabel: string
  nameFor: (id: string) => string | undefined
}): NodeDiagnostics {
  const node = report?.nodes.find((item) => !item.revoked && item.device_id === target.deviceId)
  const observation = node?.observation
  const status = nodeStatus(target.entry, connected, node, fresh, checking)
  const capabilities = node?.capabilities
  const session = report?.sessionPath ?? null
  let trace: ConnectionTrace = {
    pathLabel: null, hops: [], returnPath: null,
    routeNotice: target.entry ? "重新连接后即可查看路径。" : "当前连接已断开，恢复后即可检查到这个节点的路径。",
  }
  if (ready && connected) {
    const entry = entryTrace(ready, session, clientLabel, nameFor)
    trace = target.entry ? entry : peerTrace(entry, target, node, nameFor(ready.entry.device_id) || ready.info.name)
    if (report && !fresh && trace.hops.length) {
      trace = {
        ...trace,
        pathLabel: trace.pathLabel ? `上次 · ${trace.pathLabel}` : null,
        routeNotice: ["显示上次检查的路径。", trace.routeNotice].filter(Boolean).join(" "),
      }
    }
  }
  const version = capabilities?.version ?? (target.entry ? ready?.info.version : undefined) ?? null
  return {
    ...trace,
    deviceId: target.deviceId, status,
    checkedAt: (target.entry ? session?.checkedAt : undefined) ?? observation?.checkedAt ?? null,
    lastSyncedAt: observation?.lastSyncedAt ?? null,
    version,
    system: [systemNames.get(capabilities?.os ?? "") ?? capabilities?.os, capabilities?.arch].filter(Boolean).join(" · ") || null,
    relay: capabilities?.relay ?? null,
    transport: { rttMs: observation?.rttMs ?? null, pathChanges: observation?.pathChanges ?? 0, disconnects: observation?.disconnects ?? 0 },
    capabilitiesStale: capabilities ? !connected || !fresh || node?.online !== true : version !== null && !connected,
  }
}

const timeFormat = new Intl.DateTimeFormat("zh-CN", { dateStyle: "short", timeStyle: "medium", hourCycle: "h23" })
export const nodeDiagnosticTime = (timestamp: number) => timeFormat.format(timestamp)

export function nodeDiagnosticText(name: string, diagnostics: NodeDiagnostics): string {
  const { status, deviceId, pathLabel, hops, routeNotice, returnPath, checkedAt, lastSyncedAt, version, system, relay, capabilitiesStale, transport } = diagnostics
  return [
    name,
    `节点编号 ${deviceId}`,
    `状态 ${nodeStatusLabels[status]}`,
    pathLabel,
    ...hops.map((hop) => [
      hop.via, hop.name, hop.address, hop.kind === "gateway" ? hop.deviceId : null,
    ].filter(Boolean).join(" · ")),
    returnPath ? `回程 ${returnPath.from} → ${returnPath.path.kind === "relay" ? `${returnPath.path.url} → ` : ""}${returnPath.to}${returnPath.path.kind === "direct" ? "（直连）" : ""}` : null,
    returnPath ? `回程检查时间 ${nodeDiagnosticTime(returnPath.checkedAt)}` : null,
    routeNotice,
    ...transportFacts(transport).map(([label, value]) => `${label} ${value}`),
    checkedAt !== null ? `检查时间 ${nodeDiagnosticTime(checkedAt)}` : null,
    lastSyncedAt !== null ? `最近成功同步 ${nodeDiagnosticTime(lastSyncedAt)}` : null,
    version ? `${nodeConnectionCopy.coreVersion} ${version}` : null,
    system ? `系统 ${system}` : null,
    relay === null ? null : `转发服务 ${relay ? nodeConnectionCopy.enabled : nodeConnectionCopy.disabled}`,
    capabilitiesStale ? nodeConnectionCopy.staleNote : null,
  ].filter(Boolean).join("\n")
}

/** Round trip, path switches and drops, each only when there is something to show. */
export function transportFacts({ rttMs, pathChanges, disconnects }: NodeDiagnostics["transport"]): Array<[string, string]> {
  return [
    rttMs !== null ? ["往返延迟", `${rttMs} ms`] : null,
    pathChanges > 0 ? ["路径切换", `${pathChanges} 次`] : null,
    disconnects > 0 ? ["断线", `${disconnects} 次`] : null,
  ].filter((fact): fact is [string, string] => fact !== null)
}
