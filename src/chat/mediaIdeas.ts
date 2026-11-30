import type { MediaKind } from '../api/mediaStation'
import type { IdeaArtName } from './MediaIdeaArt'

export type Idea = { art: IdeaArtName; ratio: string; title: readonly [string, string]; prompt: readonly [string, string] }

/** Starter prompts per media kind, each with its own curated cover image and fitting aspect ratio. */
export const IDEAS: Record<MediaKind, readonly Idea[]> = {
  image: [
    { art: 'vase', ratio: '1:1', title: ['产品摄影', 'Product photo'], prompt: ['晨光中的玻璃花瓶，简洁背景，柔和阴影，产品摄影。', 'A glass vase in morning light, minimal background, soft shadows, product photography.'] },
    { art: 'coast', ratio: '16:9', title: ['电影感场景', 'Cinematic scene'], prompt: ['夕阳下的海岸，暖金色光线，宽阔构图，电影质感。', 'A coastline at sunset, warm golden light, wide composition, cinematic atmosphere.'] },
    { art: 'poster', ratio: '3:4', title: ['插画海报', 'Illustrated poster'], prompt: ['以森林与月亮为主题的插画海报，深蓝与银白配色，留出标题空间。', 'An illustrated forest and moon poster in midnight blue and silver, with room for a title.'] },
    { art: 'coffee', ratio: '1:1', title: ['美食摄影', 'Food photo'], prompt: ['俯拍木桌上的拿铁，心形拉花，晨光斜照，温暖色调。', 'A top-down latte with heart latte art on a wooden table, slanted morning light, warm tones.'] },
    { art: 'arches', ratio: '4:3', title: ['建筑光影', 'Architecture'], prompt: ['极简混凝土拱廊，强烈的光影，一个人走过，建筑摄影。', 'A minimal concrete arcade with strong light and shadow, a lone figure walking through, architectural photography.'] },
    { art: 'interior', ratio: '4:3', title: ['室内设计', 'Interior'], prompt: ['北欧风客厅，浅色沙发，落地灯，绿植，自然光，室内效果图。', 'A Scandinavian living room with a light sofa, floor lamp and plants in natural light, interior render.'] },
    { art: 'cat', ratio: '1:1', title: ['宠物写真', 'Pet portrait'], prompt: ['一只蜷在毛毯上睡觉的橘猫，午后阳光，柔焦。', 'An orange cat curled up asleep on a blanket in afternoon sun, soft focus.'] },
  ],
  video: [
    { art: 'skyline', ratio: '16:9', title: ['航拍推进', 'Aerial push-in'], prompt: ['黄昏的城市天际线，无人机缓慢向前推进，灯光逐渐亮起。', 'A city skyline at dusk, a drone slowly pushes forward as the lights come on.'] },
    { art: 'turntable', ratio: '1:1', title: ['产品旋转', 'Product turntable'], prompt: ['白色背景上的运动鞋缓慢 360 度旋转，柔和棚拍光。', 'A sneaker slowly rotates 360 degrees on a white background in soft studio light.'] },
    { art: 'waves', ratio: '16:9', title: ['海浪慢镜', 'Slow-mo wave'], prompt: ['巨浪卷起的慢动作，阳光穿透浪尖，水花飞溅。', 'A huge wave curling in slow motion, sunlight through the crest, spray flying.'] },
    { art: 'road', ratio: '16:9', title: ['公路追车', 'Road chase'], prompt: ['跑车在沙漠公路上疾驰，低机位跟拍，黄昏逆光。', 'A sports car speeds down a desert highway, low tracking shot, backlit at dusk.'] },
    { art: 'pour', ratio: '9:16', title: ['液体慢镜', 'Pour shot'], prompt: ['冰饮倒入玻璃杯的慢镜头，冰块翻滚，气泡上升。', 'Slow motion of a cold drink poured into a glass, ice tumbling, bubbles rising.'] },
    { art: 'walk', ratio: '9:16', title: ['人物跟拍', 'Tracking shot'], prompt: ['女孩走在秋天的林荫道上，侧面跟拍，落叶飘下。', 'A girl walks along an autumn avenue, side tracking shot, leaves falling.'] },
    { art: 'rainwin', ratio: '16:9', title: ['雨窗氛围', 'Rainy window'], prompt: ['雨滴顺着窗玻璃滑落，窗外城市灯光虚化，浅景深。', 'Raindrops run down a window, city lights blurred outside, shallow depth of field.'] },
  ],
}
export const IDEAS_PER_PAGE = 6

/** One prompt modifier; the inserted term follows the interface language. */
export type FacetTerm = readonly [string, string]
export type Facet = { label: readonly [string, string]; terms: readonly FacetTerm[] }

/** Modifiers layered onto a scene. Toggling one adds or removes exactly that term in the prompt. */
export const FACETS: Record<MediaKind, readonly Facet[]> = {
  image: [
    { label: ['风格', 'Style'], terms: [['写实摄影', 'photorealistic'], ['电影感', 'cinematic'], ['胶片', 'film grain'], ['插画', 'illustration'], ['水彩', 'watercolor'], ['3D 渲染', '3D render'], ['极简', 'minimalist']] },
    { label: ['光线', 'Light'], terms: [['晨光', 'morning light'], ['黄昏逆光', 'golden-hour backlight'], ['柔光棚拍', 'soft studio light'], ['霓虹', 'neon glow'], ['阴天漫射', 'overcast light']] },
    { label: ['构图', 'Framing'], terms: [['特写', 'close-up'], ['俯拍', 'top-down'], ['广角', 'wide angle'], ['对称构图', 'symmetrical'], ['大面积留白', 'negative space']] },
  ],
  video: [
    { label: ['镜头', 'Camera'], terms: [['缓慢推进', 'slow push-in'], ['侧面跟拍', 'side tracking shot'], ['环绕', 'orbit shot'], ['航拍', 'aerial'], ['手持', 'handheld']] },
    { label: ['节奏', 'Pace'], terms: [['慢动作', 'slow motion'], ['延时', 'time-lapse'], ['一镜到底', 'single take']] },
    { label: ['风格', 'Style'], terms: [['电影感', 'cinematic'], ['纪录片', 'documentary'], ['手绘动画', 'hand-drawn animation'], ['胶片', 'film grain']] },
  ],
}
