import { useEffect, useLayoutEffect, useRef, useState, type ChangeEvent } from 'react'
import { createPortal } from 'react-dom'
import { Palette, Pencil, Upload } from 'lucide-react'
import type { BotAvatar as BotAvatarType } from '../../api/botContracts'
import { Button } from '../../components/Button'
import {
  CX,
  CY,
  alignTop,
  bodyPoints,
  placeEye,
  resampleClosed,
  type EyeSpec,
  type Pt,
} from '../kivioBlobShapes'
import { BLOB_EYE } from '../kivioBlobSim'
import { createBlobProjector, type VolumePose } from '../kivioBlobVolume'
import { readAvatarImageFile } from './botAvatarUtils'
import { BOT_COLORS, BOT_EMOJIS, BOT_MASCOTS, resolveBotInkColor } from './botsStore'

const TAU = Math.PI * 2
const SILHOUETTE_SAMPLES = 88

function smin(a: number, b: number, k: number): number {
  const h = Math.max(k - Math.abs(a - b), 0) / k
  return Math.min(a, b) - h * h * k * 0.25
}

function sdCircle(px: number, py: number, cx: number, cy: number, r: number): number {
  return Math.hypot(px - cx, py - cy) - r
}

function sdSuperellipse(
  px: number,
  py: number,
  cx: number,
  cy: number,
  rx: number,
  ry: number,
  n: number,
  tilt = 0,
): number {
  let x = px - cx
  let y = py - cy
  if (tilt) {
    const c = Math.cos(tilt)
    const s = Math.sin(tilt)
    const nx = x * c + y * s
    const ny = -x * s + y * c
    x = nx
    y = ny
  }
  const dx = Math.abs(x) / rx
  const dy = Math.abs(y) / ry
  const d = (dx ** n + dy ** n) ** (1 / n)
  return (d - 1) * Math.min(rx, ry)
}

function sdTaperedCapsule(
  px: number,
  py: number,
  ax: number,
  ay: number,
  bx: number,
  by: number,
  ra: number,
  rb: number,
): number {
  const vx = bx - ax
  const vy = by - ay
  const lenSq = vx * vx + vy * vy
  const t = lenSq > 1e-6 ? Math.max(0, Math.min(1, ((px - ax) * vx + (py - ay) * vy) / lenSq)) : 0
  const qx = ax + vx * t
  const qy = ay + vy * t
  const r = ra + (rb - ra) * t
  return Math.hypot(px - qx, py - qy) - r
}

function traceStarSdf(sdf: (x: number, y: number) => number, count = SILHOUETTE_SAMPLES): Pt[] {
  const pts: Pt[] = []
  for (let i = 0; i < count; i++) {
    const a = (i / count) * TAU - Math.PI / 2
    const ca = Math.cos(a)
    const sa = Math.sin(a)
    let lo = 20
    let hi = 104
    for (let step = 0; step < 15; step++) {
      const mid = (lo + hi) * 0.5
      if (sdf(mid * ca, mid * sa) <= 0) lo = mid
      else hi = mid
    }
    const r = (lo + hi) * 0.5
    pts.push([CX + r * ca, CY + r * sa])
  }
  return pts
}

function smoothClosedPath(pts: Pt[]): string {
  const n = pts.length
  if (n < 3) return ''
  let d = `M${pts[0][0].toFixed(2)} ${pts[0][1].toFixed(2)}`
  for (let i = 0; i < n; i++) {
    const p0 = pts[(i - 1 + n) % n]
    const p1 = pts[i]
    const p2 = pts[(i + 1) % n]
    const p3 = pts[(i + 2) % n]
    const c1x = p1[0] + (p2[0] - p0[0]) / 6
    const c1y = p1[1] + (p2[1] - p0[1]) / 6
    const c2x = p2[0] - (p3[0] - p1[0]) / 6
    const c2y = p2[1] - (p3[1] - p1[1]) / 6
    d += `C${c1x.toFixed(2)} ${c1y.toFixed(2)} ${c2x.toFixed(2)} ${c2y.toFixed(2)} ${p2[0].toFixed(2)} ${p2[1].toFixed(2)}`
  }
  return `${d}Z`
}

/** Bold crescent smile arch (^ ^) that stays legible down to 17px–22px sidebar sizes. */
function boldHappyArch(rx: number, ry: number, xOffset: number, yOffset: number, side: -1 | 1): Pt[] {
  const half = 24
  const thickness = 13.8
  const pts: Pt[] = []
  for (let i = 0; i < half; i++) {
    const u = -1 + (2 * i) / (half - 1)
    pts.push([u * rx, -ry * (1 - u * u)])
  }
  for (let i = half - 1; i >= 0; i--) {
    const u = -1 + (2 * i) / (half - 1)
    pts.push([u * rx * 0.88, -ry * (1 - u * u) + thickness * (1 - 0.3 * u * u)])
  }
  const shiftY = ry * 0.38 - thickness * 0.34
  return alignTop(pts.map(([x, y]) => [CX + side * xOffset + x, CY + yOffset + y + shiftY]))
}

