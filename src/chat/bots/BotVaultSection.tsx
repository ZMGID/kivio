import { useCallback, useEffect, useState } from 'react'
import { Check, Copy, KeyRound, Pencil, Plus, ShieldCheck, Trash2, X } from 'lucide-react'
import { api, isTauriRuntime } from '../../api/tauri'
import type { VaultSecretMeta } from '../../api/botContracts'
import { Button, IconButton } from '../../components/Button'
import { notifyError } from '../../components/appNoticeStore'
import { confirmDialog } from '../../components/dialogQueue'
import type { Lang } from '../../components/i18n'
import { Input, Toggle } from '../../settings/public/controls'
import { copyToClipboard } from '../../utils/clipboard'
import { botErrorMessage } from './botsStore'

const HANDLE_RE = /^[A-Z][A-Z0-9_]{1,63}$/

function normalizeHandle(raw: string): string {
  return raw
    .trim()
    .toUpperCase()
    .replace(/^KIVIO_SECRET_/, '')
    .replace(/[^A-Z0-9_]+/g, '_')
}

export function BotVaultSection({
  botId,
  active,
  lang,
}: {
  botId: string
  active: boolean
  lang: Lang
}) {
  const zh = lang === 'zh'
  const [secrets, setSecrets] = useState<VaultSecretMeta[]>([])
  const [loading, setLoading] = useState(false)
  const [copiedId, setCopiedId] = useState<string | null>(null)
  const [formOpen, setFormOpen] = useState(false)
  const [editingId, setEditingId] = useState<string | null>(null)
  const [nameInput, setNameInput] = useState('')
  const [valueInput, setValueInput] = useState('')
  const [descInput, setDescInput] = useState('')
  const [formError, setFormError] = useState('')
  const [saving, setSaving] = useState(false)

  const reload = useCallback(async () => {
    if (!isTauriRuntime()) return
    setLoading(true)
    try {
      const list = await api.botsVaultList()
      setSecrets(list)
    } catch (err) {
      notifyError(botErrorMessage(err))
    } finally {
      setLoading(false)
    }
  }, [])

  useEffect(() => {
    setFormOpen(false)
    setEditingId(null)
    setNameInput('')
    setValueInput('')
    setDescInput('')
    setFormError('')
  }, [botId])

  useEffect(() => {
    if (!active || !isTauriRuntime()) return
    let cancelled = false
    setLoading(true)
    void api
      .botsVaultList()
      .then((list) => {
        if (!cancelled) setSecrets(list)
      })
      .catch(() => {})
      .finally(() => {
        if (!cancelled) setLoading(false)
      })
    return () => {
      cancelled = true
    }
  }, [active, botId])

  const resetForm = () => {
    setFormOpen(false)
    setEditingId(null)
    setNameInput('')
    setValueInput('')
    setDescInput('')
    setFormError('')
  }

  const openCreateForm = () => {
    setEditingId(null)
    setNameInput('')
    setValueInput('')
    setDescInput('')
    setFormError('')
    setFormOpen(true)
  }

  const openEditForm = (item: VaultSecretMeta) => {
    setEditingId(item.id)
    setNameInput(item.name)
    setValueInput('')
    setDescInput(item.description)
    setFormError('')
    setFormOpen(true)
  }

  const handleSave = async () => {
    const normalized = normalizeHandle(nameInput)
    if (!HANDLE_RE.test(normalized)) {
      setFormError(
        zh
          ? '句柄名需为大写字母开头、仅含 A-Z / 0-9 / _（2-64 位），例如 NOTION_API_KEY'
          : 'Handle must match ^[A-Z][A-Z0-9_]{1,63}$, e.g. NOTION_API_KEY',
      )
      return
    }
    if (!editingId && !valueInput.trim()) {
      setFormError(zh ? '请输入凭据密文' : 'Please enter the secret value')
      return
    }
    setSaving(true)
    setFormError('')
    try {
      const existing = editingId ? secrets.find((s) => s.id === editingId) : undefined
      const allowedBotIds = existing
        ? existing.allowedBotIds
        : [botId]
      await api.botsVaultUpsert({
        id: editingId,
        name: normalized,
        value: valueInput.trim() ? valueInput : null,
        description: descInput.trim(),
        allowedBotIds,
      })
      resetForm()
      await reload()
    } catch (err) {
      setFormError(botErrorMessage(err))
    } finally {
      setSaving(false)
    }
  }

  const handleToggleGrant = async (item: VaultSecretMeta, granted: boolean) => {
    const nextIds = granted
      ? Array.from(new Set([...item.allowedBotIds, botId]))
      : item.allowedBotIds.filter((id) => id !== botId)
    try {
      const updated = await api.botsVaultUpsert({
        id: item.id,
        name: item.name,
        value: null,
        description: item.description,
        allowedBotIds: nextIds,
      })
      setSecrets((prev) => prev.map((s) => (s.id === updated.id ? updated : s)))
    } catch (err) {
      notifyError(botErrorMessage(err))
    }
  }

  const handleDelete = async (item: VaultSecretMeta) => {
    const ok = await confirmDialog({
      title: zh ? `删除凭据 ${item.name}？` : `Delete secret ${item.name}?`,
      message: zh
        ? '删除后所有已授权的 Bot 将无法再在环境变量中读取该凭据。'
        : 'Authorized Bots will no longer receive this secret in command environments.',
      confirmLabel: zh ? '删除' : 'Delete',
      cancelLabel: zh ? '取消' : 'Cancel',
      danger: true,
    })
    if (!ok) return
    try {
      await api.botsVaultDelete(item.id)
      setSecrets((prev) => prev.filter((s) => s.id !== item.id))
      if (editingId === item.id) resetForm()
    } catch (err) {
      notifyError(botErrorMessage(err))
    }
  }

  const handleCopyEnvName = async (item: VaultSecretMeta) => {
    const ok = await copyToClipboard(`$KIVIO_SECRET_${item.name}`)
    if (!ok) return
    setCopiedId(item.id)
    window.setTimeout(() => {
      setCopiedId((cur) => (cur === item.id ? null : cur))
    }, 1600)
  }

  const grantedCount = secrets.filter((s) => s.allowedBotIds.includes(botId)).length

  return (
    <section>
      <div className="kv-bot-section-head">
        <span className="kv-bot-section-title">
          <KeyRound size={12.5} strokeWidth={1.8} aria-hidden="true" />
          <span>{zh ? '本地安全凭据箱' : 'Local Secret Vault'}</span>
          {grantedCount > 0 && (
            <span className="kv-bot-meta-chip">
              {zh ? `已授权 ${grantedCount}` : `${grantedCount} granted`}
            </span>
          )}
        </span>
        <Button size="sm" variant="ghost" onClick={formOpen ? resetForm : openCreateForm}>
          {formOpen ? <X size={12} /> : <Plus size={12} />}
          <span>{formOpen ? (zh ? '收起' : 'Close') : zh ? '添加凭据' : 'Add Secret'}</span>
        </Button>
      </div>

      <div className="kv-bot-panel-card">
        <div
          className="flex items-start gap-2 border-b px-3 py-2 text-[11px] leading-relaxed text-[var(--text-muted)]"
          style={{ borderColor: 'color-mix(in srgb, var(--text) 6%, transparent)' }}
        >
          <ShieldCheck size={13.5} className="mt-0.5 shrink-0 text-[var(--accent)]" aria-hidden="true" />
          <span>
            {zh
              ? '仅保存在本机 0600 私有文件（不进系统钥匙串）。模型只见环境变量句柄 $KIVIO_SECRET_*，明文永不进入对话且命令回显自动脱敏。'
              : 'Stored locally with 0600 permissions (no OS keychain). Bots only see $KIVIO_SECRET_* handles; plaintext never enters prompts and is redacted from tool output.'}
          </span>
        </div>

        {formOpen && (
          <div
            className="space-y-2 border-b p-3"
            style={{
              borderColor: 'color-mix(in srgb, var(--text) 6%, transparent)',
              background: 'color-mix(in srgb, var(--text) 2.5%, transparent)',
            }}
          >
            <div className="text-[11.5px] font-medium text-[var(--text)]">
              {editingId
                ? zh ? '更新凭据（留空密文则仅修改说明）' : 'Update secret (leave value blank to keep existing)'
                : zh ? '新建凭据并授权给当前 Bot' : 'Create secret & grant to this Bot'}
            </div>
            <Input
              mono
              value={nameInput}
              onChange={setNameInput}
              placeholder={zh ? '句柄名，如 NOTION_API_KEY' : 'Handle, e.g. NOTION_API_KEY'}
              aria-label={zh ? '凭据句柄名' : 'Secret handle name'}
              disabled={saving}
            />
            <Input
              type="password"
              value={valueInput}
              onChange={setValueInput}
              placeholder={
                editingId
                  ? zh ? '新密文（留空保持原值）' : 'New secret value (optional)'
                  : zh ? '粘贴 API Key 或 Token（提交后不再回显）' : 'Paste API key or token (write-only)'
              }
              aria-label={zh ? '凭据密文' : 'Secret value'}
              disabled={saving}
            />
            <Input
              value={descInput}
              onChange={setDescInput}
              placeholder={zh ? '用途说明（可选，例如：读取团队 Notion 看板）' : 'Purpose note (optional)'}
              aria-label={zh ? '凭据说明' : 'Secret description'}
              disabled={saving}
            />
            {formError && (
              <p className="text-[11px] text-[var(--danger)]" role="alert">
                {formError}
              </p>
            )}
            <div className="flex items-center justify-end gap-1.5 pt-0.5">
              <Button size="sm" variant="ghost" onClick={resetForm} disabled={saving}>
                {zh ? '取消' : 'Cancel'}
              </Button>
              <Button size="sm" variant="primary" onClick={() => void handleSave()} disabled={saving}>
                {saving ? (zh ? '保存中…' : 'Saving…') : zh ? '保存凭据' : 'Save Secret'}
              </Button>
            </div>
          </div>
        )}

        {loading && secrets.length === 0 ? (
          <p className="px-3 py-3 text-[11.5px] text-[var(--text-muted)]">
            {zh ? '正在读取凭据列表…' : 'Loading vault secrets…'}
          </p>
        ) : secrets.length === 0 ? (
          <p className="px-3 py-3 text-[11.5px] leading-relaxed text-[var(--text-muted)]">
            {zh
              ? '暂无本地凭据。点击右上角「添加凭据」创建后，即可按需授权给指定 Bot 在脚本中安全调用。'
              : 'No local secrets yet. Add one above and grant it per Bot.'}
          </p>
        ) : (
          <div className="custom-scrollbar kv-bot-panel-divide max-h-60 overflow-y-auto">
            {secrets.map((item) => {
              const granted = item.allowedBotIds.includes(botId)
              return (
                <div key={item.id} className="kv-bot-panel-row kv-bot-panel-row--top">
                  <div className="min-w-0 flex-1">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <code className="truncate font-mono text-[11.5px] font-medium text-[var(--text)]">
                        KIVIO_SECRET_{item.name}
                      </code>
                      <span className="kv-bot-meta-chip font-mono">{item.maskedPreview}</span>
                    </div>
                    {item.description && (
                      <p className="mt-0.5 line-clamp-2 text-[11px] leading-relaxed text-[var(--text-muted)]">
                        {item.description}
                      </p>
                    )}
                    <div className="mt-1 flex items-center gap-1">
                      <IconButton
                        size="sm"
                        variant="ghost"
                        label={zh ? '复制环境变量名' : 'Copy env var'}
                        onClick={() => void handleCopyEnvName(item)}
                      >
                        {copiedId === item.id ? (
                          <Check size={11.5} className="text-success" />
                        ) : (
                          <Copy size={11.5} />
                        )}
                      </IconButton>
                      <IconButton
                        size="sm"
                        variant="ghost"
                        label={zh ? '编辑凭据' : 'Edit secret'}
                        onClick={() => openEditForm(item)}
                      >
                        <Pencil size={11.5} />
                      </IconButton>
                      <IconButton
                        size="sm"
                        variant="ghost"
                        label={zh ? '删除凭据' : 'Delete secret'}
                        onClick={() => void handleDelete(item)}
                      >
                        <Trash2 size={11.5} />
                      </IconButton>
                    </div>
                  </div>
                  <div className="pt-0.5">
                    <Toggle
                      ariaLabel={
                        zh
                          ? `授权凭据 ${item.name} 给当前 Bot`
                          : `Grant secret ${item.name} to this Bot`
                      }
                      checked={granted}
                      onChange={(checked) => void handleToggleGrant(item, checked)}
                    />
                  </div>
                </div>
              )
            })}
          </div>
        )}
      </div>
    </section>
  )
}
