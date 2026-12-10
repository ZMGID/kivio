import type { ImPlatform } from '../../api/imContracts'
import feishuIcon from './icons/feishu.png'
import wecomIcon from './icons/wecom.png'
import wechatIcon from './icons/wechat.svg'
import qqIcon from './icons/qq.svg'
import telegramIcon from './icons/telegram.svg'
import dingtalkIcon from './icons/dingtalk.svg'
import discordIcon from './icons/discord.svg'
import slackIcon from './icons/slack.svg'
import onebotIcon from './icons/onebot.png'
import kookIcon from './icons/kook.png'
import mattermostIcon from './icons/mattermost.svg'
import matrixIcon from './icons/matrix.svg'
import imessageIcon from './icons/imessage.svg'

const PLATFORM_ICON_SRC: Record<ImPlatform, string> = {
  feishu: feishuIcon,
  wecom: wecomIcon,
  wechat: wechatIcon,
  qq: qqIcon,
  telegram: telegramIcon,
  dingtalk: dingtalkIcon,
  discord: discordIcon,
  slack: slackIcon,
  onebot: onebotIcon,
  kook: kookIcon,
  mattermost: mattermostIcon,
  matrix: matrixIcon,
  imessage: imessageIcon,
}

export function ImPlatformGlyph({
  platform,
  size = 20,
}: {
  platform: ImPlatform
  size?: number
}) {
  return (
    <img
      src={PLATFORM_ICON_SRC[platform]}
      alt=""
      width={size}
      height={size}
      aria-hidden="true"
      draggable={false}
      className="block shrink-0 select-none object-contain"
    />
  )
}

export function ImPlatformBadge({
  platform,
  size = 'md',
}: {
  platform: ImPlatform
  size?: 'sm' | 'md' | 'lg'
}) {
  const glyphSize = size === 'sm' ? 16 : size === 'lg' ? 26 : 22
  return (
    <span
      className={`kv-im-platform-badge kv-im-platform-badge--${size}`}
      data-im-platform={platform}
      aria-hidden="true"
    >
      <ImPlatformGlyph platform={platform} size={glyphSize} />
    </span>
  )
}
