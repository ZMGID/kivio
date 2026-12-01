// Kivio 定制线性工具图标体系（与 NavIcons.tsx 同源视觉语言）：
// 24x24 光学网格（主形控制在 3.5..20.5）、圆润折角、克制的实心焦点圆点、
// fill=none + stroke=currentColor，自动适配浅色/深色主题与运行态动画。

export interface ToolActionIconProps {
  size?: number
  strokeWidth?: number
  className?: string
  'data-tool-icon'?: string
}

function iconProps(name: string, { size = 14, strokeWidth = 1.85, className }: ToolActionIconProps) {
  return {
    width: size,
    height: size,
    viewBox: '0 0 24 24',
    fill: 'none',
    stroke: 'currentColor',
    strokeWidth,
    strokeLinecap: 'round' as const,
    strokeLinejoin: 'round' as const,
    'aria-hidden': true as const,
    'data-tool-icon': name,
    className,
  }
}

// 读取文件（外部 CLI / 图片查看）：温润双弧眼廓 + 实心聚焦瞳点
export function ToolReadIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('read', props)}>
      <path d="M3 12C5.2 7.8 8.3 5.75 12 5.75C15.7 5.75 18.8 7.8 21 12C18.8 16.2 15.7 18.25 12 18.25C8.3 18.25 5.2 16.2 3 12Z" />
      <circle cx="12" cy="12" r="3.1" />
      <circle cx="12" cy="12" r="1.05" fill="currentColor" stroke="none" />
    </svg>
  )
}

// 编辑文件（外部 CLI）：斜向笔尖 + 底部书写基线
export function ToolEditIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('edit', props)}>
      <path d="M14.75 5.25L18.75 9.25L9.5 18.5L4.5 19.5L5.5 14.5L14.75 5.25Z" />
      <path d="M12.75 7.25L16.75 11.25" />
      <path d="M13.5 19.5H20" />
    </svg>
  )
}

// 写入新文件（外部 CLI）：圆角文档 + 右上角折耳 + 笔迹横线
export function ToolWriteIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('write', props)}>
      <path d="M13.5 3.5H7A2.5 2.5 0 0 0 4.5 6V18A2.5 2.5 0 0 0 7 20.5H17A2.5 2.5 0 0 0 19.5 18V9.5L13.5 3.5Z" />
      <path d="M13.5 3.5V9.5H19.5" />
      <path d="M8.5 13.5H15.5" />
      <path d="M8.5 16.75H12.5" />
      <circle cx="15.25" cy="16.75" r="0.95" fill="currentColor" stroke="none" />
    </svg>
  )
}

// 文件大纲：圆角文档 + 结构化层级线条与实心根节点
export function ToolOutlineIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('outline', props)}>
      <rect x="4" y="3.5" width="16" height="17" rx="3" />
      <circle cx="8.25" cy="8.25" r="1.15" fill="currentColor" stroke="none" />
      <path d="M11.5 8.25H16.25" />
      <path d="M8.25 12H16.25" />
      <path d="M10.5 15.75H16.25" />
    </svg>
  )
}

// 符号 / LSP：雕琢花括号 + 中心聚焦实心点
export function ToolSymbolIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('symbol', props)}>
      <path d="M8.5 4.25C6.5 4.25 5.75 5.5 5.75 7.25V9.4C5.75 10.75 4.85 11.6 3.5 12C4.85 12.4 5.75 13.25 5.75 14.6V16.75C5.75 18.5 6.5 19.75 8.5 19.75" />
      <path d="M15.5 4.25C17.5 4.25 18.25 5.5 18.25 7.25V9.4C18.25 10.75 19.15 11.6 20.5 12C19.15 12.4 18.25 13.25 18.25 14.6V16.75C18.25 18.5 17.5 19.75 15.5 19.75" />
      <circle cx="12" cy="12" r="1.65" fill="currentColor" stroke="none" />
    </svg>
  )
}

// 停止后台任务：圆环 + 实心圆角方块核心
export function ToolStopIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('stop', props)}>
      <circle cx="12" cy="12" r="8.5" />
      <rect x="8.75" y="8.75" width="6.5" height="6.5" rx="1.5" fill="currentColor" stroke="none" />
    </svg>
  )
}

// 实时监控：圆角视框 + 脉搏波形 + 实心状态点
export function ToolMonitorIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('monitor', props)}>
      <rect x="3.5" y="4.5" width="17" height="15" rx="3" />
      <path d="M6.25 12.5H8.8L10.4 8.75L12.6 15.5L14.2 12.5H17.75" />
    </svg>
  )
}

