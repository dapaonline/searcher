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

  function startSearch({ request, searchId, onEvent }) {
    cancel();
    const matchers = terms(request.text, request.regex, request.caseSensitive);
    const started = performance.now();
    const job = { cancelled: false, timer: 0 };
    current = job;
    let i = 0;
    let hits = 0;
    let warnings = 0;
    const step = () => {
      if (job.cancelled) return finish(true);
      const batch = [];
      const end = Math.min(entries.length, i + 4000);
      for (; i < end; i++) {
        const e = entries[i];
        if (request.kind !== 'any' && e.kind !== request.kind) continue;
        if (matchers.every((m) => m(e.name))) batch.push(e);
      }
      hits += batch.length;
      if (batch.length) onEvent.onmessage({ type: 'hits', searchId, hits: batch });
      onEvent.onmessage({ type: 'progress', searchId, entries: i, dirs: Math.floor(i / 8), hits, elapsedMs: performance.now() - started });
      if (i === 4000 && platform === 'macos') {
        for (const d of ['Library/Mail', 'Library/Safari', 'Library/Messages']) {
          warnings++;
          onEvent.onmessage({ type: 'warning', searchId, path: `${home}/${d}`, message: '没有访问权限（Operation not permitted (os error 1)）', permission: true });
        }
      }
      if (i >= entries.length) return finish(false);
      job.timer = setTimeout(step, 25);
    };
    const finish = (cancelled) => {
      onEvent.onmessage({ type: 'done', searchId, hits, entries: i, warnings, elapsedMs: performance.now() - started, cancelled, truncated: false });
    };
    job.timer = setTimeout(step, 10);
  }

  function cancel() {
    if (current) {
      current.cancelled = true;
    }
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
  };

  window.SearcherMock = {
    Channel,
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
