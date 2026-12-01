(function () {
  var ua = navigator.userAgent
  if (/Windows/i.test(ua)) document.documentElement.classList.add('windows')
  else if (/Mac|iPhone|iPad|iPod/i.test(ua)) document.documentElement.classList.add('macos')

  // 记录最近一次输入来源，供焦点环判断（见 shared-surfaces.css）。WebKit 对脚本聚焦
  // （确认框默认按钮、菜单关闭后还焦点）也会命中 :focus-visible，单靠伪类挡不住鼠标操作后的焦点环。
  // 只有键盘焦点导航键才进入 keyboard 模式；普通打字、回车、Esc 或输入框内移动光标不触发全局焦点环。
  var root = document.documentElement
  var NON_TEXT_INPUTS = {
    button: true,
    checkbox: true,
    color: true,
    file: true,
    hidden: true,
    image: true,
    radio: true,
    range: true,
    reset: true,
    submit: true,
  }
  var NAV_KEYS = {
    ArrowUp: true,
    ArrowDown: true,
    ArrowLeft: true,
    ArrowRight: true,
    Home: true,
    End: true,
    PageUp: true,
    PageDown: true,
  }
  function isTextEditable(el) {
    if (!el || el.nodeType !== 1) return false
    if (el.isContentEditable) return true
    var tag = el.tagName
    if (tag === 'TEXTAREA') return true
    if (tag === 'INPUT') {
      var type = (el.type || 'text').toLowerCase()
      return !NON_TEXT_INPUTS[type]
    }
    return false
  }
  root.dataset.focusSource = 'pointer'
  document.addEventListener('pointerdown', function () {
    root.dataset.focusSource = 'pointer'
  }, true)
  document.addEventListener('keydown', function (e) {
    if (e.metaKey || e.ctrlKey || e.altKey) return
    if (e.key === 'Tab') {
      root.dataset.focusSource = 'keyboard'
      return
    }
    if (NAV_KEYS[e.key] && !isTextEditable(e.target)) {
      root.dataset.focusSource = 'keyboard'
    }
  }, true)
})()
