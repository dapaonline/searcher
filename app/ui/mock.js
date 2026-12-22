// 模拟后端：只在不运行于 Tauri 中时启用（直接用浏览器打开 index.html 预览界面）。
// 可用的 URL 参数：?n=200000 生成的条目数；?platform=windows；?fda=1 假装已有完全磁盘访问权限。
'use strict';

(() => {
  if (window.__TAURI__) return;

  const params = new URLSearchParams(location.search);
  const platform = params.get('platform') === 'windows' ? 'windows' : 'macos';
  const sep = platform === 'windows' ? '\\' : '/';
  const home = platform === 'windows' ? 'C:\\Users\\demo' : '/Users/demo';
  const total = Number(params.get('n')) || 20000;

  // 用固定种子生成可重复的假数据。
  let seed = 42;
  const rand = () => {
    // mulberry32
    seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  const pick = (a) => a[Math.floor(rand() * a.length)];
  const dirs = ['Documents', 'Desktop', 'Downloads', 'Pictures', 'projects', 'Music', '工作', '项目资料'];
  const subs = ['2024', '2025', '2026', 'archive', 'reports', 'src', 'node_modules', '合同', '照片', 'notes'];
  const words = ['report', 'Annual-Report', '年度报告', '会议纪要', 'invoice', 'IMG_', 'budget', 'readme', 'main', '草稿', 'résumé', 'design', 'test', 'data'];
  const exts = ['pdf', 'docx', 'xlsx', 'jpg', 'heic', 'png', 'txt', 'md', 'rs', 'js', 'zip', 'mp4'];

  const entries = [];
  for (let i = 0; i < total; i++) {
    const isDir = rand() < 0.12;
    const name = isDir
      ? `${pick(words)}${rand() < 0.5 ? '' : ` ${Math.floor(rand() * 100)}`}`
      : `${pick(words)}${pick(['', '-', '_'])}${Math.floor(rand() * 10000)}.${pick(exts)}`;
    const parent = [home, pick(dirs), pick(subs), ...(rand() < 0.4 ? [pick(subs)] : [])].join(sep);
    entries.push({
      path: parent + sep + name,
      name,
      parent,
      kind: isDir ? 'dir' : 'file',
      size: isDir ? null : Math.floor(rand() ** 3 * 50_000_000),
      modified: Date.now() - Math.floor(rand() * 400 * 86400_000),
    });
  }

  let current = null;

  class Channel {
    constructor() {
      this.onmessage = () => {};
    }
  }

  // 简化版的筛选语法（只用于预览）：ext:、type:、size:（>/< 数字+K/M/G）、modified:（>/< 天数 d）。
  // 其他筛选写法（in:、path:、日期区间等）在预览里忽略。
  const SIZE_UNITS = { '': 1, k: 1024, m: 1024 ** 2, g: 1024 ** 3, t: 1024 ** 4 };
  function sizeFilter(v) {
    const m = /^([<>]?)=?\s*(\d+(?:\.\d+)?)\s*([kmgt]?)i?b?$/i.exec(v.trim());
    if (!m) throw `无法解析大小 \`${v}\`（预览只支持 >10MB、<1KB 这类写法）`;
    const n = Number(m[2]) * SIZE_UNITS[m[3].toLowerCase()];
    return (e) => e.kind === 'file' && (m[1] === '<' ? e.size < n : m[1] === '>' ? e.size > n : e.size === n);
  }
  function timeFilter(v) {
    const m = /^([<>]?)\s*(\d+)\s*([dwy])$/i.exec(v.trim());
    if (!m) throw `无法解析时间 \`${v}\`（预览只支持 <7d、>1y 这类写法）`;
    const ms = Number(m[2]) * { d: 1, w: 7, y: 365 }[m[3].toLowerCase()] * 86400_000;
    return (e) => (m[1] === '>' ? Date.now() - e.modified > ms : Date.now() - e.modified <= ms);
  }
  const extFilter = (v) => {
    const list = v.split(/[,，;\s]+/).map((x) => x.replace(/^\./, '').toLowerCase()).filter(Boolean);
    return list.length ? (e) => list.some((x) => e.name.toLowerCase().endsWith(`.${x}`)) : null;
  };

  /** 拆出筛选条件，返回 { text: 剩下的关键字, filters: { ext, type, size, modified } }。 */
  function splitFilters(text) {
    const filters = {};
    const rest = [];
    for (const t of text.trim().split(/\s+/).filter(Boolean)) {
      const m = /^(type|ext|size|modified|mtime|in|path|re):(.*)$/i.exec(t);
      if (!m) rest.push(t);
      else if (m[2]) filters[m[1].toLowerCase().replace('mtime', 'modified')] = m[2];
    }
    return { text: rest.join(' '), filters };
  }

  function terms(text, regex, caseSensitive) {
    if (regex) {
      try {
        const re = new RegExp(text, caseSensitive ? '' : 'i');
        return [(n) => re.test(n)];
      } catch (e) {
        throw `无效的正则表达式 \`${text}\`：${e.message}`;
      }
    }
    return text
      .trim()
      .split(/\s+/)
      .filter(Boolean)
      .map((t) => {
        const neg = t.startsWith('-') && t.length > 1;
        const body = neg ? t.slice(1) : t;
        const sensitive = caseSensitive || body !== body.toLowerCase();
        let test;
        if (/[*?]/.test(body)) {
          const re = new RegExp(`^${body.replace(/[.+^${}()|\\]/g, '\\$&').replace(/\*/g, '.*').replace(/\?/g, '.')}$`, sensitive ? '' : 'i');
          test = (n) => re.test(n);
        } else {
          const needle = sensitive ? body : body.toLowerCase();
          test = (n) => (sensitive ? n : n.toLowerCase()).includes(needle);
        }
        return neg ? (n) => !test(n) : test;
      });
  }

  /** 简化版的相关度分数（规则同 Matcher::score）：匹配质量 > 深度浅 > 名称短。 */
  function scorer(text, regex, caseSensitive) {
    const needles = regex
      ? []
      : text
          .trim()
          .split(/\s+/)
          .filter((t) => t && !t.startsWith('-') && !/[*?]/.test(t))
          .map((t) => ({ t: caseSensitive || t !== t.toLowerCase() ? t : t.toLowerCase(), fold: !(caseSensitive || t !== t.toLowerCase()) }));
    const baseDepth = home.split(sep).length;
    return (e) => {
      let q = 0;
      for (const { t, fold } of needles) {
        const n = fold ? e.name.toLowerCase() : e.name;
        const dot = n.lastIndexOf('.');
        const pos = n.indexOf(t);
        if (pos < 0) continue;
        if (n === t) q += 5;
        else if (dot > 0 && n.slice(0, dot) === t) q += 4;
        else if (pos === 0) q += 3;
        else if (/[^\p{L}\p{N}]/u.test(n[pos - 1]) || (/[a-z]/.test(e.name[pos - 1]) && /[A-Z]/.test(e.name[pos]))) q += 2;
        else q += 1;
      }
      const depth = e.path.split(sep).length - baseDepth;
      return q * 65536 + (255 - Math.min(depth, 255)) * 256 + (255 - Math.min([...e.name].length, 255));
    };
  }

  function startSearch({ request, searchId, onEvent }) {
    cancel();
    const parsed = request.regex ? { text: request.text, filters: {} } : splitFilters(request.text);
    const f = parsed.filters;
    const matchers = terms(parsed.text, request.regex, request.caseSensitive);
    const score = scorer(parsed.text, request.regex, request.caseSensitive);
    const kind = { file: 'file', f: 'file', dir: 'dir', d: 'dir', 文件: 'file', 文件夹: 'dir' }[f.type] || request.kind;
    const checks = [
      extFilter(f.ext ?? request.extensions ?? ''),
      (f.size ?? request.size) ? sizeFilter(f.size ?? request.size) : null,
      (f.modified ?? request.modified) ? timeFilter(f.modified ?? request.modified) : null,
      request.maxDepth ? (e) => e.path.split(sep).length - home.split(sep).length <= request.maxDepth : null,
    ].filter(Boolean);
    const started = performance.now();
    // 模拟索引：所有搜索目录都被就绪的索引覆盖时一次出全部结果。
    const indexed = indexCovers(request.roots);
    const chunk = indexed ? entries.length : 4000;
    const job = { cancelled: false, timer: 0 };
    current = job;
    let i = 0;
    let hits = 0;
    let warnings = 0;
    const step = () => {
      if (job.cancelled) return finish(true);
      const batch = [];
      const end = Math.min(entries.length, i + chunk);
      for (; i < end; i++) {
        const e = entries[i];
        if (kind !== 'any' && e.kind !== kind) continue;
        if (matchers.every((m) => m(e.name)) && checks.every((c) => c(e))) batch.push({ ...e, score: score(e) });
      }
      hits += batch.length;
      if (batch.length) onEvent.onmessage({ type: 'hits', searchId, hits: batch });
      onEvent.onmessage({ type: 'progress', searchId, entries: i, dirs: Math.floor(i / 8), hits, elapsedMs: performance.now() - started });
      if (i >= 4000 && warnings === 0 && platform === 'macos') {
        for (const d of ['Library/Mail', 'Library/Safari', 'Library/Messages']) {
          warnings++;
          onEvent.onmessage({ type: 'warning', searchId, path: `${home}/${d}`, message: '没有访问权限（Operation not permitted (os error 1)）', permission: true });
        }
      }
      if (i >= entries.length) return finish(false);
      job.timer = setTimeout(step, 25);
    };
    const finish = (cancelled) => {
      const roots = request.roots.length;
      onEvent.onmessage({
        type: 'done', searchId, hits, entries: i, warnings, elapsedMs: performance.now() - started, cancelled, truncated: false,
        indexedRoots: indexed ? roots : 0,
        pendingRoots: !indexed && mockIndex.enabled && mockIndex.phase !== 'ready' ? roots : 0,
      });
    };
    job.timer = setTimeout(step, 10);
  }

  function cancel() {
    if (current) {
      current.cancelled = true;
    }
  }

  const SETTINGS_KEY = 'searcher.mock.config';
  const defaultSettings = () => ({
    general: { resident: true, shortcut: 'Alt+Space', launch_at_login: false },
    search: { follow_symlinks: false, same_file_system: false, use_default_excludes: true, excludes: [], max_results: 100000, threads: 0, pinyin: true },
    index: { enabled: true, roots: ['~'] },
    ui: { theme: 'system' },
  });
  const loadMockSettings = () => {
    try {
      const saved = JSON.parse(localStorage.getItem(SETTINGS_KEY)) || {};
      const d = defaultSettings();
      return { ...d, ...saved, general: { ...d.general, ...saved.general }, search: { ...d.search, ...saved.search } };
    } catch {
      return defaultSettings();
    }
  };

  // 模拟的索引状态：保存设置后"建立"约 3 秒。
  const mockIndex = { enabled: false, roots: [], phase: 'ready', started: 0, updated: Date.now() };
  const expand = (r) => (r === '~' ? home : r.startsWith('~/') ? home + r.slice(1) : r);
  {
    // 预览页刷新后沿用上次的索引设置，并视为已就绪。
    const saved = loadMockSettings();
    mockIndex.enabled = saved.index.enabled;
    mockIndex.roots = saved.index.roots.map(expand);
  }
  function configureIndex(settings) {
    mockIndex.enabled = settings.index.enabled;
    mockIndex.roots = settings.index.roots.map(expand);
    mockIndex.phase = 'building';
    mockIndex.started = Date.now();
  }
  function tickIndex() {
    if (mockIndex.phase !== 'ready' && Date.now() - mockIndex.started > 3000) {
      mockIndex.phase = 'ready';
      mockIndex.updated = Date.now();
    }
  }
  function indexCovers(roots) {
    tickIndex();
    return mockIndex.enabled && mockIndex.phase === 'ready' && roots.length > 0 &&
      roots.every((r) => mockIndex.roots.some((ir) => r === ir || r.startsWith(ir + sep)));
  }

  const commands = {
    app_info: () => ({ platform, home, localRoots: platform === 'windows' ? ['C:\\', 'D:\\'] : ['/'], fullDiskAccess: params.get('fda') === '1', version: 'mock' }),
    start_search: (args) => startSearch(args),
    cancel_search: () => cancel(),
    open_path: ({ path }) => console.log('[mock] 打开', path),
    reveal_path: ({ path }) => console.log('[mock] 定位', path),
    copy_text: ({ text }) => console.log('[mock] 复制', text),
    pick_folder: () => `${home}${sep}Documents`,
    open_privacy_settings: () => console.log('[mock] 打开隐私设置'),
    get_settings: () => ({
      settings: loadMockSettings(),
      path: platform === 'windows' ? `${home}\\AppData\\Roaming\\com.dapaonline.searcher\\config.toml` : `${home}/Library/Application Support/com.dapaonline.searcher/config.toml`,
      error: null,
    }),
    save_settings: ({ settings }) => {
      const s = settings.search;
      if (!(s.max_results >= 100 && s.max_results <= 1000000)) throw '最多结果数应在 100 到 1000000 之间';
      if (!(s.threads >= 0 && s.threads <= 256)) throw '线程数应在 0 到 256 之间（0 表示自动）';
      s.excludes = s.excludes.map((e) => e.trim()).filter(Boolean);
      settings.index.roots = [...new Set(settings.index.roots.map((r) => r.trim()).filter(Boolean))];
      if (settings.index.enabled && settings.index.roots.length === 0) throw '启用索引时至少需要一个文件夹';
      const g = settings.general;
      g.shortcut = g.shortcut.trim();
      if (g.shortcut && g.shortcut.split('+').length < 2 && !/^F\d+$/.test(g.shortcut)) throw `快捷键 ${g.shortcut} 至少要包含一个修改键（⌘ / Ctrl、⌥ / Alt、⇧、⌃）`;
      if (g.launch_at_login && !g.resident) throw '“登录时自动启动”需要同时开启“关闭窗口后常驻”';
      localStorage.setItem(SETTINGS_KEY, JSON.stringify(settings));
      configureIndex(settings);
      return settings;
    },
    index_status: () => {
      tickIndex();
      if (!mockIndex.enabled) return [];
      const elapsed = Date.now() - mockIndex.started;
      return mockIndex.roots.map((root) => ({
        root, phase: mockIndex.phase, entries: mockIndex.phase === 'ready' ? entries.length : 0,
        scanned: Math.min(entries.length, Math.floor(elapsed * 15)), updated: mockIndex.updated, unreadable: platform === 'macos' ? 3 : 0, error: null, watchError: null,
      }));
    },
    hide_window: () => console.log('[mock] 隐藏窗口'),
    rebuild_index: () => {
      mockIndex.phase = 'verifying';
      mockIndex.started = Date.now();
    },
    export_results: ({ format, rows }) => {
      console.log(`[mock] 导出 ${rows.length} 项为 ${format}`, rows.slice(0, 3));
      return `${home}${sep}Downloads${sep}searcher-mock.${format}`;
    },
  };

  const listeners = [];
  window.SearcherMock = {
    Channel,
    listen: (name, handler) => {
      listeners.push({ name, handler });
      return Promise.resolve(() => {});
    },
    // 预览时在控制台里模拟后端事件和文件变化，例如 SearcherMock.emit('searcher://shown')。
    emit: (name, payload) => listeners.filter((l) => l.name === name).forEach((l) => l.handler({ payload })),
    entries,
    invoke: (cmd, args) =>
      new Promise((resolve, reject) => {
        try {
          resolve(commands[cmd](args || {}));
        } catch (e) {
          reject(e);
        }
      }),
  };
})();
