import { mobilePlatform } from '@/platform'
import { registerEraseHook } from './erase-hooks'
import { createWorkspaceHistoryCache } from './workspace-history-cache'

export const localWorkspaceHistory = createWorkspaceHistoryCache({ storage: mobilePlatform.storage })
if (typeof registerEraseHook === 'function') registerEraseHook(() => localWorkspaceHistory.reset())