/** Bold downward-curved content smile (u u) for warm satisfied expressions. */
function boldContentArch(rx: number, ry: number, xOffset: number, yOffset: number, side: -1 | 1): Pt[] {
  const half = 24
  const thickness = 13.5
  const pts: Pt[] = []
  for (let i = 0; i < half; i++) {
    const u = -1 + (2 * i) / (half - 1)
    pts.push([u * rx, -( -ry * (1 - u * u) )])
  }
  for (let i = half - 1; i >= 0; i--) {
    const u = -1 + (2 * i) / (half - 1)
    pts.push([u * rx * 0.88, -( -ry * (1 - u * u) + thickness * (1 - 0.3 * u * u) )])
  }
  const shiftY = -(ry * 0.36 - thickness * 0.34)
  return alignTop(pts.map(([x, y]) => [CX + side * xOffset + x, CY + yOffset + y + shiftY]))
}

/** Half-lidded sleepy bowl eye with bold mass so it stays sharp at small icon sizes. */
function boldSleepyEye(rx: number, ry: number, xOffset: number, yOffset: number, side: -1 | 1): Pt[] {
  const topCount = 16
  const arcCount = 32
  const flatY = -ry * 0.25
  const pts: Pt[] = []
  for (let i = 0; i < topCount; i++) {
    pts.push([-rx + (2 * rx * i) / (topCount - 1), flatY])
  }
  for (let i = 0; i < arcCount; i++) {
    const th = (i / arcCount) * Math.PI
    pts.push([rx * Math.cos(th), flatY + ry * 1.18 * Math.sin(th)])
  }
  return alignTop(pts.map(([x, y]) => [CX + side * xOffset + x, CY + yOffset + y]))
}

/** Plump 4-point sparkle star eye that avoids thin hairlines at small sizes. */
function plumpSparkleEye(outerR: number, xOffset: number, yOffset: number, side: -1 | 1): Pt[] {
  const innerR = outerR * 0.46
  const verts: Pt[] = []
  for (let i = 0; i < 8; i++) {
    const a = (i / 8) * TAU - Math.PI / 2
    const r = i % 2 === 0 ? outerR : innerR
    verts.push([CX + side * xOffset + r * Math.cos(a), CY + yOffset + r * Math.sin(a)])
  }
  return alignTop(resampleClosed(verts, 48))
}

export interface MomoPreset {
  volumeBase: 'circle' | 'squircle'
  pose: VolumePose
  buildBody: () => Pt[]
  buildEyes: () => [Pt[], Pt[]]
}

function pairFromSpecs(left: EyeSpec, right?: EyeSpec): [Pt[], Pt[]] {
  return [placeEye(left, -1), placeEye(right ?? left, 1)]
}

/**
 * Kivio 墨团家族 (Momo Crew · 20 款)：
 * 全部共享 KivioBlob 的「单色有机墨块 + 暖象牙色 3D 球面投射眼神」基因。
 * 注意 kivioBlobVolume 中 pitch > 0 为抬头（眼睛向球体上半部透视推进），yaw > 0 为朝右看。
 */
