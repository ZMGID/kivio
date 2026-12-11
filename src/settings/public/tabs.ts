const settingsTabs = [
  'general', 'themes', 'hotkeys', 'translate', 'lens', 'chat', 'memory', 'mixer', 'externalAgents', 'im', 'remote',
  'computerControl', 'hooks', 'plugins', 'webSearch', 'sessions', 'usage', 'providers', 'backup', 'about',
] as const

export type SettingsTab = typeof settingsTabs[number]

export function parseSettingsTab(value: string | null): SettingsTab | undefined {
  return settingsTabs.find(tab => tab === value)
}
