// Searcher 界面逻辑。运行在 Tauri 中时调用 Rust 命令；直接用浏览器打开时使用 mock.js 的模拟后端。
'use strict';

(() => {
  const ROW_H = 28;
  const OVERSCAN = 8;
  const DEBOUNCE_MS = 150;
  const REFRESH_MAX_MS = 3000;
  const SORT_THROTTLE_MS = 300;
  const MAX_WARNINGS_KEPT = 500;
  const MAX_HISTORY = 30;
  const HISTORY_SETTLE_MS = 1500;
  /** 搜索框里的筛选写法（与 Rust 侧 syntax.rs 一致），这些不参与高亮。 */
  const FILTER_TOKEN = /^-?(type|kind|ext|size|modified|mtime|in|re|regex|path):/i;

  const tauri = window.__TAURI__;
  const backend = tauri
    ? { invoke: tauri.core.invoke, Channel: tauri.core.Channel, listen: tauri.event.listen }
    : window.SearcherMock;

  const $ = (id) => document.getElementById(id);
  const el = {
    app: document.querySelector('.app'),
    query: $('query'),
    caseBtn: $('case-btn'),
    regexBtn: $('regex-btn'),
    chips: $('scope-chips'),
    addFolder: $('add-folder'),
    presetHome: $('preset-home'),
    presetAll: $('preset-all'),
    favoritesBtn: $('favorites-btn'),
    historyBtn: $('history-btn'),
    filterBtn: $('filter-btn'),
    filterCount: $('filter-count'),
    exportBtn: $('export-btn'),
    settingsBtn: $('settings-btn'),
    filterPanel: $('filter-panel'),
    fExt: $('f-ext'),
    fSize: $('f-size'),
    fSizeCustom: $('f-size-custom'),
    fModified: $('f-modified'),
    fModifiedCustom: $('f-modified-custom'),
    fDepth: $('f-depth'),
    fClear: $('f-clear'),
    settings: $('settings'),
    settingsForm: $('settings-form'),
    shortcutInput: $('shortcut-input'),
    shortcutClear: $('shortcut-clear'),
    shortcutDefault: $('shortcut-default'),
    settingsClose: $('settings-close'),
    settingsCancel: $('settings-cancel'),
    settingsReveal: $('settings-reveal'),
    settingsError: $('settings-error'),
    defaultExcludesHint: $('default-excludes-hint'),
    historySummary: $('history-summary'),
    historyClear: $('history-clear'),
    indexStatus: $('index-status'),
    indexAdd: $('index-add'),
    indexRebuild: $('index-rebuild'),
    kind: $('kind'),
    hidden: $('hidden'),
    banner: $('banner'),
    bannerOpen: $('banner-open'),
    bannerClose: $('banner-close'),
    header: $('header'),
    viewport: $('viewport'),
    spacer: $('spacer'),
    rows: $('rows'),
    empty: $('empty'),
    status: $('status'),
    cancelBtn: $('cancel-btn'),
    warnBtn: $('warn-btn'),
    warnPanel: $('warn-panel'),
    warnClose: $('warn-close'),
    warnHint: $('warn-hint'),
    warnList: $('warn-list'),
    menu: $('menu'),
    toast: $('toast'),
  };

  const state = {
    info: { platform: 'macos', home: null, localRoots: [], fullDiskAccess: null },
    // 设置（会记住）
    roots: [],
    kind: 'any',
    caseSensitive: false,
    regex: false,
    hidden: false,
    filters: { ext: '', size: '', sizeCustom: '', modified: '', modifiedCustom: '', depth: '' },
    filterOpen: false,
    favorites: [],
    history: [],
    // 配置文件中的设置（Rust 侧 settings.rs）
    settings: null,
    settingsPath: '',
    indexPoll: 0,
    // 当前搜索
    searchId: 0,
    refresh: null, // 正在后台刷新时：暂存新结果，见 refreshResults
    text: '',
    running: false,
    results: [],
    view: [],
    sortKey: null,
    sortDir: 1,
    lastSortAt: 0,
    lastSortCost: 0,
    selected: -1,
    progress: null,
    done: null,
    error: null,
    warnings: [],
    warnCount: 0,
    permissionWarn: false,
    highlight: [],
  };

  const isMac = () => state.info.platform === 'macos';
  const modKey = (e) => (isMac() ? e.metaKey : e.ctrlKey);

  // ---------------------------------------------------------------------------
  // 界面状态的保存与读取（仅本机 localStorage，失败时忽略）。
  // 偏好设置在配置文件里，见"设置对话框"。
  // ---------------------------------------------------------------------------
  const STORE_KEY = 'searcher.settings.v1';
  const HISTORY_KEY = 'searcher.history.v1';
  const THEME_KEY = 'searcher.theme';
  const readJson = (key, fallback) => {
    try {
      return JSON.parse(localStorage.getItem(key) || 'null') ?? fallback;
    } catch {
      return fallback;
    }
  };
  const writeJson = (key, value) => {
    try {
      localStorage.setItem(key, JSON.stringify(value));
    } catch {
      /* 存储不可用时不影响使用 */
    }
  };
  const strings = (a) => (Array.isArray(a) ? a.filter((x) => typeof x === 'string') : []);

  function loadSettings() {
    const s = readJson(STORE_KEY, {});
    state.roots = strings(s.roots);
    if (['any', 'file', 'dir'].includes(s.kind)) state.kind = s.kind;
    state.caseSensitive = !!s.caseSensitive;
    state.regex = !!s.regex;
    state.hidden = !!s.hidden;
    state.favorites = strings(s.favorites);
    state.filterOpen = !!s.filterOpen;
    if (s.filters && typeof s.filters === 'object') {
      for (const k of Object.keys(state.filters)) {
        if (typeof s.filters[k] === 'string') state.filters[k] = s.filters[k];
      }
    }
    state.history = strings(readJson(HISTORY_KEY, [])).slice(0, MAX_HISTORY);
    return s;
  }
  function saveSettings(extra = {}) {
    const prev = readJson(STORE_KEY, {});
    const { roots, kind, caseSensitive, regex, hidden, favorites, filters, filterOpen } = state;
    writeJson(STORE_KEY, { ...prev, roots, kind, caseSensitive, regex, hidden, favorites, filters, filterOpen, ...extra });
  }

  // ---------------------------------------------------------------------------
  // 主题：设置为"跟随系统"时跟随 prefers-color-scheme。缓存一份到 localStorage，
  // 启动时先同步应用，避免读到配置文件之前闪一下浅色。
  // ---------------------------------------------------------------------------
  const darkQuery = window.matchMedia('(prefers-color-scheme: dark)');
  let themeSetting = readJson(THEME_KEY, 'system');
  function applyTheme(setting = themeSetting) {
    themeSetting = setting;
    const dark = setting === 'dark' || (setting !== 'light' && darkQuery.matches);
    document.documentElement.dataset.theme = dark ? 'dark' : 'light';
  }
  darkQuery.addEventListener('change', () => applyTheme());
  applyTheme();

  // ---------------------------------------------------------------------------
  // 搜索
  // ---------------------------------------------------------------------------
  let debounceTimer = 0;
  function scheduleSearch(delay = DEBOUNCE_MS) {
    clearTimeout(debounceTimer);
    debounceTimer = setTimeout(runSearch, delay);
  }

  function resetResults() {
    state.refresh = null;
    state.results = [];
    state.view = [];
    state.selected = -1;
    state.progress = null;
    state.done = null;
    state.error = null;
    state.warnings = [];
    state.warnCount = 0;
    state.permissionWarn = false;
    el.viewport.scrollTop = 0;
  }

  async function runSearch() {
    clearTimeout(debounceTimer);
    const text = el.query.value;
    const id = ++state.searchId;
    state.text = text;
    resetResults();
    hideMenu();

    if (!text.trim()) {
      state.running = false;
      backend.invoke('cancel_search').catch(() => {});
      renderAll();
      return;
    }
    if (state.roots.length === 0) {
      state.running = false;
      state.error = '请至少选择一个搜索范围';
      renderAll();
      return;
    }

    state.running = true;
    state.highlight = highlightTerms(text);
    renderAll();
    try {
      await startSearch(id, text);
    } catch (err) {
      if (id !== state.searchId) return;
      state.running = false;
      state.error = String(err);
      renderAll();
    }
  }

  /**
   * 重新搜索同样的内容，完成后一次性替换列表：隐藏窗口期间文件可能变了，再次呼出时不应
   * 看到过时的结果。刷新期间旧结果照常显示和操作，选中项和滚动位置不变；开始新的搜索时作废。
   */
  async function refreshResults() {
    if (state.running || state.refresh || state.error || !state.done || state.done.cancelled) return;
    if (!state.text.trim() || el.query.value !== state.text) return;
    // 上次搜索很慢（没有索引的大范围）：不要每次呼出都自动扫一遍磁盘。
    if (state.done.elapsedMs > REFRESH_MAX_MS) return;
    const id = ++state.searchId;
    state.refresh = { results: [], warnings: [], warnCount: 0, permissionWarn: false };
    try {
      await startSearch(id, state.text);
    } catch {
      if (id === state.searchId) state.refresh = null; // 保留旧结果
    }
  }

  function startSearch(id, text) {
    const channel = new backend.Channel();
    channel.onmessage = (ev) => onEvent(id, ev);
    return backend.invoke('start_search', {
      request: {
        text,
        roots: state.roots,
        kind: state.kind,
        caseSensitive: state.caseSensitive,
        regex: state.regex,
        includeHidden: state.hidden,
        ...filterRequest(),
      },
      searchId: id,
      onEvent: channel,
    });
  }

  function cancelSearch() {
    if (!state.running) return;
    backend.invoke('cancel_search').catch(() => {});
  }

  function onEvent(id, ev) {
    if (id !== state.searchId || ev.searchId !== id) return; // 过期搜索的事件
    const target = state.refresh || state;
    switch (ev.type) {
      case 'hits':
        for (const h of ev.hits) target.results.push(h);
        if (state.refresh) return;
        scheduleRender();
        break;
      case 'progress':
        if (state.refresh) return;
        state.progress = ev;
        scheduleRender();
        break;
      case 'warning':
        target.warnCount++;
        if (ev.permission) target.permissionWarn = true;
        if (target.warnings.length < MAX_WARNINGS_KEPT) target.warnings.push(ev);
        if (state.refresh) return;
        scheduleRender();
        break;
      case 'done':
        if (state.refresh) {
          const fresh = state.refresh;
          state.refresh = null;
          if (ev.cancelled) return; // 没刷新完，保留旧结果
          Object.assign(state, fresh);
        } else if (!ev.cancelled) {
          scheduleHistory(state.text);
        }
        state.running = false;
        state.done = ev;
        state.lastSortAt = 0; // 结束时强制按当前排序重排
        scheduleRender();
        break;
    }
  }

  // ---------------------------------------------------------------------------
  // 排序
  // ---------------------------------------------------------------------------
  const collator = new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' });
  const comparators = {
    name: (a, b) => collator.compare(a.name, b.name),
    parent: (a, b) => collator.compare(a.parent, b.parent) || collator.compare(a.name, b.name),
    size: (a, b) => (a.size ?? -1) - (b.size ?? -1),
    modified: (a, b) => (a.modified ?? 0) - (b.modified ?? 0),
  };
  // 没有点表头时按相关度：分数高的在前（分数由后端算，见 Matcher::score），
  // 同分按路径，保证每次顺序一致。
  const byRelevance = (a, b) => b.score - a.score || (a.path < b.path ? -1 : a.path > b.path ? 1 : 0);

  function rebuildView(force) {
    const now = performance.now();
    // 重排间隔至少是上次排序耗时的 5 倍，结果很多时避免界面反复卡顿。
    const interval = Math.max(SORT_THROTTLE_MS, state.lastSortCost * 5);
    if (!force && state.view.length > 0 && now - state.lastSortAt < interval) {
      // 搜索进行中：先把新结果追加到末尾，稍后统一重排。
      if (state.view !== state.results) {
        for (let i = state.view.length; i < state.results.length; i++) state.view.push(state.results[i]);
      }
      return;
    }
    const selectedPath = state.view[state.selected]?.path;
    const cmp = state.sortKey ? comparators[state.sortKey] : byRelevance;
    const dir = state.sortKey ? state.sortDir : 1;
    state.view = state.results.slice().sort((a, b) => dir * cmp(a, b));
    state.lastSortAt = performance.now();
    state.lastSortCost = state.lastSortAt - now;
    if (selectedPath) state.selected = state.view.findIndex((r) => r.path === selectedPath);
  }

  function setSort(key) {
    if (state.sortKey === key) {
      if (state.sortDir === 1) state.sortDir = -1;
      else {
        state.sortKey = null;
        state.sortDir = 1;
      }
    } else {
      state.sortKey = key;
      state.sortDir = 1;
    }
    state.lastSortAt = 0;
    rebuildView(true);
    renderAll();
  }

  // ---------------------------------------------------------------------------
  // 渲染
  // ---------------------------------------------------------------------------
  let renderQueued = false;
  function scheduleRender() {
    if (renderQueued) return;
    renderQueued = true;
    requestAnimationFrame(() => {
      renderQueued = false;
      rebuildView(state.lastSortAt === 0);
      renderAll();
    });
  }

  function renderAll() {
    renderHeader();
    renderRows();
    renderEmpty();
    renderStatus();
  }

  function renderHeader() {
    for (const cell of el.header.querySelectorAll('[data-sort]')) {
      const active = cell.dataset.sort === state.sortKey;
      cell.querySelector('i').textContent = active ? (state.sortDir === 1 ? '▲' : '▼') : '';
      cell.setAttribute('aria-sort', active ? (state.sortDir === 1 ? 'ascending' : 'descending') : 'none');
    }
  }

  const ICONS = {
    dir: '<svg viewBox="0 0 16 16" class="ico-folder" aria-hidden="true"><path d="M1.5 3.5A1 1 0 0 1 2.5 2.5h3.6l1.5 1.6h5.9a1 1 0 0 1 1 1v7.4a1 1 0 0 1-1 1h-11a1 1 0 0 1-1-1z"/></svg>',
    file: '<svg viewBox="0 0 16 16" class="ico-file" aria-hidden="true"><path d="M3.5 1.5h6l3 3v10h-9z"/><path d="M9.5 1.5v3h3"/></svg>',
    symlink: '<svg viewBox="0 0 16 16" class="ico-link" aria-hidden="true"><path d="M6.5 9.5l3-3"/><path d="M7 4.5l1.2-1.2a2.6 2.6 0 0 1 3.6 3.6L10.6 8"/><path d="M9 11.5l-1.2 1.2a2.6 2.6 0 0 1-3.6-3.6L5.4 8"/></svg>',
  };
  ICONS.other = ICONS.file;

  const pool = [];
  function makeRow() {
    const row = document.createElement('div');
    row.className = 'row';
    row.setAttribute('role', 'row');
    row.innerHTML =
      '<div class="c name"><span class="ico"></span><span class="text"></span></div>' +
      '<div class="c loc"></div><div class="c size"></div><div class="c time"></div>';
    row._ico = row.querySelector('.ico');
    row._name = row.querySelector('.text');
    row._loc = row.querySelector('.loc');
    row._size = row.querySelector('.size');
    row._time = row.querySelector('.time');
    row._kind = null;
    el.rows.appendChild(row);
    return row;
  }

  function renderRows() {
    const n = state.view.length;
    el.spacer.style.height = `${n * ROW_H}px`;
    const top = el.viewport.scrollTop;
    const height = el.viewport.clientHeight || 600;
    const first = Math.max(0, Math.floor(top / ROW_H) - OVERSCAN);
    const last = Math.min(n, Math.ceil((top + height) / ROW_H) + OVERSCAN);
    const count = Math.max(0, last - first);
    while (pool.length < count) pool.push(makeRow());
    for (let k = 0; k < pool.length; k++) {
      const row = pool[k];
      if (k >= count) {
        row.hidden = true;
        continue;
      }
      const i = first + k;
      const item = state.view[i];
      row.hidden = false;
      row.style.transform = `translateY(${i * ROW_H}px)`;
      row.dataset.index = String(i);
      row.classList.toggle('selected', i === state.selected);
      if (row._path !== item.path || row._hl !== state.highlight) {
        row._path = item.path;
        row._hl = state.highlight;
        if (row._kind !== item.kind) {
          row._ico.innerHTML = ICONS[item.kind] || ICONS.file;
          row._kind = item.kind;
        }
        fillName(row._name, item.name);
        row.title = item.path;
        row._loc.textContent = displayDir(item.parent);
        row._size.textContent = item.kind === 'dir' ? '' : formatSize(item.size);
        row._time.textContent = formatTime(item.modified);
      }
    }
  }

  function fillName(node, rawName) {
    const name = rawName.normalize('NFC');
    const ranges = highlightRanges(name);
    if (ranges.length === 0) {
      node.textContent = name;
      return;
    }
    const frag = document.createDocumentFragment();
    let pos = 0;
    for (const [s, e] of ranges) {
      if (s > pos) frag.appendChild(document.createTextNode(name.slice(pos, s)));
      const m = document.createElement('mark');
      m.textContent = name.slice(s, e);
      frag.appendChild(m);
      pos = e;
    }
    if (pos < name.length) frag.appendChild(document.createTextNode(name.slice(pos)));
    node.replaceChildren(frag);
  }

  function renderEmpty() {
    const box = el.empty;
    box.classList.remove('error');
    if (state.error) {
      box.hidden = false;
      box.classList.add('error');
      box.replaceChildren(h('h2', '无法搜索'), h('pre', state.error));
      return;
    }
    if (state.view.length > 0) {
      box.hidden = true;
      return;
    }
    box.hidden = false;
    if (!state.text.trim()) {
      box.innerHTML =
        '<h2>输入关键字开始搜索</h2>' +
        '<table>' +
        '<tr><td><code>报告 2026</code></td><td>名称同时包含“报告”和“2026”</td></tr>' +
        '<tr><td><code>"年度 报告"</code></td><td>引号内作为一个整体</td></tr>' +
        '<tr><td><code>报告 -草稿</code></td><td>排除名称含“草稿”的项</td></tr>' +
        '<tr><td><code>*.pdf</code></td><td>通配符：* 任意字符，? 单个字符</td></tr>' +
        '<tr><td><code>ext:pdf,docx</code></td><td>扩展名</td></tr>' +
        '<tr><td><code>size:&gt;10MB</code></td><td>大小，也可写 <code>size:1MB..1GB</code></td></tr>' +
        '<tr><td><code>modified:&lt;7d</code></td><td>7 天内修改过，也可写日期区间</td></tr>' +
        '<tr><td><code>type:dir</code> <code>in:~/Documents</code></td><td>类型、搜索范围</td></tr>' +
        '<tr><td><code>path:src/*.rs</code></td><td>匹配完整路径</td></tr>' +
        '<tr><td><code>.*</code> 按钮</td><td>整段按正则表达式处理</td></tr>' +
        '</table>';
    } else if (state.running) {
      box.replaceChildren(h('h2', '正在搜索…'));
    } else {
      const tip = activeFilterCount() > 0 ? '筛选面板中有生效的条件，可以试试清除筛选。' : '可以试试换个关键字、扩大搜索范围，或勾选“包含隐藏项”。';
      box.replaceChildren(h('h2', '没有找到匹配的项目'), h('div', tip));
    }
  }

  function renderStatus() {
    el.status.classList.toggle('error', !!state.error);
    el.cancelBtn.hidden = !state.running;
    let text = '';
    if (state.error) {
      text = '查询有误';
    } else if (state.running) {
      const p = state.progress;
      text = `正在搜索… 已找到 ${fmtNum(state.results.length)} 项`;
      if (p) text += ` · 已扫描 ${fmtNum(p.entries)} 项 · ${fmtSecs(p.elapsedMs)}`;
    } else if (state.done) {
      const d = state.done;
      const allIndexed = d.indexedRoots > 0 && d.indexedRoots >= state.roots.length;
      const how = allIndexed ? '查索引' : d.indexedRoots > 0 ? `扫描（其中 ${d.indexedRoots} 个文件夹查索引）` : '扫描';
      text = `找到 ${fmtNum(d.hits)} 项 · ${how} ${fmtNum(d.entries)} 项 · 用时 ${fmtSecs(d.elapsedMs)}`;
      if (d.pendingRoots > 0) text += ' · 索引尚未建好，本次为实时搜索';
      if (d.truncated) text += ` · 结果过多，只显示前 ${fmtNum(d.hits)} 项，请缩小范围`;
      if (d.cancelled) text += ' · 已取消';
    } else {
      text = '就绪';
    }
    if (state.selected >= 0 && state.view[state.selected]) {
      text += `  ｜  ${state.view[state.selected].path}`;
    }
    el.status.textContent = text;

    el.exportBtn.disabled = state.view.length === 0;
    el.warnBtn.hidden = state.warnCount === 0;
    el.warnBtn.textContent = `跳过 ${fmtNum(state.warnCount)} 个无法访问的路径`;
    if (!el.warnPanel.hidden) renderWarnings();
  }

  function renderWarnings() {
    const showHint = state.permissionWarn && isMac();
    el.warnHint.hidden = !showHint;
    if (showHint) {
      el.warnHint.replaceChildren(
        '部分目录受 macOS 系统保护或隐私权限限制。要搜索“桌面”“文稿”“下载”等位置，请授予“完全磁盘访问权限”。 ',
        Object.assign(h('button', '打开系统设置'), { className: 'link', onclick: openPrivacySettings }),
      );
    }
    const items = state.warnings.map((w) => {
      const li = h('li');
      li.append(h('div', w.path || '（未知路径）', 'p'), h('div', w.message, 'm'));
      return li;
    });
    if (state.warnCount > state.warnings.length) {
      items.push(h('li', `……另有 ${fmtNum(state.warnCount - state.warnings.length)} 条未列出`, 'm'));
    }
    el.warnList.replaceChildren(...items);
  }

  function renderScope() {
    const chips = state.roots.map((root) => {
      const chip = h('span', null, 'chip');
      chip.style.paddingLeft = '3px';
      chip.title = root;
      const remove = h('button', '×');
      remove.type = 'button';
      remove.title = '移除';
      remove.onclick = () => {
        state.roots = state.roots.filter((r) => r !== root);
        saveSettings();
        renderScope();
        scheduleSearch(0);
      };
      const fav = state.favorites.includes(root);
      const star = h('button', fav ? '★' : '☆', fav ? 'star on' : 'star');
      star.type = 'button';
      star.title = fav ? '取消收藏' : '收藏到“常用文件夹”';
      star.onclick = () => toggleFavorite(root);
      chip.append(star, h('span', rootLabel(root)), remove);
      return chip;
    });
    if (chips.length === 0) chips.push(h('span', '（未选择）', 'label'));
    el.chips.replaceChildren(...chips);
  }

  function renderOptions() {
    el.caseBtn.setAttribute('aria-pressed', String(state.caseSensitive));
    el.regexBtn.setAttribute('aria-pressed', String(state.regex));
    el.hidden.checked = state.hidden;
    for (const b of el.kind.querySelectorAll('button')) {
      b.setAttribute('aria-checked', String(b.dataset.kind === state.kind));
    }
    el.query.placeholder = state.regex
      ? '输入正则表达式，例如 ^IMG_\\d{4}\\.(jpe?g|heic)$'
      : '输入名称关键字，空格分隔多个；-排除；*.pdf 通配符';
  }

  // ---------------------------------------------------------------------------
  // 高亮
  // ---------------------------------------------------------------------------
  /** 从搜索文本中取出可以高亮的普通关键字（不含排除项、通配符和正则）。 */
  function highlightTerms(text) {
    if (state.regex) return [];
    const terms = [];
    const re = /"([^"]*)"|“([^”]*)”|(\S+)/g;
    let m;
    while ((m = re.exec(text))) {
      const quoted = m[1] ?? m[2];
      let t = quoted ?? m[3];
      if (quoted === undefined) {
        if (t.startsWith('-') && t.length > 1) continue;
        if (/[*?[/]/.test(t) || FILTER_TOKEN.test(t)) continue;
      }
      t = t.normalize('NFC');
      if (!t) continue;
      const sensitive = state.caseSensitive || t !== t.toLowerCase();
      terms.push({ needle: sensitive ? t : t.toLowerCase(), sensitive });
    }
    return terms;
  }

  function highlightRanges(name) {
    if (state.highlight.length === 0) return [];
    const lower = name.toLowerCase();
    const ranges = [];
    for (const { needle, sensitive } of state.highlight) {
      // 小写化可能改变长度（极少数字符），此时放弃高亮。
      const hay = sensitive ? name : lower.length === name.length ? lower : null;
      if (!hay) continue;
      let from = 0;
      let idx;
      while ((idx = hay.indexOf(needle, from)) !== -1) {
        ranges.push([idx, idx + needle.length]);
        from = idx + Math.max(needle.length, 1);
      }
    }
    if (ranges.length < 2) return ranges;
    ranges.sort((a, b) => a[0] - b[0]);
    const merged = [ranges[0]];
    for (const r of ranges.slice(1)) {
      const lastR = merged[merged.length - 1];
      if (r[0] <= lastR[1]) lastR[1] = Math.max(lastR[1], r[1]);
      else merged.push(r);
    }
    return merged;
  }

  // ---------------------------------------------------------------------------
  // 选择与操作
  // ---------------------------------------------------------------------------
  function select(i, { scroll = true } = {}) {
    const n = state.view.length;
    if (n === 0) {
      state.selected = -1;
      return;
    }
    state.selected = Math.max(0, Math.min(n - 1, i));
    if (scroll) {
      const top = state.selected * ROW_H;
      const vp = el.viewport;
      if (top < vp.scrollTop) vp.scrollTop = top;
      else if (top + ROW_H > vp.scrollTop + vp.clientHeight) vp.scrollTop = top + ROW_H - vp.clientHeight;
    }
    renderRows();
    renderStatus();
  }

  const selectedItem = () => state.view[state.selected];

  async function act(command, item, okMessage) {
    if (!item) return;
    try {
      await backend.invoke(command, command === 'copy_text' ? { text: item } : { path: item.path });
      if (okMessage) toast(okMessage);
    } catch (err) {
      toast(String(err));
    }
  }

  const openItem = (item = selectedItem()) => act('open_path', item);
  const revealItem = (item = selectedItem()) => act('reveal_path', item);
  const copyText = (text, msg) => act('copy_text', text, msg);

  async function openPrivacySettings() {
    try {
      await backend.invoke('open_privacy_settings');
    } catch (err) {
      toast(String(err));
    }
  }

  // ---------------------------------------------------------------------------
  // 右键菜单
  // ---------------------------------------------------------------------------
  function showMenu(x, y, item) {
    const mod = isMac() ? '⌘' : 'Ctrl+';
    const shift = isMac() ? '⇧' : 'Shift+';
    const enter = isMac() ? '↩' : 'Enter';
    const revealLabel = isMac() ? '在 Finder 中显示' : '在资源管理器中显示';
    openMenu(x, y, [
      { label: '打开', hint: enter, onClick: () => openItem(item) },
      { label: revealLabel, hint: `${mod}${enter}`, onClick: () => revealItem(item) },
      null,
      { label: '复制路径', hint: `${shift}${mod}C`, onClick: () => copyText(item.path, '已复制路径') },
      { label: '复制名称', onClick: () => copyText(item.name, '已复制名称') },
      { label: '复制所在文件夹路径', onClick: () => copyText(item.parent, '已复制文件夹路径') },
    ]);
  }

  /**
   * 显示一个弹出菜单。entries 的每一项：null 为分隔线；{ head } 为小标题；{ empty } 为空提示；
   * 其余为 { label, hint, title, onClick, onRemove }（有 onRemove 时右侧显示 ×）。
   */
  function openMenu(x, y, entries, { wide = false, owner = null } = {}) {
    el.menu.classList.toggle('wide', wide);
    el.menu._owner = owner;
    el.menu.replaceChildren(
      ...entries.map((e) => {
        if (!e) return document.createElement('hr');
        if (e.head) return h('div', e.head, 'menu-head');
        if (e.empty) return h('div', e.empty, 'menu-empty');
        const b = h('button');
        b.type = 'button';
        b.setAttribute('role', 'menuitem');
        if (e.title) b.title = e.title;
        b.append(h('span', e.label), h('kbd', e.hint || ''));
        b.onclick = () => {
          hideMenu();
          e.onClick();
        };
        if (!e.onRemove) return b;
        const wrap = h('div', null, 'item');
        const removeBtn = h('button', '×', 'remove');
        removeBtn.type = 'button';
        removeBtn.title = '移除';
        removeBtn.onclick = (ev) => {
          ev.stopPropagation();
          e.onRemove();
        };
        wrap.append(b, removeBtn);
        return wrap;
      }),
    );
    el.menu.hidden = false;
    const r = el.menu.getBoundingClientRect();
    el.menu.style.left = `${Math.max(4, Math.min(x, window.innerWidth - r.width - 4))}px`;
    el.menu.style.top = `${Math.max(4, Math.min(y, window.innerHeight - r.height - 4))}px`;
  }

  /** 在按钮下方弹出菜单；再次点击同一个按钮时关闭。 */
  function toggleMenuBelow(button, build, opts = {}) {
    if (!el.menu.hidden && el.menu._owner === button) {
      hideMenu();
      return;
    }
    const r = button.getBoundingClientRect();
    openMenu(r.left, r.bottom + 4, build(), { ...opts, owner: button });
  }

  function hideMenu() {
    el.menu.hidden = true;
    el.menu._owner = null;
  }

  // ---------------------------------------------------------------------------
  // 筛选面板
  // ---------------------------------------------------------------------------
  const presetValue = (select, value) => [...select.options].some((o) => o.value === value && value !== 'custom');

  /** 筛选面板对应的请求字段。 */
  function filterRequest() {
    const f = state.filters;
    const depth = Number.parseInt(f.depth, 10);
    return {
      extensions: f.ext,
      size: f.size === 'custom' ? f.sizeCustom : f.size,
      modified: f.modified === 'custom' ? f.modifiedCustom : f.modified,
      maxDepth: Number.isFinite(depth) && depth > 0 ? depth : null,
    };
  }

  function activeFilterCount() {
    const r = filterRequest();
    return [r.extensions.trim(), r.size.trim(), r.modified.trim(), r.maxDepth].filter(Boolean).length;
  }

  function renderFilters() {
    const f = state.filters;
    el.filterPanel.hidden = !state.filterOpen;
    el.filterBtn.setAttribute('aria-pressed', String(state.filterOpen));
    const n = activeFilterCount();
    el.filterCount.hidden = n === 0;
    el.filterCount.textContent = String(n);
    if (document.activeElement !== el.fExt) el.fExt.value = f.ext;
    el.fSize.value = presetValue(el.fSize, f.size) ? f.size : f.size ? 'custom' : '';
    el.fSizeCustom.hidden = el.fSize.value !== 'custom';
    if (document.activeElement !== el.fSizeCustom) el.fSizeCustom.value = f.sizeCustom;
    el.fModified.value = presetValue(el.fModified, f.modified) ? f.modified : f.modified ? 'custom' : '';
    el.fModifiedCustom.hidden = el.fModified.value !== 'custom';
    if (document.activeElement !== el.fModifiedCustom) el.fModifiedCustom.value = f.modifiedCustom;
    if (document.activeElement !== el.fDepth) el.fDepth.value = f.depth;
  }

  function onFilterInput() {
    const f = state.filters;
    f.ext = el.fExt.value;
    f.size = el.fSize.value;
    f.sizeCustom = el.fSizeCustom.value;
    f.modified = el.fModified.value;
    f.modifiedCustom = el.fModifiedCustom.value;
    f.depth = el.fDepth.value;
    saveSettings();
    renderFilters();
    scheduleSearch();
  }

  function clearFilters() {
    state.filters = { ext: '', size: '', sizeCustom: '', modified: '', modifiedCustom: '', depth: '' };
    saveSettings();
    renderFilters();
    scheduleSearch(0);
  }

  // ---------------------------------------------------------------------------
  // 搜索历史与收藏的文件夹
  // ---------------------------------------------------------------------------
  let historyTimer = 0;
  /** 搜索结束后，如果关键字停留一会儿没再改，就记入历史。 */
  function scheduleHistory(text) {
    clearTimeout(historyTimer);
    historyTimer = setTimeout(() => {
      if (el.query.value === text) addHistory(text);
    }, HISTORY_SETTLE_MS);
  }

  function addHistory(text) {
    const t = text.trim();
    if (!t) return;
    state.history = [t, ...state.history.filter((x) => x !== t)].slice(0, MAX_HISTORY);
    writeJson(HISTORY_KEY, state.history);
  }

  function removeHistory(text) {
    state.history = state.history.filter((x) => x !== text);
    writeJson(HISTORY_KEY, state.history);
  }

  function historyEntries() {
    if (state.history.length === 0) return [{ empty: '还没有搜索历史' }];
    return [
      { head: '最近搜索' },
      ...state.history.map((t) => ({
        label: t,
        title: t,
        onClick: () => {
          el.query.value = t;
          el.query.focus();
          scheduleSearch(0);
        },
        onRemove: () => {
          removeHistory(t);
          toggleMenuBelow(el.historyBtn, historyEntries, { wide: true }); // 关闭
          toggleMenuBelow(el.historyBtn, historyEntries, { wide: true }); // 重新打开
        },
      })),
      null,
      {
        label: '清除搜索历史',
        onClick: () => {
          state.history = [];
          writeJson(HISTORY_KEY, state.history);
        },
      },
    ];
  }

  function toggleFavorite(root) {
    const on = state.favorites.includes(root);
    state.favorites = on ? state.favorites.filter((r) => r !== root) : [...state.favorites, root];
    saveSettings();
    renderScope();
    toast(on ? '已取消收藏' : '已收藏，可在“常用文件夹”里快速选择');
  }

  function favoriteEntries() {
    if (state.favorites.length === 0) return [{ empty: '点范围标签上的 ☆ 收藏文件夹' }];
    return [
      { head: '点击只搜这个文件夹；⇧ 点击加入当前范围' },
      ...state.favorites.map((root) => ({
        label: displayDir(root),
        title: root,
        onClick: () => (lastClickShift ? setRoots([...state.roots, root]) : setRoots([root])),
        onRemove: () => {
          toggleFavorite(root);
          hideMenu();
        },
      })),
    ];
  }
  let lastClickShift = false;
  document.addEventListener('click', (e) => (lastClickShift = e.shiftKey), true);

  // ---------------------------------------------------------------------------
  // 导出
  // ---------------------------------------------------------------------------
  async function exportResults(format) {
    const rows = state.view.map(({ path, kind, size, modified }) => ({ path, kind, size, modified }));
    if (rows.length === 0) return;
    try {
      const saved = await backend.invoke('export_results', { format, rows });
      if (saved) toast(`已导出 ${fmtNum(rows.length)} 项到 ${displayDir(saved)}`, 3500);
    } catch (err) {
      toast(String(err), 4000);
    }
  }

  // ---------------------------------------------------------------------------
  // 设置对话框
  // ---------------------------------------------------------------------------
  function openSettings() {
    hideMenu();
    const s = state.settings;
    if (!s) return;
    const form = el.settingsForm.elements;
    form.resident.checked = s.general.resident;
    form.launch_at_login.checked = s.general.launch_at_login;
    setShortcutField(s.general.shortcut);
    for (const n of document.querySelectorAll('.tray-place')) n.textContent = isMac() ? '菜单栏' : '通知区域';
    form.theme.value = s.ui.theme;
    form.pinyin.checked = s.search.pinyin;
    form.follow_symlinks.checked = s.search.follow_symlinks;
    form.same_file_system.checked = s.search.same_file_system;
    form.use_default_excludes.checked = s.search.use_default_excludes;
    form.excludes.value = s.search.excludes.join('\n');
    form.max_results.value = s.search.max_results;
    form.threads.value = s.search.threads;
    el.defaultExcludesHint.textContent =
      state.info.platform === 'windows' ? '回收站、WinSxS 等' : isMac() ? '/System/Volumes/Data、废纸篓等' : '/proc、/sys 等';
    el.settingsReveal.title = state.settingsPath;
    el.historySummary.textContent = `已记录 ${state.history.length} 条（只保存在本机）`;
    form.index_enabled.checked = s.index.enabled;
    form.index_roots.value = s.index.roots.join('\n');
    el.settingsError.hidden = true;
    el.settings.hidden = false;
    form.resident.focus();
    pollIndexStatus();
  }

  // ---------------------------------------------------------------------------
  // 快捷键录制：点击输入框后按下组合键；Esc 取消，Delete / Backspace 清除
  // ---------------------------------------------------------------------------
  const DEFAULT_SHORTCUT = 'Alt+Space';
  const MOD_ORDER = ['Ctrl', 'Alt', 'Shift', 'Super'];
  const MOD_CODES = /^(Control|Alt|Shift|Meta|OS)(Left|Right)?$/;
  const KEY_LABELS = {
    Space: 'Space', Comma: ',', Period: '.', Slash: '/', Semicolon: ';', Quote: "'", Backquote: '`',
    BracketLeft: '[', BracketRight: ']', Backslash: '\\', Minus: '-', Equal: '=', Enter: '↩', Tab: '⇥',
    ArrowUp: '↑', ArrowDown: '↓', ArrowLeft: '←', ArrowRight: '→',
  };

  /** 快捷键文本（如 `Alt+Shift+KeyF`）转成给人看的写法：macOS ⌥⇧F，Windows Alt+Shift+F。 */
  function shortcutLabel(text) {
    if (!text) return '';
    const parts = text.split('+');
    const key = parts.pop();
    const mods = parts.map((m) => ({ control: 'Ctrl', ctrl: 'Ctrl', option: 'Alt', alt: 'Alt', shift: 'Shift', super: 'Super', cmd: 'Super', command: 'Super' })[m.toLowerCase()] || m);
    const keyLabel = KEY_LABELS[key] || key.replace(/^Key/, '').replace(/^Digit/, '').replace(/^Numpad/, 'Num');
    if (isMac()) {
      const sym = { Ctrl: '⌃', Alt: '⌥', Shift: '⇧', Super: '⌘' };
      return MOD_ORDER.filter((m) => mods.includes(m)).map((m) => sym[m]).join('') + keyLabel;
    }
    const name = { Ctrl: 'Ctrl', Alt: 'Alt', Shift: 'Shift', Super: 'Win' };
    return [...MOD_ORDER.filter((m) => mods.includes(m)).map((m) => name[m]), keyLabel].join('+');
  }

  function setShortcutField(text) {
    el.settingsForm.elements.shortcut.value = text;
    el.shortcutInput.value = text ? shortcutLabel(text) : '';
    el.shortcutInput.placeholder = text ? '点击后按下组合键' : '未设置 · 点击后按下组合键';
  }

  function bindShortcutRecorder() {
    const input = el.shortcutInput;
    const stop = () => {
      input.classList.remove('recording');
      setShortcutField(el.settingsForm.elements.shortcut.value);
    };
    input.addEventListener('focus', () => {
      input.classList.add('recording');
      input.value = '';
      input.placeholder = '请按下组合键…';
    });
    input.addEventListener('blur', stop);
    input.addEventListener('keydown', (e) => {
      e.preventDefault();
      e.stopPropagation(); // 不触发对话框的 Esc 关闭等快捷键
      if (e.key === 'Escape') return input.blur();
      if ((e.key === 'Backspace' || e.key === 'Delete') && !e.ctrlKey && !e.altKey && !e.metaKey && !e.shiftKey) {
        el.settingsForm.elements.shortcut.value = '';
        return input.blur();
      }
      const mods = [e.ctrlKey && 'Ctrl', e.altKey && 'Alt', e.shiftKey && 'Shift', e.metaKey && 'Super'].filter(Boolean);
      if (MOD_CODES.test(e.code)) {
        // 只按了修改键：先显示出来，等主键。
        input.value = shortcutLabel([...mods, ''].join('+')) || '';
        return;
      }
      if (!mods.length && !/^F\d+$/.test(e.code)) {
        input.value = '';
        input.placeholder = '需要配合 ⌘ / Ctrl、⌥ / Alt 等修改键';
        return;
      }
      el.settingsForm.elements.shortcut.value = [...mods, e.code].join('+');
      input.blur();
    });
    el.shortcutClear.onclick = () => setShortcutField('');
    el.shortcutDefault.onclick = () => setShortcutField(DEFAULT_SHORTCUT);
    el.settingsForm.elements.launch_at_login.addEventListener('change', (e) => {
      if (e.target.checked) el.settingsForm.elements.resident.checked = true;
    });
    el.settingsForm.elements.resident.addEventListener('change', (e) => {
      if (!e.target.checked) el.settingsForm.elements.launch_at_login.checked = false;
    });
  }

  function closeSettings() {
    clearTimeout(state.indexPoll);
    el.settings.hidden = true;
    applyTheme(state.settings?.ui.theme ?? 'system'); // 撤销未保存的主题预览
    el.query.focus();
  }

  async function submitSettings(e) {
    e.preventDefault();
    const form = el.settingsForm.elements;
    const next = {
      general: {
        resident: form.resident.checked,
        shortcut: form.shortcut.value,
        launch_at_login: form.launch_at_login.checked,
      },
      search: {
        follow_symlinks: form.follow_symlinks.checked,
        same_file_system: form.same_file_system.checked,
        use_default_excludes: form.use_default_excludes.checked,
        excludes: form.excludes.value.split('\n'),
        max_results: Number(form.max_results.value),
        threads: Number(form.threads.value),
        pinyin: form.pinyin.checked,
      },
      index: { enabled: form.index_enabled.checked, roots: form.index_roots.value.split('\n') },
      ui: { theme: form.theme.value },
    };
    try {
      state.settings = await backend.invoke('save_settings', { settings: next });
      writeJson(THEME_KEY, state.settings.ui.theme);
      const indexing = state.settings.index.enabled;
      closeSettings();
      toast(indexing ? '设置已保存，索引会在后台建立或更新' : '设置已保存');
      scheduleSearch(0);
    } catch (err) {
      el.settingsError.textContent = String(err);
      el.settingsError.hidden = false;
    }
  }

  // 设置对话框打开期间每秒刷新索引状态。
  async function pollIndexStatus() {
    clearTimeout(state.indexPoll);
    if (el.settings.hidden) return;
    try {
      renderIndexStatus(await backend.invoke('index_status'));
    } catch {
      // 读取状态失败不影响设置对话框的其余部分。
    }
    state.indexPoll = setTimeout(pollIndexStatus, 1000);
  }

  function indexStateText(s) {
    const n = fmtNum(s.entries);
    switch (s.phase) {
      case 'loading':
        return ['正在读取上次的索引…', ''];
      case 'building':
        return [`正在建立索引 · 已扫描 ${fmtNum(s.scanned)} 项`, ''];
      case 'verifying':
        return [`可以搜索（${n} 项）· 正在后台核对变化，已扫描 ${fmtNum(s.scanned)} 项`, 'ok'];
      case 'ready': {
        let t = `就绪 · ${n} 项 · 上次完整扫描 ${formatTime(s.updated)}`;
        if (s.unreadable > 0) t += ` · ${fmtNum(s.unreadable)} 个目录无法读取`;
        if (s.watchError) return [`${t} · 无法监听文件变化，不会自动更新（${s.watchError}）`, 'bad'];
        return [t, 'ok'];
      }
      default:
        return [`出错：${s.error ?? '未知原因'}`, 'bad'];
    }
  }

  function renderIndexStatus(list) {
    el.indexRebuild.hidden = list.length === 0;
    el.indexStatus.replaceChildren(
      ...list.map((s) => {
        const [text, cls] = indexStateText(s);
        const root = h('span', displayDir(s.root), 'root');
        root.title = s.root;
        const li = h('li');
        li.append(root, h('span', text, `state ${cls}`));
        return li;
      }),
    );
  }

  // ---------------------------------------------------------------------------
  // 事件绑定
  // ---------------------------------------------------------------------------
  function bindEvents() {
    el.query.addEventListener('input', () => scheduleSearch());

    el.caseBtn.onclick = () => {
      state.caseSensitive = !state.caseSensitive;
      saveSettings();
      renderOptions();
      scheduleSearch(0);
    };
    el.regexBtn.onclick = () => {
      state.regex = !state.regex;
      saveSettings();
      renderOptions();
      scheduleSearch(0);
    };
    el.hidden.onchange = () => {
      state.hidden = el.hidden.checked;
      saveSettings();
      scheduleSearch(0);
    };
    el.kind.onclick = (e) => {
      const b = e.target.closest('button[data-kind]');
      if (!b || b.dataset.kind === state.kind) return;
      state.kind = b.dataset.kind;
      saveSettings();
      renderOptions();
      scheduleSearch(0);
    };

    el.addFolder.onclick = async () => {
      try {
        const dir = await backend.invoke('pick_folder');
        if (!tauri && dir) toast(`浏览器预览没有系统选择器，模拟添加：${displayDir(dir)}`);
        else if (dir && state.roots.includes(dir)) toast('该文件夹已在搜索范围内');
        if (dir && !state.roots.includes(dir)) {
          state.roots = [...state.roots, dir];
          saveSettings();
          renderScope();
          scheduleSearch(0);
        }
      } catch (err) {
        toast(String(err));
      }
    };
    el.favoritesBtn.onclick = () => toggleMenuBelow(el.favoritesBtn, favoriteEntries, { wide: true });
    el.historyBtn.onclick = () => toggleMenuBelow(el.historyBtn, historyEntries, { wide: true });
    el.exportBtn.onclick = () =>
      toggleMenuBelow(el.exportBtn, () => [
        { head: `导出当前 ${fmtNum(state.view.length)} 项（按当前排序）` },
        { label: '导出为 CSV（Excel 可打开）', onClick: () => exportResults('csv') },
        { label: '导出为 JSON', onClick: () => exportResults('json') },
      ]);
    el.filterBtn.onclick = () => {
      state.filterOpen = !state.filterOpen;
      saveSettings();
      renderFilters();
      if (state.filterOpen) el.fExt.focus();
    };
    for (const input of [el.fExt, el.fSizeCustom, el.fModifiedCustom, el.fDepth]) {
      input.addEventListener('input', onFilterInput);
    }
    for (const select of [el.fSize, el.fModified]) {
      select.addEventListener('change', () => {
        onFilterInput();
        const custom = select === el.fSize ? el.fSizeCustom : el.fModifiedCustom;
        if (select.value === 'custom') custom.focus();
      });
    }
    el.fClear.onclick = clearFilters;

    el.settingsBtn.onclick = openSettings;
    el.settingsClose.onclick = closeSettings;
    el.settingsCancel.onclick = closeSettings;
    el.settingsForm.addEventListener('submit', submitSettings);
    el.settingsForm.elements.theme.addEventListener('change', (e) => applyTheme(e.target.value)); // 预览
    el.settings.addEventListener('mousedown', (e) => {
      if (e.target === el.settings) closeSettings();
    });
    el.settingsReveal.onclick = () => act('reveal_path', { path: state.settingsPath });
    el.settingsForm.elements.index_enabled.addEventListener('change', (e) => {
      const roots = el.settingsForm.elements.index_roots;
      if (e.target.checked && !roots.value.trim()) roots.value = '~';
    });
    el.indexAdd.onclick = async () => {
      try {
        const dir = await backend.invoke('pick_folder');
        if (!dir) return;
        const roots = el.settingsForm.elements.index_roots;
        const lines = roots.value.split('\n').map((l) => l.trim()).filter(Boolean);
        if (!lines.includes(dir) && !lines.includes(displayDir(dir))) lines.push(displayDir(dir));
        roots.value = lines.join('\n');
        el.settingsForm.elements.index_enabled.checked = true;
      } catch (err) {
        toast(String(err));
      }
    };
    el.indexRebuild.onclick = async () => {
      await backend.invoke('rebuild_index').catch(() => {});
      toast('正在重新建立索引，期间仍可使用现有索引搜索');
      pollIndexStatus();
    };
    bindShortcutRecorder();
    // 用快捷键或菜单栏图标呼出窗口时：聚焦并选中搜索框，直接输入就是新的搜索。
    backend.listen('searcher://shown', () => {
      if (el.settings.hidden) {
        el.query.focus();
        el.query.select();
      }
      refreshResults();
    });
    backend.listen('searcher://open-settings', () => {
      if (el.settings.hidden) openSettings();
    });
    el.historyClear.onclick = () => {
      state.history = [];
      writeJson(HISTORY_KEY, state.history);
      el.historySummary.textContent = '已清除';
    };

    el.presetHome.onclick = () => setRoots(state.info.home ? [state.info.home] : []);
    el.presetAll.onclick = () => setRoots(state.info.localRoots);

    el.bannerOpen.onclick = openPrivacySettings;
    el.bannerClose.onclick = () => {
      el.banner.hidden = true;
      saveSettings({ bannerDismissed: true });
    };

    el.cancelBtn.onclick = cancelSearch;
    el.warnBtn.onclick = () => {
      el.warnPanel.hidden = !el.warnPanel.hidden;
      if (!el.warnPanel.hidden) renderWarnings();
    };
    el.warnClose.onclick = () => (el.warnPanel.hidden = true);

    el.header.onclick = (e) => {
      const cell = e.target.closest('[data-sort]');
      if (cell) setSort(cell.dataset.sort);
    };

    el.viewport.addEventListener('scroll', () => {
      hideMenu();
      renderRows();
    });
    new ResizeObserver(() => renderRows()).observe(el.viewport);

    const rowIndex = (e) => {
      const row = e.target.closest('.rows .row');
      return row ? Number(row.dataset.index) : -1;
    };
    el.rows.addEventListener('mousedown', (e) => {
      const i = rowIndex(e);
      if (i >= 0) select(i, { scroll: false });
    });
    el.rows.addEventListener('dblclick', (e) => {
      const i = rowIndex(e);
      if (i >= 0) openItem(state.view[i]);
    });
    el.rows.addEventListener('contextmenu', (e) => {
      const i = rowIndex(e);
      if (i < 0) return;
      e.preventDefault();
      select(i, { scroll: false });
      showMenu(e.clientX, e.clientY, state.view[i]);
    });

    // 列表“激活”样式：点了列表或用方向键操作时，选中行显示为强调色。
    document.addEventListener('mousedown', (e) => {
      if (!el.menu.contains(e.target) && !(el.menu._owner && el.menu._owner.contains(e.target))) hideMenu();
      el.app.classList.toggle('list-active', !!e.target.closest('.rows'));
    });

    document.addEventListener('contextmenu', (e) => {
      // 输入框保留系统菜单（复制、粘贴）；其他地方不显示浏览器默认菜单。
      if (!e.target.closest('input, textarea')) e.preventDefault();
    });

    document.addEventListener('keydown', onKeyDown);
  }

  function onKeyDown(e) {
    const mod = modKey(e);
    const key = e.key;

    if (!el.settings.hidden) {
      if (key === 'Escape') closeSettings();
      return; // 对话框打开时其他快捷键不生效
    }
    if (mod && key === ',') {
      e.preventDefault();
      openSettings();
      return;
    }
    if (mod && !e.shiftKey && key.toLowerCase() === 'f') {
      e.preventDefault();
      el.query.focus();
      el.query.select();
      return;
    }
    if (key === 'Escape') {
      if (!el.menu.hidden) hideMenu();
      else if (!el.warnPanel.hidden) el.warnPanel.hidden = true;
      else if (state.running) cancelSearch();
      else if (document.activeElement === el.query && state.settings?.general.resident) {
        // 常驻时：焦点已经在搜索框里再按 Esc，隐藏窗口（像 Spotlight 一样）。
        backend.invoke('hide_window').catch(() => {});
      } else {
        el.query.focus();
        el.query.select();
      }
      return;
    }
    if (!el.menu.hidden) return;
    // 在筛选面板的输入框里，方向键和回车保持输入框自己的行为。
    const t = e.target;
    if (t !== el.query && t.closest && t.closest('input, select, textarea')) return;

    const page = Math.max(1, Math.floor(el.viewport.clientHeight / ROW_H) - 1);
    const moves = { ArrowDown: 1, ArrowUp: -1, PageDown: page, PageUp: -page };
    if (key in moves && !e.altKey && !mod) {
      e.preventDefault();
      el.app.classList.add('list-active');
      select(state.selected < 0 ? 0 : state.selected + moves[key]);
      return;
    }
    if ((key === 'Home' || key === 'End') && document.activeElement !== el.query) {
      e.preventDefault();
      select(key === 'Home' ? 0 : state.view.length - 1);
      return;
    }
    if (key === 'Enter') {
      e.preventDefault();
      if (state.selected < 0) {
        if (state.view.length > 0) select(0);
        return;
      }
      if (mod) revealItem();
      else openItem();
      return;
    }
    if (mod && e.shiftKey && key.toLowerCase() === 'c') {
      e.preventDefault();
      const item = selectedItem();
      if (item) copyText(item.path, '已复制路径');
    }
  }

  function setRoots(roots) {
    state.roots = [...new Set(roots)];
    saveSettings();
    renderScope();
    scheduleSearch(0);
  }

  // ---------------------------------------------------------------------------
  // 格式化与小工具
  // ---------------------------------------------------------------------------
  function h(tag, text, className) {
    const n = document.createElement(tag);
    if (text != null) n.textContent = text;
    if (className) n.className = className;
    return n;
  }

  const numFmt = new Intl.NumberFormat('zh-CN');
  const fmtNum = (n) => numFmt.format(n);
  const fmtSecs = (ms) => (ms < 1000 ? `${Math.max(1, Math.round(ms))} 毫秒` : `${(ms / 1000).toFixed(ms < 10000 ? 2 : 1)} 秒`);

  function formatSize(bytes) {
    if (bytes == null) return '';
    if (bytes < 1024) return `${bytes} B`;
    const units = ['KB', 'MB', 'GB', 'TB'];
    let v = bytes;
    let u = -1;
    do {
      v /= 1024;
      u++;
    } while (v >= 1024 && u < units.length - 1);
    return `${v.toFixed(v < 10 ? 1 : 0)} ${units[u]}`;
  }

  const pad = (n) => String(n).padStart(2, '0');
  function formatTime(ms) {
    if (ms == null) return '';
    const d = new Date(ms);
    return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
  }

  function displayDir(dir) {
    const home = state.info.home;
    if (home && state.info.platform !== 'windows') {
      if (dir === home) return '~';
      if (dir.startsWith(`${home}/`)) return `~${dir.slice(home.length)}`;
    }
    return dir;
  }

  function rootLabel(root) {
    if (root === state.info.home) return state.info.platform === 'windows' ? `主目录（${root}）` : '主目录 ~';
    if (root === '/') return '/（整个磁盘）';
    if (/^[A-Za-z]:\\?$/.test(root)) return `${root.slice(0, 2)} 盘`;
    return displayDir(root);
  }

  let toastTimer = 0;
  function toast(message, ms = 1800) {
    el.toast.textContent = message;
    el.toast.hidden = false;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => (el.toast.hidden = true), ms);
  }

  // ---------------------------------------------------------------------------
  // 启动
  // ---------------------------------------------------------------------------
  async function init() {
    const saved = loadSettings();
    try {
      state.info = await backend.invoke('app_info');
    } catch (err) {
      toast(String(err));
    }
    try {
      const info = await backend.invoke('get_settings');
      state.settings = info.settings;
      state.settingsPath = info.path;
      writeJson(THEME_KEY, info.settings.ui.theme);
      applyTheme(info.settings.ui.theme);
      if (info.error) toast(info.error, 6000);
    } catch (err) {
      toast(String(err));
    }
    if (state.roots.length === 0 && state.info.home) state.roots = [state.info.home];
    document.documentElement.dataset.platform = state.info.platform;
    el.banner.hidden = !(isMac() && state.info.fullDiskAccess === false && !saved.bannerDismissed);

    bindEvents();
    renderScope();
    renderOptions();
    renderFilters();
    renderAll();
    el.query.focus();
  }

  init();
})();
