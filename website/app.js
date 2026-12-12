/* ==========================================================================
   Kivio Official Website — Interactive Stage & Editorial Controls
   ========================================================================== */
(function () {
  'use strict';

  var root = document.documentElement;

  function getLang() {
    return root.dataset.lang === 'en' ? 'en' : 'zh';
  }

  function getTheme() {
    return root.dataset.theme === 'dark' ? 'dark' : 'light';
  }

  /* ---------- 1. Live Desk Scene Data ---------- */
  var DESK_SCENES = {
    code: {
      title: 'kivio · worktree/dpop-ticket',
      host: { zh: 'MacStudio · 本机宿主', en: 'MacStudio · Local Host' },
      footLeft: { zh: 'Kivio Rust 内核 · 3.25 ms 调度就绪', en: 'Kivio Rust Core · 3.25 ms dispatch' },
      footRight: { zh: '● 审阅通过，可合入主干 (⌘⏎)', en: '● Ready to merge (⌘⏎)' }
    },
    bot: {
      title: 'kivio · bots/release-warden',
      host: { zh: '纯出站网关 · 13 渠道在线', en: 'Outbound Bridge · 13 Channels' },
      footLeft: { zh: '家目录隔离 · SOUL.md + MEMORY.md', en: 'Home isolated · SOUL.md + MEMORY.md' },
      footRight: { zh: '● 飞书审批已回执 · 事项已结单', en: '● Approved via IM · Item closed' }
    },
    link: {
      title: 'kivio · peer-handoff/dpop-ticket',
      host: { zh: 'Kivio Link · ES256 DPoP 已绑定', en: 'Kivio Link · ES256 DPoP Bound' },
      footLeft: { zh: 'ShellStream 断线追平 · 0 事件丢失', en: 'ShellStream catch-up · 0 missed events' },
      footRight: { zh: '● 脏工作区已迁移至新设备', en: '● Dirty worktree migrated cleanly' }
    }
  };

  var activeScene = 'code';

  function renderDeskMeta() {
    var lang = getLang();
    var meta = DESK_SCENES[activeScene] || DESK_SCENES.code;
    var winTitle = document.getElementById('deskWindowTitle');
    var hostBadge = document.getElementById('deskHostBadge');
    var footLeft = document.getElementById('deskFootLeft');
    var footRight = document.getElementById('deskFootRight');
    if (winTitle) winTitle.textContent = meta.title;
    if (hostBadge) hostBadge.textContent = meta.host[lang];
    if (footLeft) footLeft.textContent = meta.footLeft[lang];
    if (footRight) footRight.textContent = meta.footRight[lang];
  }

  function setDeskScene(sceneKey) {
    if (!DESK_SCENES[sceneKey]) return;
    activeScene = sceneKey;

    document.querySelectorAll('[data-scene-target]').forEach(function (btn) {
      var selected = btn.getAttribute('data-scene-target') === sceneKey;
      btn.setAttribute('aria-selected', selected ? 'true' : 'false');
    });

    document.querySelectorAll('[data-scene]').forEach(function (panel) {
      panel.classList.toggle('is-active', panel.getAttribute('data-scene') === sceneKey);
    });

    document.querySelectorAll('[data-rail-for]').forEach(function (item) {
      item.classList.toggle('is-active', item.getAttribute('data-rail-for') === sceneKey);
    });

    renderDeskMeta();
  }

  /* ---------- 2. Act IV Topology Route Data ---------- */
  var TOPO_ROUTES = {
    relay: {
      leftKicker: { zh: 'CLIENT · 随身设备', en: 'CLIENT · SECOND DEVICE' },
      leftTitle: { zh: '另一台电脑 / 随身设备', en: 'Second Machine or Mobile' },
      leftSub: {
        zh: '在客户端内登录同一账号 · 本机生成不可导出 ES256 设备密钥',
        en: 'Sign in inside Kivio · device-bound non-extractable ES256 key'
      },
      wire1: 'RFC 9449 DPoP',
      midKicker: { zh: 'OFFICIAL RELAY · KIVIO LINK', en: 'OFFICIAL RELAY · KIVIO LINK' },
      midTitle: { zh: 'Kivio Link 官方加密中继', en: 'Kivio Link Official Relay' },
      midSub: {
        zh: '仅核验 Ed25519 宿主身份并透传多路复用字节流 · 零会话明文',
        en: 'Verifies Ed25519 host identity & multiplexes bytes · zero chat storage'
      },
      wire2: 'Outbound WSS',
      rightKicker: { zh: 'HOST · 你的主力机', en: 'HOST · WORKSTATION' },
      rightTitle: { zh: '主力机 Kivio / kivio up', en: 'Workstation Kivio / kivio up' },
      rightSub: {
        zh: '无需公网 IP · 独立持有任务时钟 + 三层 ShellStream 断线追平',
        en: 'Zero public IP · host-owned run clock + 3-tier ShellStream catch-up'
      },
      explain: {
        zh: '无需打开任何网页后台、也无需配置端口映射或 VPN：在两台设备的 Kivio 内登录同一 Google / GitHub 账号，即可自动完成零信任配对直连。',
        en: 'No web console, port forwarding, or VPN: sign in with Google or GitHub inside Kivio on both devices and they pair automatically.'
      }
    },
    lan: {
      leftKicker: { zh: 'CLIENT · 同一局域网设备', en: 'CLIENT · SAME WI-FI' },
      leftTitle: { zh: '笔记本 / iPad / 手机端', en: 'Laptop, Tablet, or Phone' },
      leftSub: {
        zh: '后台静默探测 candidate_urls · 达标后无缝切流不断连',
        en: 'Probes LAN candidate_urls in background · zero-drop switchover'
      },
      wire1: '~2 ms Direct LAN',
      midKicker: { zh: 'BYPASSED · 绕过云中继', en: 'BYPASSED · ZERO CLOUD HOP' },
      midTitle: { zh: '内网直连通道已接管', en: 'Direct Local Socket Active' },
      midSub: {
        zh: '大体积 Git Diff 与终端流直接在本地路由器内跑满带宽',
        en: 'Large diffs and PTY streams run at full local Wi-Fi bandwidth'
      },
      wire2: 'DPoP Session',
      rightKicker: { zh: 'HOST · 同一网络主力机', en: 'HOST · LOCAL MACHINE' },
      rightTitle: { zh: 'kivio up --lan --link', en: 'kivio up --lan --link' },
      rightSub: {
        zh: '保持同一会话序列号与鉴权上下文，网络波动自动回退中继',
        en: 'Preserves exact sequence cursor; falls back to relay if Wi-Fi drops'
      },
      explain: {
        zh: '回到办公室或家中 Wi-Fi 后，客户端自动探测内网可达地址并静默升级为 ~2 ms 局域网直连，正在流式输出的回复一字不丢。',
        en: 'Step onto the same Wi-Fi and Kivio silently promotes the session to a ~2 ms direct LAN socket without dropping active streams.'
      }
    },
    handoff: {
      leftKicker: { zh: 'SOURCE HOST · 办公室电脑', en: 'SOURCE HOST · OFFICE MAC' },
      leftTitle: { zh: '源工作区（自动只读归档）', en: 'Source Worktree (Read-Only Lock)' },
      leftSub: {
        zh: '打包 HEAD bundle + 暂存区 diff + 未追踪脏文件快照',
        en: 'Packs Git bundle + staged index + untracked dirty files'
      },
      wire1: 'HandoffGit Bundle',
      midKicker: { zh: 'PEER LINK · 30 天持久互信', en: 'PEER LINK · 30-DAY TRUST' },
      midTitle: { zh: '跨机线程聚合与迁移通道', en: 'PeerThreadRelay + Path Safety' },
      midSub: {
        zh: '严格拦截 ../ 越界、符号链接逃逸与超大二进制意外打包',
        en: ' Rejects ../ traversal, symlink escapes, and oversized binary blobs'
      },
      wire2: 'Atomic Restore',
      rightKicker: { zh: 'TARGET HOST · 家里主力机', en: 'TARGET HOST · HOME DESK' },
      rightTitle: { zh: '新隔离 Git Worktree 落盘', en: 'Fresh Isolated Git Worktree' },
      rightSub: {
        zh: '完整继承对话上下文与脏代码现场，本地编译器立即接手',
        en: 'Restores full conversation + dirty code ready for local compilation'
      },
      explain: {
        zh: '不只是远程看屏幕：当你换到另一台有算力的电脑前，连同没写完、没提交的脏代码与上下文一键搬过去继续本地编译。',
        en: 'More than remote viewing: move an in-flight thread—including uncommitted dirty edits—onto another machine to compile locally.'
      }
    }
  };

  var activeRoute = 'relay';

  function renderTopo() {
    var lang = getLang();
    var data = TOPO_ROUTES[activeRoute] || TOPO_ROUTES.relay;
    var map = {
      topoLeftKicker: data.leftKicker[lang],
      topoLeftTitle: data.leftTitle[lang],
      topoLeftSub: data.leftSub[lang],
      topoWire1: data.wire1,
      topoMidKicker: data.midKicker[lang],
      topoMidTitle: data.midTitle[lang],
      topoMidSub: data.midSub[lang],
      topoWire2: data.wire2,
      topoRightKicker: data.rightKicker[lang],
      topoRightTitle: data.rightTitle[lang],
      topoRightSub: data.rightSub[lang],
      topoExplain: data.explain[lang]
    };
    Object.keys(map).forEach(function (id) {
      var el = document.getElementById(id);
      if (el) el.textContent = map[id];
    });
  }

  function setRouteMode(mode) {
    if (!TOPO_ROUTES[mode]) return;
    activeRoute = mode;
    document.querySelectorAll('[data-route-mode]').forEach(function (btn) {
      btn.setAttribute('aria-selected', btn.getAttribute('data-route-mode') === mode ? 'true' : 'false');
    });
    renderTopo();
  }

  /* ---------- 3. Theme & Language Controls ---------- */
  function updateThemeLabels() {
    var dark = getTheme() === 'dark';
    var zhEl = document.getElementById('themeLabelZh');
    var enEl = document.getElementById('themeLabelEn');
    if (zhEl) zhEl.textContent = dark ? '纸白' : '夜读';
    if (enEl) enEl.textContent = dark ? 'Light' : 'Dark';
  }

  function updateDownloadPrimaryLabel() {
    var btn = document.getElementById('primaryDownloadBtn');
    if (!btn) return;
    var os = root.dataset.os || 'mac';
    var zhSpan = document.getElementById('primaryDownloadLabel');
    var enSpan = document.getElementById('primaryDownloadLabelEn');
    var zhText = btn.getAttribute('data-zh-' + os) || btn.getAttribute('data-zh-mac');
    var enText = btn.getAttribute('data-en-' + os) || btn.getAttribute('data-en-mac');
    if (zhSpan && zhText) zhSpan.textContent = zhText;
    if (enSpan && enText) enSpan.textContent = enText;
  }

  function applyLang(lang) {
    var normalized = lang === 'en' ? 'en' : 'zh';
    root.dataset.lang = normalized;
    root.lang = normalized === 'zh' ? 'zh-CN' : 'en';
    try {
      localStorage.setItem('kivio-lang', normalized);
    } catch (_) {}

    document.title = normalized === 'zh'
      ? 'Kivio — 安静的编程智能体与跨设备协同工作台'
      : 'Kivio — A Quiet Native Desk for Coding Agents & Resident Bots';

    renderDeskMeta();
    renderTopo();
    updateDownloadPrimaryLabel();
  }

  function toggleTheme() {
    var next = getTheme() === 'dark' ? 'light' : 'dark';
    root.dataset.theme = next;
    try {
      localStorage.setItem('kivio-site-theme', next);
    } catch (_) {}
    updateThemeLabels();
  }

  /* ---------- 4. Wire Tab Groups & Keyboard Navigation ---------- */
  function wireTabGroup(btnSelector, attrName, onSelect) {
    var buttons = Array.prototype.slice.call(document.querySelectorAll(btnSelector));
    buttons.forEach(function (btn, idx) {
      btn.addEventListener('click', function () {
        onSelect(btn.getAttribute(attrName));
      });
      btn.addEventListener('keydown', function (ev) {
        if (ev.key !== 'ArrowRight' && ev.key !== 'ArrowLeft' && ev.key !== 'ArrowDown' && ev.key !== 'ArrowUp') {
          return;
        }
        ev.preventDefault();
        var step = (ev.key === 'ArrowRight' || ev.key === 'ArrowDown') ? 1 : -1;
        var nextBtn = buttons[(idx + step + buttons.length) % buttons.length];
        if (nextBtn) {
          nextBtn.focus();
          onSelect(nextBtn.getAttribute(attrName));
        }
      });
    });
  }

  wireTabGroup('[data-scene-target]', 'data-scene-target', setDeskScene);

  document.querySelectorAll('[data-rail-for]').forEach(function (item) {
    item.addEventListener('click', function () {
      setDeskScene(item.getAttribute('data-rail-for'));
    });
  });

  wireTabGroup('[data-orch-target]', 'data-orch-target', function (key) {
    document.querySelectorAll('[data-orch-target]').forEach(function (b) {
      b.setAttribute('aria-selected', b.getAttribute('data-orch-target') === key ? 'true' : 'false');
    });
    document.querySelectorAll('[data-orch-panel]').forEach(function (p) {
      p.classList.toggle('is-active', p.getAttribute('data-orch-panel') === key);
    });
  });

  wireTabGroup('[data-bot-file]', 'data-bot-file', function (key) {
    document.querySelectorAll('[data-bot-file]').forEach(function (b) {
      b.setAttribute('aria-selected', b.getAttribute('data-bot-file') === key ? 'true' : 'false');
    });
    document.querySelectorAll('[data-bot-panel]').forEach(function (p) {
      p.classList.toggle('is-active', p.getAttribute('data-bot-panel') === key);
    });
  });

  wireTabGroup('[data-route-mode]', 'data-route-mode', setRouteMode);

  var themeBtn = document.getElementById('themeToggle');
  if (themeBtn) themeBtn.addEventListener('click', toggleTheme);

  var langBtn = document.getElementById('langToggle');
  if (langBtn) {
    langBtn.addEventListener('click', function () {
      applyLang(getLang() === 'zh' ? 'en' : 'zh');
    });
  }

  /* ---------- 5. Copy-to-Clipboard Chips ---------- */
  document.querySelectorAll('[data-copy]').forEach(function (btn) {
    btn.addEventListener('click', function () {
      var text = btn.getAttribute('data-copy');
      if (!text || !navigator.clipboard) return;
      navigator.clipboard.writeText(text).then(function () {
        var zh = btn.querySelector('[data-zh]');
        var en = btn.querySelector('[data-en]');
        var prevZh = zh ? zh.textContent : '';
        var prevEn = en ? en.textContent : '';
        if (zh) zh.textContent = '已复制';
        if (en) en.textContent = 'Copied';
        setTimeout(function () {
          if (zh) zh.textContent = prevZh;
          if (en) en.textContent = prevEn;
        }, 1600);
      }).catch(function () {});
    });
  });

  /* ---------- 6. OS-Aware Download Links via GitHub Releases ---------- */
  function resolveLatestReleaseAssets() {
    fetch('https://api.github.com/repos/kivio-app/kivio/releases/latest', {
      headers: { Accept: 'application/vnd.github+json' }
    })
      .then(function (res) { return res.ok ? res.json() : null; })
      .then(function (release) {
        if (!release || !Array.isArray(release.assets)) return;
        var dmgUrl = null;
        var exeUrl = null;
        release.assets.forEach(function (asset) {
          var name = (asset.name || '').toLowerCase();
          var url = asset.browser_download_url;
          if (!url) return;
          if (!dmgUrl && name.slice(-4) === '.dmg') dmgUrl = url;
          if (!exeUrl && (name.slice(-4) === '.exe' || name.slice(-4) === '.msi')) exeUrl = url;
        });

        var macCard = document.getElementById('cardMacDownload');
        var winCard = document.getElementById('cardWinDownload');
        var primary = document.getElementById('primaryDownloadBtn');
        if (macCard && dmgUrl) macCard.href = dmgUrl;
        if (winCard && exeUrl) winCard.href = exeUrl;
        if (primary) {
          var os = root.dataset.os || 'mac';
          if (os === 'mac' && dmgUrl) primary.href = dmgUrl;
          else if (os === 'win' && exeUrl) primary.href = exeUrl;
          else if (release.html_url) primary.href = release.html_url;
        }
      })
      .catch(function () {});
  }

  /* ---------- 7. QQ Community Modal ---------- */
  var qqModal = document.getElementById('qqModal');
  var openQqBtn = document.getElementById('openQqModal');
  var closeQqBtn = document.getElementById('closeQqModal');

  function setModalOpen(open) {
    if (!qqModal) return;
    qqModal.classList.toggle('is-open', open);
  }

  if (openQqBtn) openQqBtn.addEventListener('click', function () { setModalOpen(true); });
  if (closeQqBtn) closeQqBtn.addEventListener('click', function () { setModalOpen(false); });
  if (qqModal) {
    qqModal.addEventListener('click', function (ev) {
      if (ev.target === qqModal) setModalOpen(false);
    });
  }
  document.addEventListener('keydown', function (ev) {
    if (ev.key === 'Escape' && qqModal && qqModal.classList.contains('is-open')) {
      setModalOpen(false);
    }
  });

  /* ---------- Initial Paint Sync ---------- */
  updateThemeLabels();
  updateDownloadPrimaryLabel();
  renderDeskMeta();
  renderTopo();
  if (getLang() === 'en') {
    document.title = 'Kivio — A Quiet Native Desk for Coding Agents & Resident Bots';
  }
  resolveLatestReleaseAssets();
})();
