import { fireEvent, render, screen } from '@testing-library/react'
import { useState } from 'react'
import { expect, it, vi } from 'vitest'
import type { KnowledgeBaseConfig } from '../api/tauri'
import { KnowledgeRagPanel } from './KnowledgeRagPanel'

vi.mock('./DocumentProcessingPanel', () => ({ DocumentProcessingPanel: () => null }))

it.each([
  { kbConfig: undefined, weightKeyword: 1, topK: 5 },
  { kbConfig: { weightKeyword: 2, topK: 7 }, weightKeyword: 2, topK: 7 },
])('preserves the retrieval settings when switching modes from $kbConfig', ({ kbConfig, weightKeyword, topK }) => {
  const save = vi.fn()
  function Panel() {
    const [config, setConfig] = useState<Partial<KnowledgeBaseConfig> | undefined>(kbConfig)
    return (
      <KnowledgeRagPanel
        providers={[]}
        lang="en"
        kbConfig={config}
        onChangeKbConfig={(next) => {
          setConfig(next)
          save(next)
        }}
        onChangeDocProcessing={() => {}}
        ragEnabled
        onToggleRag={() => {}}
      />
    )
  }
  render(<Panel />)

  fireEvent.click(screen.getByRole('button', { name: 'Keyword only' }))
  expect(screen.getByText(/without calling embedding or reranking/)).toBeInTheDocument()
  expect(save).toHaveBeenLastCalledWith({
    hybridEnabled: true,
    weightVector: 0,
    weightKeyword,
    rerankProviderId: '',
    rerankModel: '',
    chunkTokens: 480,
    topK,
    candidateK: 60,
    rerankTopK: 20,
    minScore: 0,
  })

  fireEvent.click(screen.getByRole('button', { name: 'Vector only' }))
  expect(save).toHaveBeenLastCalledWith(expect.objectContaining({ hybridEnabled: false, weightVector: 0, weightKeyword }))
  fireEvent.click(screen.getByRole('button', { name: 'Hybrid' }))
  expect(save).toHaveBeenLastCalledWith(expect.objectContaining({ hybridEnabled: true, weightVector: 1, weightKeyword, topK }))
})
