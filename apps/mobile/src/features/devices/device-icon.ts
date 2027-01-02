import { AppWindow, Laptop, Smartphone, Tablet, type LucideIcon } from 'lucide-react-native'
import { deviceForm, type DeviceForm } from '@vibeface/client/workspace/labels.ts'
import { tablet } from '@/platform'

const icons: Record<DeviceForm, LucideIcon> = { computer: Laptop, tablet: Tablet, phone: Smartphone, browser: AppWindow }

/** As on the web: a computer, a tablet, a phone, or else a browser; this device is what it is whatever it is called. */
export const deviceIcon = (member: { kind: 'node' | 'client'; name: string; current: boolean }): LucideIcon =>
  icons[member.current ? tablet ? 'tablet' : 'phone' : deviceForm(member.kind, member.name)]
