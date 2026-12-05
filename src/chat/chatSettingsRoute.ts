import { parseSettingsTab, type SettingsTab } from '../settings/public/tabs'
import type { PluginSection } from './market/PluginCenterHeading'
import { chatRouteKind, decodeChatRouteId, pathFromHash } from './routeCodec'

export type ChatSettingsRoute =
  | { tab: SettingsTab }
  | { tab: 'plugins'; section: PluginSection }
  | { tab: 'plugins'; pluginId: string | null }

export function chatSettingsHash(route: ChatSettingsRoute): string {
  if (route.tab === 'chat') return '#chat/settings'
  const query = new URLSearchParams({ tab: route.tab })
  if ('section' in route && route.section !== 'plugins') query.set('section', route.section)
  if ('pluginId' in route && route.pluginId) query.set('pluginId', route.pluginId)
  return `#chat/settings?${query}`
}

export function getChatSettingsRoute(hash: string): ChatSettingsRoute | null {
  const path = pathFromHash(hash)
  switch (chatRouteKind(path)) {
    case 'sessions': return { tab: 'sessions' }
    case 'skill': return { tab: 'plugins', section: 'skill' }
    case 'mcp': return { tab: 'plugins', section: 'mcp' }
    case 'extensions': return path === 'chat/extensions' ? { tab: 'plugins', section: 'extensions' } : null
    case 'plugins': return { tab: 'plugins', pluginId: decodeChatRouteId('chat/plugins/', path) }
    case 'settings': {
      const query = new URLSearchParams(hash.split('?')[1])
      const tab = parseSettingsTab(query.get('tab') ?? decodeChatRouteId('chat/settings/', path)) ?? 'chat'
      if (tab !== 'plugins') return { tab }
      const section = query.get('section')
      if (section === 'skill' || section === 'mcp' || section === 'extensions') return { tab, section }
      return { tab, pluginId: query.get('pluginId') }
    }
    default: return null
  }
}
