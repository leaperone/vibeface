import { AppWindow, Globe, Laptop, Star } from "lucide-react"

/** One icon and one word per concept, see packages/docs/design/web-ux.md. */
export const terms = {
  thisComputer: { label: "这个节点", icon: Laptop },
  browser: { label: "浏览器", icon: AppWindow },
  address: { label: "访问地址", icon: Globe },
  primaryBot: { label: "主 Bot", icon: Star },
} as const
