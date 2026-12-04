import { notifyError } from '../../components/appNoticeStore'

export function readAvatarImageFile(
  file: File,
  onLoaded: (dataUrl: string) => void,
) {
  if (!file.type.startsWith('image/')) {
    notifyError('请拖入或选择 PNG / JPG / WebP / GIF 图片')
    return
  }
  if (file.size > 2 * 1024 * 1024) {
    notifyError('头像图片大小不能超过 2 MB')
    return
  }
  const reader = new FileReader()
  reader.onload = () => {
    if (typeof reader.result === 'string') {
      onLoaded(reader.result)
    }
  }
  reader.readAsDataURL(file)
}
