import { createContext } from 'react'

export const MessagePromptSenderContext = createContext<((prompt: string) => void) | undefined>(undefined)
