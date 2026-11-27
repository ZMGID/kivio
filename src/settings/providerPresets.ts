import type { Lang } from '../components/i18n'
import type { ProviderApiFormat, ProviderOAuthConfig } from '../api/tauri'

// Presets only prefill provider metadata. Models are fetched from the provider API
// and explicitly enabled by the user.

export type ProviderPreset = {
  oauth?: ProviderOAuthConfig['provider']
  name: string
  label?: Partial<Record<Lang, string>>
  /** OpenAI-compatible base URL, usually including /v1. */
  baseUrl: string
  /** 申请 API Key 的页面（在 API 密钥区显示「获取 API Key」引导链接）。本地/无需 key 的可省略。 */
  apiKeyUrl?: string
  /** 接口协议，省略即 openai_chat。Grok 之类有专属协议的必须写明，否则一键添加出来是错的。 */
  apiFormat?: ProviderApiFormat
  /** 赞助位：预设网格置顶并打标。 */
  sponsored?: boolean
}

/** 顺序：赞助中转 → 国内 Coding / Token 套餐 → 一线实验室 → 云厂商/聚合 → 本地 → 少用的。 */
export const PROVIDER_PRESETS: ProviderPreset[] = [
  { name: 'ChatGPT', label: { zh: 'ChatGPT 登录', en: 'ChatGPT Sign In' }, baseUrl: 'https://api.openai.com/v1', apiFormat: 'openai_responses', oauth: 'chatgpt' },
  { name: 'Codex OAuth', baseUrl: 'https://chatgpt.com/backend-api/codex', apiFormat: 'openai_responses', oauth: 'codex' },
  { name: 'Kimi OAuth', baseUrl: 'https://api.kimi.com/coding/v1', oauth: 'kimi' },
  { name: 'Antigravity OAuth', baseUrl: 'https://daily-cloudcode-pa.googleapis.com', apiFormat: 'gemini', oauth: 'antigravity' },
  { name: 'OpenCode Free', baseUrl: 'https://opencode.ai/zen/v1' },
  {
    name: 'Crab-ai',
    baseUrl: 'https://api-slb.crab-ai.net/v1',
    sponsored: true,
  },
  {
    name: 'Kimi for Coding',
    baseUrl: 'https://api.kimi.com/coding/v1',
    apiKeyUrl: 'https://www.kimi.com/code/console',
  },
  {
    name: 'GLM Coding Plan',
    baseUrl: 'https://open.bigmodel.cn/api/coding/paas/v4',
    apiKeyUrl: 'https://www.bigmodel.cn/coding-plan/personal/overview',
  },
  {
    name: 'Xiaomi Token Plan',
    baseUrl: 'https://token-plan-cn.xiaomimimo.com/v1',
    apiKeyUrl: 'https://mimo.mi.com',
  },
  {
    name: 'MiniMax Token Plan',
    baseUrl: 'https://api.minimaxi.com/v1',
    apiKeyUrl: 'https://platform.minimaxi.com/user-center/payment/token-plan',
  },
  {
    name: 'OpenCode Go',
    baseUrl: 'https://opencode.ai/inference/go/v1',
    apiKeyUrl: 'https://opencode.ai/auth',
  },
  {
    name: 'OpenDesign Cloud',
    baseUrl: 'https://amr-link.open-design.ai/v1',
    apiKeyUrl: 'https://open-design.ai/cloud/dashboard',
  },
  {
    name: 'Command Code (Chat)',
    baseUrl: 'https://api.commandcode.ai/provider/v1',
    apiKeyUrl: 'https://commandcode.ai/settings/keys',
  },
  {
    name: 'Command Code (Messages)',
    baseUrl: 'https://api.commandcode.ai/provider/v1',
    apiKeyUrl: 'https://commandcode.ai/settings/keys',
    apiFormat: 'anthropic_messages',
  },
  {
    name: 'DeepSeek',
    baseUrl: 'https://api.deepseek.com/v1',
    apiKeyUrl: 'https://platform.deepseek.com/api_keys',
  },
  {
    name: 'OpenAI',
    baseUrl: 'https://api.openai.com/v1',
    apiKeyUrl: 'https://platform.openai.com/api-keys',
  },
  {
    name: 'Anthropic',
    baseUrl: 'https://api.anthropic.com',
    apiKeyUrl: 'https://console.anthropic.com/settings/keys',
    apiFormat: 'anthropic_messages',
  },
  {
    name: 'Gemini',
    baseUrl: 'https://generativelanguage.googleapis.com/v1beta',
    apiKeyUrl: 'https://aistudio.google.com/apikey',
    apiFormat: 'gemini',
  },
  {
    name: 'Moonshot',
    baseUrl: 'https://api.moonshot.cn/v1',
    apiKeyUrl: 'https://platform.moonshot.cn/console/api-keys',
  },
  {
    name: 'Moonshot Intl',
    baseUrl: 'https://api.moonshot.ai/v1',
    apiKeyUrl: 'https://platform.kimi.ai/console/api-keys',
  },
  {
    name: 'GLM',
    baseUrl: 'https://open.bigmodel.cn/api/paas/v4',
    apiKeyUrl: 'https://open.bigmodel.cn/usercenter/apikeys',
  },
  {
    name: 'Qwen',
    baseUrl: 'https://dashscope.aliyuncs.com/compatible-mode/v1',
    apiKeyUrl: 'https://bailian.console.aliyun.com/?tab=model#/api-key',
  },
  // 媒体站生视频走各家原生异步接口（src-tauri/src/chat/video_generation.rs 按地址识别）：
  // Doubao → Seedance，Qwen / DashScope Intl → 万相，MiniMax → H3。
  {
    name: 'DashScope Intl',
    baseUrl: 'https://dashscope-intl.aliyuncs.com/compatible-mode/v1',
    apiKeyUrl: 'https://modelstudio.console.alibabacloud.com/?tab=playground#/api-key',
  },
  {
    name: 'MiniMax',
    baseUrl: 'https://api.minimaxi.com/v1',
    apiKeyUrl: 'https://platform.minimaxi.com/user-center/basic-information/interface-key',
  },
  {
    name: 'Doubao',
    baseUrl: 'https://ark.cn-beijing.volces.com/api/v3',
    apiKeyUrl: 'https://console.volcengine.com/ark/region:ark+cn-beijing/apiKey',
  },
  {
    name: 'Xiaomi MiMo',
    baseUrl: 'https://api.xiaomimimo.com/v1',
    apiKeyUrl: 'https://platform.xiaomimimo.com/',
  },
  {
    name: 'LongCat',
    baseUrl: 'https://api.longcat.chat/openai/v1',
    apiKeyUrl: 'https://longcat.ai/platform',
  },
  {
    name: 'Tencent TokenHub',
    baseUrl: 'https://tokenhub.tencentmaas.com/v1',
    apiKeyUrl: 'https://console.cloud.tencent.com/tokenhub/apikey?regionId=1',
  },
  {
    name: 'Tencent TokenHub Intl',
    baseUrl: 'https://tokenhub-intl.tencentcloudmaas.com/v1',
    apiKeyUrl: 'https://console.tencentcloud.com/tokenhub/apikey?regionId=1',
  },
  {
    name: 'SiliconFlow',
    baseUrl: 'https://api.siliconflow.cn/v1',
    apiKeyUrl: 'https://cloud.siliconflow.cn/account/ak',
  },
  {
    name: 'SiliconFlow Intl',
    baseUrl: 'https://api.siliconflow.com/v1',
    apiKeyUrl: 'https://cloud.siliconflow.com/account/ak',
  },
  {
    name: 'OpenRouter',
    baseUrl: 'https://openrouter.ai/api/v1',
    apiKeyUrl: 'https://openrouter.ai/keys',
  },
  {
    name: 'Kilo Gateway',
    baseUrl: 'https://ai-gateway.kilo.ai/api/v1',
    apiKeyUrl: 'https://kilo.ai/docs/getting-started/setup-authentication#kilo-gateway-api-key',
  },
  {
    name: 'ZenMux',
    baseUrl: 'https://zenmux.ai/api/v1',
    apiKeyUrl: 'https://zenmux.ai/platform/pay-as-you-go',
  },
  {
    name: 'AIHubMix',
    baseUrl: 'https://aihubmix.com/v1',
    apiKeyUrl: 'https://console.aihubmix.com/',
  },
  {
    name: 'Chutes',
    baseUrl: 'https://llm.chutes.ai/v1',
    apiKeyUrl: 'https://www.chutes.ai/docs/getting-started/authentication#api-keys',
  },
  {
    name: 'Grok',
    baseUrl: 'https://api.x.ai/v1',
    apiKeyUrl: 'https://console.x.ai/',
    apiFormat: 'xai_responses',
  },
  {
    name: 'Groq',
    baseUrl: 'https://api.groq.com/openai/v1',
    apiKeyUrl: 'https://console.groq.com/keys',
  },
  {
    name: 'StepFun',
    baseUrl: 'https://api.stepfun.com/v1',
    apiKeyUrl: 'https://platform.stepfun.com/interface-key',
  },
  {
    name: '302.AI',
    baseUrl: 'https://api.302.ai/v1',
    apiKeyUrl: 'https://302.ai',
  },
  {
    name: 'Mistral',
    baseUrl: 'https://api.mistral.ai/v1',
    apiKeyUrl: 'https://console.mistral.ai/api-keys',
  },
  {
    name: 'Together',
    baseUrl: 'https://api.together.xyz/v1',
    apiKeyUrl: 'https://api.together.ai/settings/api-keys',
  },
  {
    name: 'Fireworks',
    baseUrl: 'https://api.fireworks.ai/inference/v1',
    apiKeyUrl: 'https://fireworks.ai/account/api-keys',
  },
  {
    name: 'Perplexity',
    baseUrl: 'https://api.perplexity.ai',
    apiKeyUrl: 'https://www.perplexity.ai/settings/api',
  },
  {
    name: 'PPIO',
    baseUrl: 'https://api.ppio.com/openai/v1',
    apiKeyUrl: 'https://ppio.com/settings/key-management',
  },
  {
    name: 'Vercel AI Gateway',
    baseUrl: 'https://ai-gateway.vercel.sh/v1',
    apiKeyUrl: 'https://vercel.com/d?title=AI+Gateway+API+Keys&to=%2F%5Bteam%5D%2F~%2Fai-gateway%2Fapi-keys',
  },
  {
    name: 'NVIDIA NIM',
    baseUrl: 'https://integrate.api.nvidia.com/v1',
    apiKeyUrl: 'https://build.nvidia.com/models',
  },
  {
    name: 'Cerebras',
    baseUrl: 'https://api.cerebras.ai/v1',
    apiKeyUrl: 'https://cloud.cerebras.ai/',
  },
  {
    name: 'DeepInfra',
    baseUrl: 'https://api.deepinfra.com/v1/openai',
    apiKeyUrl: 'https://deepinfra.com/dash/keys',
  },
  {
    name: 'SambaNova',
    baseUrl: 'https://api.sambanova.ai/v1',
    apiKeyUrl: 'https://cloud.sambanova.ai/apis',
  },
  {
    name: 'Novita AI',
    baseUrl: 'https://api.novita.ai/openai/v1',
    apiKeyUrl: 'https://novita.ai/settings/key-management',
  },
  {
    name: 'Ollama',
    baseUrl: 'https://ollama.com/v1',
    apiKeyUrl: 'https://ollama.com/settings/keys',
  },
  {
    name: 'Ollama Local',
    baseUrl: 'http://127.0.0.1:11434/v1',
  },
  {
    name: 'LM Studio',
    baseUrl: 'http://127.0.0.1:1234/v1',
  },
  {
    name: 'ModelScope',
    baseUrl: 'https://api-inference.modelscope.cn/v1',
    apiKeyUrl: 'https://modelscope.cn/my/myaccesstoken',
  },
  {
    name: 'GitHub Models',
    baseUrl: 'https://models.github.ai/inference',
    apiKeyUrl: 'https://github.com/settings/tokens',
  },
]