const MOMO_PRESETS: Record<string, MomoPreset> = {
  // 1. 墨墨 · 全能：手捏圆润鹅卵墨团 + 经典 Kivio 右上 3D 凝视药丸眼
  seahorse: {
    volumeBase: 'circle',
    pose: { yaw: 0.52, pitch: 0.38, squash: 1 },
    buildBody: () => {
      const pts: Pt[] = []
      for (let i = 0; i < SILHOUETTE_SAMPLES; i++) {
        const a = (i / SILHOUETTE_SAMPLES) * TAU - Math.PI / 2
        const r = 82 * (1 + 0.042 * Math.sin(3 * a + 0.75) + 0.022 * Math.sin(5 * a - 0.4))
        pts.push([CX + r * Math.cos(a), CY + r * Math.sin(a)])
      }
      return pts
    },
    buildEyes: () =>
      pairFromSpecs({ kind: 'pill', rx: 12.5, ry: 19.5, n: 2.8, x: 24, y: -2 }),
  },

  // 2. 晴团 · 简报：对称 6 瓣暖阳花朵团 + 元气眨眼笑（左弯月笑眼 + 右圆亮眼）
  sunbird: {
    volumeBase: 'circle',
    pose: { yaw: 0.42, pitch: 0.32, squash: 1 },
    buildBody: () => {
      const pts: Pt[] = []
      for (let i = 0; i < SILHOUETTE_SAMPLES; i++) {
        const a = (i / SILHOUETTE_SAMPLES) * TAU - Math.PI / 2
        const r = 79.5 + 6.8 * Math.cos(6 * a)
        pts.push([CX + r * Math.cos(a), CY + r * Math.sin(a)])
      }
      return pts
    },
    buildEyes: () => [
      boldHappyArch(16.5, 12, 23, 0, -1),
      placeEye({ kind: 'dot', rx: 14.5, ry: 16, n: 2.3, x: 24, y: -1 }, 1),
    ],
  },

  // 3. 豆团 · 跟进：双圆耳软糯团 + 乖巧圆豆眼（左上凝视）
  otter: {
    volumeBase: 'circle',
    pose: { yaw: -0.4, pitch: 0.3, squash: 0.98 },
    buildBody: () =>
      traceStarSdf((x, y) => {
        const core = sdSuperellipse(x, y, 0, 8, 80, 72, 2.35)
        const earL = sdCircle(x, y, -48, -51, 25)
        const earR = sdCircle(x, y, 48, -51, 25)
        return smin(core, Math.min(earL, earR), 13)
      }),
    buildEyes: () =>
      pairFromSpecs({ kind: 'dot', rx: 14.5, ry: 15.5, n: 2.3, x: 24, y: 2 }),
  },

  // 4. 方团 · 审查：微倾建筑感圆方墨块 + 专注内倾锐利眼
  owl: {
    volumeBase: 'squircle',
    pose: { yaw: 0.44, pitch: 0.3, squash: 1 },
    buildBody: () =>
      traceStarSdf((x, y) => sdSuperellipse(x, y, 0, 0, 76, 76, 4.1, -0.15)),
    buildEyes: () =>
      pairFromSpecs({ kind: 'pill', rx: 11.5, ry: 18.8, n: 3, tilt: 0.34, x: 23, y: 0 }),
  },

  // 5. 锋团 · 猎手：饱满尖耳灵狐墨团 + 敏锐一大一眯侦探眼
  fox: {
    volumeBase: 'circle',
    pose: { yaw: -0.44, pitch: 0.28, squash: 1 },
    buildBody: () =>
      traceStarSdf((x, y) => {
        const core = sdSuperellipse(x, y, 0, 11, 79, 68, 2.35)
        const earL = sdTaperedCapsule(x, y, -36, -38, -55, -77, 24, 10.5)
        const earR = sdTaperedCapsule(x, y, 36, -38, 55, -77, 24, 10.5)
        return smin(core, Math.min(earL, earR), 11)
      }),
    buildEyes: () =>
      pairFromSpecs(
        { kind: 'pill', rx: 12.5, ry: 19.5, n: 2.8, tilt: 0.14, x: 24, y: 3 },
        { kind: 'pill', rx: 14.2, ry: 11.2, n: 3.1, tilt: 0.1, x: 24, y: 5 },
      ),
  },

  // 6. 云团 · 巡检：蓬松五朵云墨团 + 沉稳高挑巡视眼
  beaver: {
    volumeBase: 'circle',
    pose: { yaw: 0.46, pitch: 0.38, squash: 1 },
    buildBody: () =>
      traceStarSdf((x, y) => {
        const c0 = sdSuperellipse(x, y, 0, 12, 62, 50, 2.6)
        const c1 = sdCircle(x, y, -26, -23, 45)
        const c2 = sdCircle(x, y, 22, -31, 50)
        const c3 = sdCircle(x, y, -48, 16, 42)
        const c4 = sdCircle(x, y, 48, 16, 42)
        return smin(smin(c0, smin(c1, c2, 12), 12), Math.min(c3, c4), 11)
      }),
    buildEyes: () =>
      pairFromSpecs({ kind: 'pill', rx: 12.2, ry: 17.8, n: 2.8, x: 23, y: -1 }),
  },

  // 7. 泡团 · 纪要：左下气泡尾对话墨团 + 弯弯双笑眼
  penguin: {
    volumeBase: 'circle',
    pose: { yaw: -0.42, pitch: 0.32, squash: 1 },
    buildBody: () =>
      traceStarSdf((x, y) => {
        const core = sdSuperellipse(x, y, 3, -2, 80, 76, 2.35)
        const tail = sdTaperedCapsule(x, y, -34, 34, -66, 66, 23, 9.5)
        return smin(core, tail, 11)
      }),
    buildEyes: () => [
      boldHappyArch(16, 12.2, 23, 0, -1),
      boldHappyArch(16, 12.2, 23, 0, 1),
    ],
  },

  // 8. 晶团 · 数析：柔和四瓣星钻软垫团 + 双星芒洞察眼
  dolphin: {
    volumeBase: 'squircle',
    pose: { yaw: 0.44, pitch: 0.34, squash: 1 },
    buildBody: () => {
      const pts: Pt[] = []
      for (let i = 0; i < SILHOUETTE_SAMPLES; i++) {
        const a = (i / SILHOUETTE_SAMPLES) * TAU - Math.PI / 2
        const r = 79 + 8.2 * Math.cos(4 * a)
        pts.push([CX + r * Math.cos(a), CY + r * Math.sin(a)])
      }
      return pts
    },
    buildEyes: () => [
      plumpSparkleEye(19.5, 24, 0, -1),
      plumpSparkleEye(19.5, 24, 0, 1),
    ],
  },

  // 9. 芽团 · 成长：头顶双嫩芽墨团 + 澄澈元气大圆眼
  sprout: {
    volumeBase: 'circle',
    pose: { yaw: 0.38, pitch: 0.28, squash: 1 },
    buildBody: () =>
      traceStarSdf((x, y) => {
        const core = sdSuperellipse(x, y, 0, 13, 78, 65, 2.35)
        const leafL = sdTaperedCapsule(x, y, -5, -34, -31, -78, 17.5, 10.5)
        const leafR = sdTaperedCapsule(x, y, 5, -34, 31, -78, 17.5, 10.5)
        return smin(core, Math.min(leafL, leafR), 9.5)
      }),
    buildEyes: () =>
      pairFromSpecs({ kind: 'dot', rx: 15, ry: 16.5, n: 2.3, x: 24, y: 4 }),
  },

  // 10. 兔团 · 灵感：高竖双长耳灵兔团 + 好奇灵动竖眼
  bunny: {
    volumeBase: 'circle',
    pose: { yaw: -0.4, pitch: 0.24, squash: 1 },
    buildBody: () =>
      traceStarSdf((x, y) => {
        const core = sdSuperellipse(x, y, 0, 20, 76, 58, 2.35)
        const earL = sdTaperedCapsule(x, y, -19, -20, -29, -80, 18.5, 12.2)
        const earR = sdTaperedCapsule(x, y, 19, -20, 27, -77, 18.5, 12.2)
        return smin(core, Math.min(earL, earR), 8.5)
      }),
    buildEyes: () =>
      pairFromSpecs({ kind: 'pill', rx: 12.8, ry: 18.5, n: 2.7, x: 23, y: 8 }),
  },

  // 11. 山团 · 执行：饱满无收腰圆角正三角饭团 + 踏实方圆凝视眼
  onigiri: {
    volumeBase: 'squircle',
    pose: { yaw: 0.42, pitch: 0.3, squash: 1 },
    buildBody: () =>
      traceStarSdf((x, y) => {
        const edgeL = sdTaperedCapsule(x, y, 0, -38, -42, 33, 33, 38)
        const edgeR = sdTaperedCapsule(x, y, 0, -38, 42, 33, 33, 38)
        const edgeB = sdTaperedCapsule(x, y, -42, 33, 42, 33, 38, 38)
        const fill = sdCircle(x, y, 0, 8, 48)
        return Math.min(fill, Math.min(edgeB, Math.min(edgeL, edgeR)))
      }),
    buildEyes: () =>
      pairFromSpecs({ kind: 'pill', rx: 12.8, ry: 16.8, n: 3.2, x: 22, y: 5 }),
  },

  // 12. 滴团 · 专注：纯粹书法水滴墨团 + 清澈凝神眼
  drop: {
    volumeBase: 'circle',
    pose: { yaw: -0.42, pitch: 0.26, squash: 1 },
    buildBody: () =>
      traceStarSdf((x, y) => {
        const belly = sdSuperellipse(x, y, 0, 17, 76, 65, 2.2)
        const tip = sdTaperedCapsule(x, y, 0, 12, 6, -73, 62, 13.5)
        return smin(belly, tip, 12)
      }),
    buildEyes: () =>
      pairFromSpecs({ kind: 'pill', rx: 12.2, ry: 19, n: 2.8, x: 23, y: 6 }),
  },

  // 13. 冠团 · 统筹：三峰小皇冠墨团 + 自信一眯一睁统帅眼
  crown: {
    volumeBase: 'squircle',
    pose: { yaw: 0.4, pitch: 0.26, squash: 1 },
    buildBody: () =>
      traceStarSdf((x, y) => {
        const base = sdSuperellipse(x, y, 0, 16, 79, 62, 2.55)
        const pMid = sdTaperedCapsule(x, y, 0, -24, 0, -76, 20, 11.2)
        const pLeft = sdTaperedCapsule(x, y, -28, -22, -53, -65, 18.5, 10.5)
        const pRight = sdTaperedCapsule(x, y, 28, -22, 53, -65, 18.5, 10.5)
        return smin(base, Math.min(pMid, Math.min(pLeft, pRight)), 9)
      }),
    buildEyes: () =>
      pairFromSpecs(
        { kind: 'pill', rx: 14.5, ry: 7.2, n: 3.4, x: 23, y: 7 },
        { kind: 'dot', rx: 13.8, ry: 16.5, n: 2.4, x: 24, y: 4 },
      ),
  },

  // 14. 闪团 · 速办：九芒闪电脉冲团 + 锐利单星芒眼
  bolt: {
    volumeBase: 'circle',
    pose: { yaw: 0.44, pitch: 0.34, squash: 1 },
    buildBody: () => {
      const count = 90
      const pts: Pt[] = []
      for (let i = 0; i < count; i++) {
        const a = (i / count) * TAU - Math.PI / 2
        const phase = ((9 * (a + Math.PI / 2)) / TAU) % 1
        const tri = 1 - 2 * Math.abs(phase - 0.5)
        const r = 72.5 + 12.5 * tri
        pts.push([CX + r * Math.cos(a), CY + r * Math.sin(a)])
      }
      return pts
    },
    buildEyes: () => [
      placeEye({ kind: 'pill', rx: 11.8, ry: 18.5, n: 3, tilt: 0.32, x: 23, y: 0 }, -1),
      plumpSparkleEye(19.5, 24, -1, 1),
    ],
  },

  // 15. 灵团 · 守夜：三波裙摆小夜灵团 + 夜巡圆润大眼
  ghost: {
    volumeBase: 'circle',
    pose: { yaw: -0.44, pitch: 0.36, squash: 1 },
    buildBody: () =>
      traceStarSdf((x, y) => {
        const dome = sdSuperellipse(x, y, 0, -7, 74, 68, 2.3)
        const wL = sdTaperedCapsule(x, y, -34, 18, -48, 65, 25, 15.5)
        const wC = sdTaperedCapsule(x, y, 0, 20, 0, 69, 24, 15.5)
        const wR = sdTaperedCapsule(x, y, 34, 18, 48, 65, 25, 15.5)
        return smin(dome, Math.min(wC, Math.min(wL, wR)), 8.5)
      }),
    buildEyes: () =>
      pairFromSpecs({ kind: 'dot', rx: 15.8, ry: 17.5, n: 2.2, x: 24, y: -3 }),
  },

  // 16. 心团 · 陪伴：双胶囊切线饱满桃心团 + 温柔满足下弯弧眼 (u u)
  heart: {
    volumeBase: 'circle',
    pose: { yaw: 0.38, pitch: 0.3, squash: 1 },
    buildBody: () =>
      traceStarSdf((x, y) => {
        const wingL = sdTaperedCapsule(x, y, 0, 46, -32, -24, 26, 46)
        const wingR = sdTaperedCapsule(x, y, 0, 46, 32, -24, 26, 46)
        return smin(wingL, wingR, 6)
      }),
    buildEyes: () => [
      boldContentArch(15.5, 11, 23, -2, -1),
      boldContentArch(15.5, 11, 23, -2, 1),
    ],
  },

  // 17. 星团 · 探索：微倾饱满五芒星团 + 仰望好奇双圆眼
  ufo: {
    volumeBase: 'circle',
    pose: { yaw: 0.46, pitch: 0.36, squash: 1 },
    buildBody: () => {
      const count = 90
      const pts: Pt[] = []
      for (let i = 0; i < count; i++) {
        const a = (i / count) * TAU - Math.PI / 2
        const r = 74.5 + 12.5 * Math.cos(5 * (a + Math.PI / 2 - 0.14))
        pts.push([CX + r * Math.cos(a), CY + 2 + r * Math.sin(a)])
      }
      return pts
    },
    buildEyes: () =>
      pairFromSpecs({ kind: 'pill', rx: 12.5, ry: 18, n: 2.7, x: 22, y: 0 }),
  },

  // 18. 牛团 · 攻坚：横展双角攻坚墨块 + 凌厉战意眼
  horns: {
    volumeBase: 'squircle',
    pose: { yaw: -0.38, pitch: 0.26, squash: 1 },
    buildBody: () =>
      traceStarSdf((x, y) => {
        const head = sdSuperellipse(x, y, 0, 12, 74, 63, 3.3)
        const hornL = sdTaperedCapsule(x, y, -44, -20, -76, -58, 19.5, 9.5)
        const hornR = sdTaperedCapsule(x, y, 44, -20, 76, -58, 19.5, 9.5)
        return smin(head, Math.min(hornL, hornR), 9.5)
      }),
    buildEyes: () =>
      pairFromSpecs({ kind: 'pill', rx: 12.2, ry: 17.5, n: 3, tilt: 0.38, x: 23, y: 4 }),
  },

  // 19. 眠团 · 归档：慵懒融化软垫团 + 半阖睡意眼
  sleepy: {
    volumeBase: 'circle',
    pose: { yaw: 0.34, pitch: 0.24, squash: 0.96 },
    buildBody: () =>
      traceStarSdf((x, y) => {
        const puddle = sdSuperellipse(x, y, 0, 19, 89, 58, 2.7)
        const pillow = sdCircle(x, y, -14, -7, 54)
        return smin(puddle, pillow, 16)
      }),
    buildEyes: () => [
      boldSleepyEye(15.5, 13.5, 23, 4, -1),
      boldSleepyEye(15.5, 13.5, 23, 4, 1),
    ],
  },

  // 20. 叶团 · 巧思：对角饱满四叶草墨团 + 灵光单星眼
  clover: {
    volumeBase: 'squircle',
    pose: { yaw: -0.4, pitch: 0.32, squash: 1 },
    buildBody: () =>
      traceStarSdf((x, y) => {
        const core = sdCircle(x, y, 0, 0, 44)
        const l1 = sdCircle(x, y, -31, -31, 47.5)
        const l2 = sdCircle(x, y, 31, -31, 47.5)
        const l3 = sdCircle(x, y, -31, 31, 47.5)
        const l4 = sdCircle(x, y, 31, 31, 47.5)
        return smin(core, smin(smin(l1, l2, 6), smin(l3, l4, 6), 6), 8)
      }),
    buildEyes: () => [
      plumpSparkleEye(19.5, 24, -1, -1),
      placeEye({ kind: 'pill', rx: 12.5, ry: 18.8, n: 2.8, x: 23, y: 0 }, 1),
    ],
  },
}