// 代码执行：圆角代码盒 + < / >
export function ToolCodeEvalIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('eval', props)}>
      <rect x="3.5" y="4" width="17" height="16" rx="3" />
      <path d="M9.25 9.25L6.5 12L9.25 14.75" />
      <path d="M14.75 9.25L17.5 12L14.75 14.75" />
      <path d="M12.75 8.5L11.25 15.5" />
    </svg>
  )
}

// Glob / 查找文件：圆角文档 + 右下角嵌入式检索镜
export function ToolGlobIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('glob', props)}>
      <path d="M10 19.5H6.75A2.5 2.5 0 0 1 4.25 17V6A2.5 2.5 0 0 1 6.75 3.5H13.5L18.25 8.25V10.5" />
      <path d="M13.5 3.5V8.25H18.25" />
      <circle cx="15.25" cy="15.25" r="3.25" />
      <path d="M17.75 17.75L20.25 20.25" />
    </svg>
  )
}

// 抓取网页：顶部云/弧线 + 向下抓取箭头 + 托盘
export function ToolFetchIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('fetch', props)}>
      <path d="M12 4V14.75" />
      <path d="M8.25 11.25L12 15L15.75 11.25" />
      <path d="M4.25 15.5V17.5A2.5 2.5 0 0 0 6.75 20H17.25A2.5 2.5 0 0 0 19.75 17.5V15.5" />
    </svg>
  )
}

// 浏览器子代理：圆角窗口 + 顶栏控制点 + 内部游标
export function ToolBrowserIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('browser', props)}>
      <rect x="3.5" y="4" width="17" height="16" rx="3" />
      <path d="M3.5 8.75H20.5" />
      <circle cx="6.75" cy="6.4" r="0.9" fill="currentColor" stroke="none" />
      <circle cx="9.6" cy="6.4" r="0.9" fill="currentColor" stroke="none" />
      <path d="M10.25 11.75L15 14L12.8 14.85L11.95 17.05L10.25 11.75Z" />
    </svg>
  )
}

// 自动化工作流：起止圆角节点 + 顺滑连线 + 实心执行点
export function ToolFlowIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('automation', props)}>
      <rect x="3.5" y="3.75" width="7" height="7" rx="2.25" />
      <rect x="13.5" y="13.25" width="7" height="7" rx="2.25" />
      <path d="M10.5 7.25H14.5A2.5 2.5 0 0 1 17 9.75V13.25" />
      <circle cx="7" cy="7.25" r="1.1" fill="currentColor" stroke="none" />
      <circle cx="17" cy="16.75" r="1.1" fill="currentColor" stroke="none" />
    </svg>
  )
}

// Goal 目标与聚焦：开口外环（呼应 TasksIcon）+ 内环 + 实心靶心
export function ToolGoalIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('goal', props)}>
      <path d="M19.75 12A7.75 7.75 0 1 1 15.2 4.95" />
      <circle cx="12" cy="12" r="4.25" />
      <circle cx="12" cy="12" r="1.45" fill="currentColor" stroke="none" />
      <path d="M15.25 8.75L19.75 4.25" />
    </svg>
  )
}

// 生成图像：圆角画框 + 地平线弧 + 右上四芒星
export function ToolImageGenIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('image-gen', props)}>
      <path d="M13 4.5H6.75A2.75 2.75 0 0 0 4 7.25V17.25A2.75 2.75 0 0 0 6.75 20H16.75A2.75 2.75 0 0 0 19.5 17.25V11" />
      <path d="M4.5 16.5L8.75 12.25L12.25 15.5L15 13L19.25 17.25" />
      <circle cx="8.5" cy="9" r="1.2" fill="currentColor" stroke="none" />
      <path d="M18.25 2.75C18.55 4.45 19.05 4.95 20.75 5.25C19.05 5.55 18.55 6.05 18.25 7.75C17.95 6.05 17.45 5.55 15.75 5.25C17.45 4.95 17.95 4.45 18.25 2.75Z" fill="currentColor" stroke="none" />
    </svg>
  )
}

// 编辑图像：斜向魔棒 + 四芒星芒
export function ToolImageEditIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('image-edit', props)}>
      <path d="M4.5 19.5L15.25 8.75" />
      <path d="M12.75 6.25L17.75 11.25" />
      <path d="M17.5 3C17.8 4.6 18.25 5.05 19.85 5.35C18.25 5.65 17.8 6.1 17.5 7.7C17.2 6.1 16.75 5.65 15.15 5.35C16.75 5.05 17.2 4.6 17.5 3Z" fill="currentColor" stroke="none" />
      <circle cx="7.5" cy="8.5" r="1.1" fill="currentColor" stroke="none" />
    </svg>
  )
}

