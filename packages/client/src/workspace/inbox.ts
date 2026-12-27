import type { JoinRequest } from "../lib/node.ts"

/** Join requests a manager can still act on. */
export const openJoins = (device: {
  ready: { principal: { can_manage: boolean } } | null
  joins: readonly JoinRequest[]
}) =>
  device.ready?.principal.can_manage
    ? device.joins.filter((request) => request.status === "pending" || request.status === "confirming")
    : []