interface CachedMomoGeometry {
  bodyD: string
  eyes: string[]
}

const MOMO_GEOMETRY_CACHE = new Map<string, CachedMomoGeometry>()

function getMomoGeometry(id: string): CachedMomoGeometry {
  const key = MOMO_PRESETS[id] ? id : 'seahorse'
  const hit = MOMO_GEOMETRY_CACHE.get(key)
  if (hit) return hit

  const preset = MOMO_PRESETS[key]
  const projector = createBlobProjector()
  const projected = projector(bodyPoints(preset.volumeBase), preset.buildEyes(), preset.pose)
  const built: CachedMomoGeometry = {
    bodyD: smoothClosedPath(preset.buildBody()),
    eyes: projected.eyes.filter(Boolean),
  }
  MOMO_GEOMETRY_CACHE.set(key, built)
  return built
}

function isVeryLightHex(hex: string): boolean {
  const clean = hex.trim()
  if (!/^#[0-9a-fA-F]{6}$/.test(clean)) return false
  const r = parseInt(clean.slice(1, 3), 16) / 255
  const g = parseInt(clean.slice(3, 5), 16) / 255
  const b = parseInt(clean.slice(5, 7), 16) / 255
  const luminance = 0.2126 * r + 0.7152 * g + 0.0722 * b
  return luminance > 0.72
}

function MomoAvatarSvg({
  id,
  inkColor,
  halo,
}: {
  id: string
  inkColor: string
  halo?: boolean
}) {
  const { bodyD, eyes } = getMomoGeometry(id)
  const lightBody = isVeryLightHex(inkColor)
  const eyeFill = lightBody ? '#1e293b' : BLOB_EYE

  return (
    <svg
      viewBox="16 16 208 208"
      className="kv-bot-momo-svg h-full w-full overflow-visible"
      aria-hidden="true"
    >
      <g className="kv-bot-momo-rig">
        {halo && (
          <path
            d={bodyD}
            fill="none"
            stroke="var(--theme-surface)"
            strokeWidth="22"
            strokeLinejoin="round"
          />
        )}
        <path
          d={bodyD}
          fill={inkColor}
          stroke={lightBody ? 'rgba(15, 23, 42, 0.14)' : undefined}
          strokeWidth={lightBody ? 4 : undefined}
        />
        <g className="kv-bot-momo-eyes" fill={eyeFill}>
          {eyes.map((d, idx) => (
            <path key={idx} d={d} />
          ))}
        </g>
      </g>
    </svg>
  )
}

export function BotAvatar({
  avatar,
  color,
  size = 32,
  paused = false,
  cutout = false,
  halo = false,
  roundedFull = false,
  className = '',
}: {
  avatar: BotAvatarType
  color?: string
  size?: number
  paused?: boolean
  cutout?: boolean
  halo?: boolean
  roundedFull?: boolean
  className?: string
}) {
  const mascotId = avatar.kind === 'mascot' ? avatar.id : null
  const inkColor = resolveBotInkColor(color, mascotId)

  if (avatar.kind === 'mascot') {
    return (
      <span
        className={`kv-bot-avatar-momo inline-flex shrink-0 select-none items-center justify-center transition-[opacity,filter,transform] duration-[var(--kv-dur-normal)] ease-[var(--kv-ease-out)] ${
          paused ? 'opacity-55 grayscale' : ''
        } ${cutout ? 'kv-bot-avatar-cutout' : ''} ${className}`}
        style={{
          width: `${size}px`,
          height: `${size}px`,
        }}
      >
        <MomoAvatarSvg id={avatar.id} inkColor={inkColor} halo={halo} />
      </span>
    )
  }

  const radius = roundedFull ? 999 : Math.max(7, Math.round(size * 0.28))

  if (avatar.kind === 'emoji') {
    return (
      <span
        className={`kv-bot-avatar-tile inline-flex shrink-0 select-none items-center justify-center overflow-hidden transition-[background-color,opacity,filter] duration-[var(--kv-dur-normal)] ease-[var(--kv-ease-out)] ${
          paused ? 'opacity-55 grayscale' : ''
        } ${cutout ? 'kv-bot-avatar-cutout' : ''} ${className}`}
        style={{
          width: `${size}px`,
          height: `${size}px`,
          borderRadius: `${radius}px`,
          backgroundColor: `color-mix(in srgb, ${inkColor} 12%, var(--theme-surface))`,
          boxShadow: `inset 0 0 0 1px color-mix(in srgb, ${inkColor} 22%, var(--theme-surface-border))`,
        }}
      >
        <span style={{ fontSize: `${Math.round(size * 0.56)}px`, lineHeight: 1 }}>{avatar.emoji}</span>
      </span>
    )
  }

  return (
    <span
      className={`kv-bot-avatar-tile inline-flex shrink-0 select-none items-center justify-center overflow-hidden ring-1 ring-black/8 transition-[opacity,filter] duration-[var(--kv-dur-normal)] ease-[var(--kv-ease-out)] dark:ring-white/12 ${
        paused ? 'opacity-55 grayscale' : ''
      } ${cutout ? 'kv-bot-avatar-cutout' : ''} ${className}`}
      style={{
        width: `${size}px`,
        height: `${size}px`,
        borderRadius: `${radius}px`,
      }}
    >
      <img src={avatar.dataUrl} alt="" className="h-full w-full object-cover" />
    </span>
  )
}

export function BotAvatarEditor({
  avatar,
  color,
  size = 64,
  disabled,
  onChange,
}: {
  avatar: BotAvatarType
  color: string
  size?: number
  disabled?: boolean
  onChange: (avatar: BotAvatarType, color: string) => void
}) {
  const [open, setOpen] = useState(false)
  const [tab, setTab] = useState<'mascot' | 'emoji'>(avatar.kind === 'emoji' ? 'emoji' : 'mascot')
  const [hoveredLabel, setHoveredLabel] = useState<string | null>(null)
  const [popoverPos, setPopoverPos] = useState<{ left: number; top: number }>({ left: 16, top: 80 })
  const wrapRef = useRef<HTMLDivElement>(null)
  const triggerRef = useRef<HTMLButtonElement>(null)
  const popoverRef = useRef<HTMLDivElement>(null)
  const fileRef = useRef<HTMLInputElement>(null)
  const colorInputRef = useRef<HTMLInputElement>(null)

  const resolvedColor = resolveBotInkColor(color, avatar.kind === 'mascot' ? avatar.id : null)

  useLayoutEffect(() => {
    if (!open || !triggerRef.current) return
    const updatePos = () => {
      const btn = triggerRef.current
      const pop = popoverRef.current
      if (!btn) return
      const rect = btn.getBoundingClientRect()
      const popW = pop?.offsetWidth || 292
      const popH = pop?.offsetHeight || 324
      const hostDialog = btn.closest('dialog[open]')
      if (hostDialog) {
        const dRect = hostDialog.getBoundingClientRect()
        const relRight = rect.right - dRect.left + 10
        const relLeft = rect.left - dRect.left
        const fitsBelow = rect.bottom - dRect.top + 8 + popH <= dRect.height - 10
        if (fitsBelow) {
          const left = Math.max(12, Math.min(relLeft, dRect.width - popW - 12))
          const top = Math.max(10, rect.bottom - dRect.top + 8)
          setPopoverPos({ left, top })
        } else {
          const left =
            relRight + popW <= dRect.width - 12
              ? relRight
              : Math.max(12, Math.min(relLeft, dRect.width - popW - 12))
          const top = Math.max(10, Math.min(rect.top - dRect.top - 6, dRect.height - popH - 10))
          setPopoverPos({ left, top })
        }
      } else {
        const left = Math.max(12, Math.min(rect.left, window.innerWidth - popW - 12))
        const top = Math.max(12, Math.min(rect.bottom + 8, window.innerHeight - popH - 12))
        setPopoverPos({ left, top })
      }
    }
    updatePos()
    window.addEventListener('resize', updatePos)
    return () => window.removeEventListener('resize', updatePos)
  }, [open, tab])

  useEffect(() => {
    if (!open) return
    const onDown = (e: PointerEvent) => {
      const target = e.target as Node
      if (!wrapRef.current?.contains(target) && !popoverRef.current?.contains(target)) {
        setOpen(false)
      }
    }
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault()
        e.stopPropagation()
        setOpen(false)
      }
    }
    document.addEventListener('pointerdown', onDown)
    document.addEventListener('keydown', onKey, true)
    return () => {
      document.removeEventListener('pointerdown', onDown)
      document.removeEventListener('keydown', onKey, true)
    }
  }, [open])

  const handleUpload = (e: ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0]
    e.target.value = ''
    if (!file) return
    readAvatarImageFile(file, (dataUrl) => {
      onChange({ kind: 'image', dataUrl }, color)
      setOpen(false)
    })
  }

  const portalHost = triggerRef.current?.closest('dialog[open]') ?? document.body
  const isInsideDialog = Boolean(triggerRef.current?.closest('dialog[open]'))
  const currentMascotLabel =
    hoveredLabel
    ?? (avatar.kind === 'mascot'
      ? BOT_MASCOTS.find((m) => m.id === avatar.id)?.label
      : avatar.kind === 'emoji'
        ? `Emoji ${avatar.emoji}`
        : '自定义图片')

  return (
    <div ref={wrapRef} className="relative shrink-0">
      <button
        ref={triggerRef}
        type="button"
        disabled={disabled}
        onClick={() => {
          setOpen((v) => {
            const next = !v
            if (next) {
              setTab(avatar.kind === 'emoji' ? 'emoji' : 'mascot')
              setHoveredLabel(null)
            }
            return next
          })
        }}
        aria-label="编辑 Bot 头像"
        aria-expanded={open}
        className={`group relative inline-flex items-center justify-center rounded-[18px] transition-transform duration-[var(--kv-dur-fast)] ease-[var(--kv-ease-spring)] hover:scale-[1.04] active:scale-[0.97] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent)] ${
          avatar.kind === 'mascot' ? '' : 'shadow-[0_0_0_3px_var(--theme-surface)]'
        }`}
      >
        <BotAvatar avatar={avatar} color={color} size={size} />
        <span className="absolute -bottom-0.5 -right-0.5 flex h-6 w-6 items-center justify-center rounded-full border border-[var(--theme-surface-border)] bg-[var(--theme-surface)] text-[var(--text-muted)] shadow-xs transition-all duration-[var(--kv-dur-fast)] ease-[var(--kv-ease-spring)] group-hover:scale-110 group-hover:text-[var(--text)]">
          <Pencil size={11.5} strokeWidth={2} />
        </span>
      </button>

      {open &&
        createPortal(
          <div
            ref={popoverRef}
            style={{
              position: isInsideDialog ? 'absolute' : 'fixed',
              left: `${popoverPos.left}px`,
              top: `${popoverPos.top}px`,
            }}
            className="kv-bot-popover-in z-[220] w-[292px] rounded-2xl border border-[var(--theme-surface-border)] bg-[var(--theme-surface)] p-3 shadow-xl"
          >
            <div className="mb-2 flex items-center justify-between gap-2">
              <div
                className="kv-bot-segment"
                role="tablist"
                aria-label="头像类型"
                style={{
                  ['--seg-count' as string]: 2,
                  ['--seg-index' as string]: tab === 'mascot' ? 0 : 1,
                }}
              >
                <span className="kv-bot-segment-thumb" aria-hidden="true" />
                <button
                  type="button"
                  role="tab"
                  aria-selected={tab === 'mascot'}
                  onClick={() => setTab('mascot')}
                  className="kv-bot-segment-btn px-2.5"
                >
                  墨团形象
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={tab === 'emoji'}
                  onClick={() => setTab('emoji')}
                  className="kv-bot-segment-btn px-2.5"
                >
                  Emoji
                </button>
              </div>
              <span className="truncate text-[11px] text-[var(--text-muted)]">
                {currentMascotLabel}
              </span>
            </div>

            {tab === 'mascot' ? (
              <div
                className="grid grid-cols-5 gap-1.5"
                onMouseLeave={() => setHoveredLabel(null)}
              >
                {BOT_MASCOTS.map((m) => {
                  const selected = avatar.kind === 'mascot' && avatar.id === m.id
                  return (
                    <button
                      key={m.id}
                      type="button"
                      title={m.label}
                      onMouseEnter={() => setHoveredLabel(m.label)}
                      onFocus={() => setHoveredLabel(m.label)}
                      onClick={() => onChange({ kind: 'mascot', id: m.id }, m.defaultColor)}
                      className={`group flex h-[43px] items-center justify-center rounded-xl p-1 transition-all duration-[var(--kv-dur-fast)] ease-[var(--kv-ease-spring)] hover:scale-105 ${
                        selected
                          ? 'bg-[var(--theme-surface-active)] ring-2 ring-[var(--accent)]'
                          : 'hover:bg-[var(--bg-hover)]'
                      }`}
                    >
                      <BotAvatar avatar={{ kind: 'mascot', id: m.id }} color={m.defaultColor} size={35} />
                    </button>
                  )
                })}
              </div>
            ) : (
              <div className="grid grid-cols-6 gap-1.5">
                {BOT_EMOJIS.map((emoji) => {
                  const selected = avatar.kind === 'emoji' && avatar.emoji === emoji
                  return (
                    <button
                      key={emoji}
                      type="button"
                      onClick={() => onChange({ kind: 'emoji', emoji }, resolvedColor)}
                      className={`flex h-[43px] items-center justify-center rounded-xl text-[18px] transition-all duration-[var(--kv-dur-fast)] ease-[var(--kv-ease-spring)] hover:scale-110 ${
                        selected
                          ? 'bg-[var(--theme-surface-active)] ring-2 ring-[var(--accent)]'
                          : 'hover:bg-[var(--bg-hover)]'
                      }`}
                    >
                      {emoji}
                    </button>
                  )
                })}
              </div>
            )}

            <p className="mb-1 mt-2.5 text-[11px] font-medium text-[var(--text-muted)]">专属墨色</p>
            <div className="flex items-center justify-between">
              {BOT_COLORS.map((c) => {
                const isSelected = resolvedColor.toLowerCase() === c.toLowerCase()
                return (
                  <button
                    key={c}
                    type="button"
                    aria-label={`颜色 ${c}`}
                    onClick={() => onChange(avatar, c)}
                    className={`h-[18px] w-[18px] rounded-full border border-black/10 transition-transform duration-[var(--kv-dur-fast)] ease-[var(--kv-ease-spring)] hover:scale-115 dark:border-white/15 ${
                      isSelected ? 'scale-110 ring-2 ring-[var(--accent)] ring-offset-1 ring-offset-[var(--theme-surface)]' : ''
                    }`}
                    style={{ backgroundColor: c }}
                  />
                )
              })}
              <button
                type="button"
                title="自定义墨色"
                aria-label="自定义墨色"
                onClick={() => colorInputRef.current?.click()}
                className="flex h-[18px] w-[18px] items-center justify-center rounded-full border border-dashed border-[var(--theme-surface-border)] text-[var(--text-muted)] transition-colors hover:border-[var(--text-muted)] hover:text-[var(--text)]"
              >
                <Palette size={10.5} />
              </button>
              <input
                ref={colorInputRef}
                type="color"
                value={resolvedColor.startsWith('#') && resolvedColor.length === 7 ? resolvedColor : '#1d6bf0'}
                onChange={(e) => onChange(avatar, e.target.value)}
                className="sr-only"
                tabIndex={-1}
              />
            </div>

            <div className="mt-2.5 border-t border-[var(--theme-surface-border)] pt-2">
              <input
                ref={fileRef}
                type="file"
                accept="image/png,image/jpeg,image/webp,image/gif"
                className="hidden"
                onChange={handleUpload}
              />
              <Button size="sm" fullWidth onClick={() => fileRef.current?.click()}>
                <Upload size={13} />
                <span>上传图片（或拖入弹窗）</span>
              </Button>
            </div>
          </div>,
          portalHost,
        )}
    </div>
  )
}