// HTML 渲染 / 预览：圆角分栏预览窗
export function ToolHtmlIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('html', props)}>
      <rect x="3.5" y="4" width="17" height="16" rx="3" />
      <path d="M3.5 9H20.5" />
      <path d="M9.5 9V20" />
      <circle cx="6.5" cy="6.5" r="0.9" fill="currentColor" stroke="none" />
    </svg>
  )
}

// 交付产物：等轴开口礼盒 + 上升箭头
export function ToolArtifactsIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('artifacts', props)}>
      <path d="M12 3.25L19.75 7.25V16.75L12 20.75L4.25 16.75V7.25L12 3.25Z" />
      <path d="M4.25 7.25L12 11.25L19.75 7.25" />
      <path d="M12 11.25V20.75" />
    </svg>
  )
}

// 批处理：三层胶囊卡片
export function ToolBatchIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('batch', props)}>
      <rect x="4" y="4" width="16" height="5.25" rx="2" />
      <path d="M5.25 13.5H18.75" />
      <path d="M6.75 18H17.25" />
    </svg>
  )
}

// 工具路由分发：实心起点 + 折线箭头
export function ToolRouteIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('route', props)}>
      <circle cx="6" cy="18" r="2.25" />
      <circle cx="18" cy="6" r="2.25" />
      <path d="M8.25 18H13A3 3 0 0 0 16 15V12A3 3 0 0 1 19 9" />
      <path d="M15.75 6H11A3 3 0 0 0 8 9V12" />
    </svg>
  )
}

// 删除文件：极简圆角垃圾筒
export function ToolDeleteIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('delete', props)}>
      <path d="M4.5 7H19.5" />
      <path d="M9.25 7V5A1.5 1.5 0 0 1 10.75 3.5H13.25A1.5 1.5 0 0 1 14.75 5V7" />
      <path d="M6.75 7L7.6 18.25A2.25 2.25 0 0 0 9.85 20.25H14.15A2.25 2.25 0 0 0 16.4 18.25L17.25 7" />
      <path d="M10.25 11V16.25M13.75 11V16.25" />
    </svg>
  )
}

// 移动文件：圆角目录 + 移出箭头
export function ToolMoveIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('move', props)}>
      <path d="M19.75 11V8.75A2.25 2.25 0 0 0 17.5 6.5H11.5L9.75 4.5H6.25A2.25 2.25 0 0 0 4 6.75V17.25A2.25 2.25 0 0 0 6.25 19.5H12" />
      <path d="M14.25 16H20" />
      <path d="M17.5 13.5L20 16L17.5 18.5" />
    </svg>
  )
}

// 复制文件：双层圆角文档
export function ToolCopyIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('copy', props)}>
      <rect x="8.5" y="8.5" width="11.5" height="11.5" rx="2.5" />
      <path d="M15.5 8.5V6.25A2.25 2.25 0 0 0 13.25 4H6.25A2.25 2.25 0 0 0 4 6.25V13.25A2.25 2.25 0 0 0 6.25 15.5H8.5" />
    </svg>
  )
}

// 新建目录：圆角文件夹 + 加号
export function ToolFolderPlusIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('create-dir', props)}>
      <path d="M20 17.25A2.25 2.25 0 0 1 17.75 19.5H6.25A2.25 2.25 0 0 1 4 17.25V6.75A2.25 2.25 0 0 1 6.25 4.5H9.75L11.5 6.5H17.75A2.25 2.25 0 0 1 20 8.75V17.25Z" />
      <path d="M12 10.5V15.5M9.5 13H14.5" />
    </svg>
  )
}

// 浏览目录：圆角文件夹 + 内折线
export function ToolFolderIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('folder', props)}>
      <path d="M20 17.25A2.25 2.25 0 0 1 17.75 19.5H6.25A2.25 2.25 0 0 1 4 17.25V6.75A2.25 2.25 0 0 1 6.25 4.5H9.75L11.5 6.5H17.75A2.25 2.25 0 0 1 20 8.75V17.25Z" />
      <path d="M4.25 10.25H19.75" />
    </svg>
  )
}

// 发送消息：几何纸飞机
export function ToolSendIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('send', props)}>
      <path d="M20 4L10.5 13.5" />
      <path d="M20 4L14.25 20L10.5 13.5L4 9.75L20 4Z" />
    </svg>
  )
}

