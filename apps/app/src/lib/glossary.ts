import {
  AppWindow, Ban, Bot, Crown, FolderOpen, Globe,
  Key, Laptop, ListChecks, MessageSquareShare, MonitorSmartphone, ScanEye,
  Sparkles, Star,
} from "lucide-react"

/** One icon and one word per concept, see packages/docs/design/web-ux.md. */
export const terms = {
  myDevices: { label: "我的设备", icon: MonitorSmartphone },
  thisComputer: { label: "这个节点", icon: Laptop },
  browser: { label: "浏览器", icon: AppWindow },
  address: { label: "访问地址", icon: Globe },
  canRunBot: { label: "能运行 Bot", icon: Bot },
  safetyCode: { label: "安全码", icon: ScanEye },
  admin: { label: "管理设备", tag: "管理", icon: Crown },
  remove: { label: "移除设备", icon: Ban },
  secret: { label: "密钥", icon: Key },
  bot: { label: "Bot", icon: Bot },
  primaryBot: { label: "主 Bot", icon: Star },
  ai: { label: "Bot 与任务", icon: Sparkles },
  task: { label: "任务", icon: ListChecks },
  externalChat: { label: "外部聊天", icon: MessageSquareShare },
  folders: { label: "可用文件夹", icon: FolderOpen },
} as const