// 保存专家：圆角收藏磁盘
export function ToolSaveIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('save', props)}>
      <path d="M15.75 4H6.5A2.5 2.5 0 0 0 4 6.5V17.5A2.5 2.5 0 0 0 6.5 20H17.5A2.5 2.5 0 0 0 20 17.5V8.25L15.75 4Z" />
      <path d="M8.5 4V8.5H14.5V4" />
      <rect x="8.25" y="13" width="7.5" height="7" rx="1.25" />
    </svg>
  )
}

// 子代理 / 蜂群：开口轨道环 + 中心四芒星核 + 右上卫星子节点（替代卡通机器人头）
export function ToolAgentIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('agent', props)}>
      <path d="M19.5 10.2A7.75 7.75 0 1 1 13.8 4.5" />
      <circle cx="18.1" cy="5.9" r="2.25" />
      <path
        d="M12 7.6C12.45 10.1 13.9 11.55 16.4 12C13.9 12.45 12.45 13.9 12 16.4C11.55 13.9 10.1 12.45 7.6 12C10.1 11.55 11.55 10.1 12 7.6Z"
        fill="currentColor"
        stroke="none"
      />
    </svg>
  )
}

// 团队协作：三节点等边协作拓扑 + 中心汇聚实心点（替代通用双人剪影）
export function ToolTeamIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('team', props)}>
      <circle cx="12" cy="5.75" r="2.5" />
      <circle cx="5.75" cy="17" r="2.5" />
      <circle cx="18.25" cy="17" r="2.5" />
      <path d="M10.75 8.05L7 14.7" />
      <path d="M13.25 8.05L17 14.7" />
      <path d="M8.35 17H15.65" />
      <circle cx="12" cy="13.25" r="1.1" fill="currentColor" stroke="none" />
    </svg>
  )
}

// Git Worktree：分支岔口 + 实心当前分支节点
export function ToolWorktreeIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('worktree', props)}>
      <circle cx="7" cy="6.25" r="2.25" />
      <circle cx="7" cy="17.75" r="2.25" />
      <circle cx="17.25" cy="8.5" r="2.25" fill="currentColor" stroke="none" />
      <path d="M7 8.5V15.5" />
      <path d="M7 15.5C7 12.25 10.25 11.75 14 11.5C15.8 11.35 17.25 10.3 17.25 8.5" />
    </svg>
  )
}

// 权限 / 访问：圆润盾牌 + 实心锁点
export function ToolAccessIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('access', props)}>
      <path d="M12 3.5L19 6.25V11.75C19 16.1 16 19.25 12 20.5C8 19.25 5 16.1 5 11.75V6.25L12 3.5Z" />
      <circle cx="12" cy="11.25" r="1.4" fill="currentColor" stroke="none" />
      <path d="M12 12.65V15" />
    </svg>
  )
}

// 远程触发：极简闪电
export function ToolTriggerIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('trigger', props)}>
      <path d="M13.25 3.25L5.25 13.25H11.5L10.75 20.75L18.75 10.75H12.5L13.25 3.25Z" />
    </svg>
  )
}

// 通知推送：圆润铃铛 + 实心铃舌点
export function ToolNotifyIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('notify', props)}>
      <path d="M6.25 14.75V10.5A5.75 5.75 0 0 1 17.75 10.5V14.75L19.5 17.25H4.5L6.25 14.75Z" />
      <circle cx="12" cy="20" r="1.25" fill="currentColor" stroke="none" />
    </svg>
  )
}

// 向用户提问：圆润气泡 + 问号与实心点
export function ToolAskUserIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('ask-user', props)}>
      <path d="M12 4A7.75 7.75 0 0 0 5.3 15.6L4.25 19.75L8.4 18.7A7.75 7.75 0 1 0 12 4Z" />
      <path d="M9.75 9.5A2.25 2.25 0 0 1 14 10.5C14 11.8 12 12.1 12 13.4" />
      <circle cx="12" cy="15.8" r="0.95" fill="currentColor" stroke="none" />
    </svg>
  )
}

// 通用未知工具兜底：Kivio 圆角六角模块 + 实心内核（替代默认扳手）
export function ToolGenericIcon(props: ToolActionIconProps) {
  return (
    <svg {...iconProps('tool', props)}>
      <path d="M12 3.5L19.25 7.75V16.25L12 20.5L4.75 16.25V7.75L12 3.5Z" />
      <circle cx="12" cy="12" r="2.5" />
    </svg>
  )
}
