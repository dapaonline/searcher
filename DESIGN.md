# Searcher：跨平台文件 / 文件夹查找工具 设计方案

| 项目 | 内容 |
| --- | --- |
| 版本 | v0.1（草案） |
| 日期 | 2026-12-16 |
| 目标平台 | Windows 10/11（x64、arm64），macOS 12+（Apple Silicon、Intel） |
| 状态 | 待确认，见文末「待确认问题」 |

---

## 1. 背景与目标

系统自带的搜索（Windows 资源管理器搜索、macOS Spotlight）存在几个痛点：

- 结果不可控：会跳过隐藏目录、系统目录、被排除的目录，经常"明明有却搜不到"；
- 速度不稳定：Windows 未建索引的位置搜索很慢；
- 两个平台的用法和能力不一致，缺少统一的高级筛选（正则、大小、时间、排除规则）。

**目标**：做一个在 Windows 和 macOS 上行为一致、快速、结果可预期的文件 / 文件夹查找工具。

- 一套核心代码，两个平台都能编译运行；
- 支持按名称（子串 / 通配符 / 正则）查找文件或文件夹，并按类型、大小、时间等筛选；
- 边搜边出结果，随时可取消，界面不卡顿；
- 同时提供 **GUI**（日常使用）和 **CLI**（脚本、终端用户）。

---

## 2. 需求

### 2.1 功能需求

| 编号 | 功能 | 说明 | 优先级 |
| --- | --- | --- | --- |
| F1 | 按名称查找 | 子串匹配（默认）、通配符 `*` `?`、正则表达式；多个关键字取"与" | P0 |
| F2 | 类型筛选 | 全部 / 仅文件 / 仅文件夹 | P0 |
| F3 | 搜索范围 | 一个或多个目录；默认用户主目录；可选"所有本地磁盘" | P0 |
| F4 | 大小写 | 智能大小写（默认：关键字全小写则不区分，含大写则区分）/ 强制区分 / 强制不区分 | P0 |
| F5 | 排除规则 | 排除目录或通配模式；内置各平台默认排除列表 | P0 |
| F6 | 隐藏文件 | 默认不搜索隐藏项，可开启 | P0 |
| F7 | 流式结果 | 边搜边显示，可随时取消；显示扫描进度 | P0 |
| F8 | 结果操作 | 打开、在 Finder / 资源管理器中显示、复制路径 | P0（GUI） |
| F9 | 扩展名筛选 | 例：`ext:pdf,docx` | P1 |
| F10 | 大小筛选 | 例：`size:>10MB`、`size:1KB..1MB` | P1 |
| F11 | 时间筛选 | 按修改时间：最近 N 天 / 日期区间 | P1 |
| F12 | 深度与链接 | 最大深度；是否跟随符号链接；是否跨文件系统 | P1 |
| F13 | 排序 | 按名称 / 路径 / 大小 / 修改时间；默认按相关度 | P1 |
| F14 | 导出 | 结果导出为 CSV / JSON；CLI 支持 `--json` | P1 |
| F15 | 历史与常用范围 | 搜索历史、收藏的搜索目录 | P1 |
| F16 | 索引即时搜索 | 后台建立索引 + 监听文件变化，输入即出结果 | P2 |
| F17 | 内容搜索 | 匹配文本文件内容 | P2 |
| F18 | 拼音匹配 | 中文文件名支持全拼 / 首字母匹配（已实现，见 §5.3） | P2 |
| F19 | 全局快捷键 / 托盘 | 随时唤起搜索窗口 | P2 |

### 2.2 非功能需求

| 类别 | 要求 |
| --- | --- |
| 性能 | 首个结果 < 100 ms；SSD 上 100 万条目的目录树完整扫描：热缓存 < 5 s，冷缓存 < 30 s；索引模式下百万条目查询 < 100 ms |
| 响应性 | GUI 主线程永不阻塞；取消操作 < 200 ms 生效 |
| 资源 | 实时模式内存 < 200 MB（含 10 万条结果）；索引模式每百万条目约 60–100 MB |
| 健壮性 | 无权限目录、损坏的链接、超长路径、符号链接循环都不能导致崩溃或卡死，只记为警告 |
| 一致性 | 同一查询在两个平台上语义一致（大小写、Unicode、隐藏规则有明确定义） |
| 可移植 | 平台相关代码集中在平台抽象层，核心逻辑零 `#[cfg]` |

### 2.3 不做什么（Non-goals）

- 不做文件管理（重命名、移动、删除），只做"找"和"打开 / 定位"；
- 不做远程 / 云盘 API 搜索（本地挂载的同步目录按普通目录处理）；
- 第一版不依赖系统索引（Spotlight / Windows Search），原因见 3.2。

---

## 3. 关键技术决策

### 3.1 产品形态：核心库 + CLI + GUI

把搜索能力做成一个独立的核心库，CLI 和 GUI 都只是它的"壳"：

- 核心逻辑只写一次，CLI 先做出来就能验证正确性和性能；
- CLI 天然适合写自动化测试和性能基准；
- GUI 可以在 CLI 稳定后再做，风险分散。

### 3.2 搜索策略

| 策略 | 原理 | 优点 | 缺点 |
| --- | --- | --- | --- |
| A. 实时遍历 | 每次搜索时并行遍历目录树 | 实现简单、结果永远最新、无常驻进程 | 全盘搜索要几秒到几十秒 |
| B. 自建索引 | 预先扫描建索引，监听文件变化增量更新 | 查询毫秒级，可"输入即搜" | 实现复杂；需常驻后台；首次建索引耗时；可能与磁盘短暂不一致 |
| C. 系统索引 | 调用 Spotlight（`mdfind` / `NSMetadataQuery`）、Windows Search（OLE DB） | 不用自己维护索引 | 覆盖范围不可控（隐藏、系统、被排除目录搜不到）；用户可能关闭索引服务；两平台 API 和行为差异大 |

**结论**：分阶段实现。

1. **阶段一：A（实时遍历）**。指定目录搜索的绝大多数场景已经够快，先把查询模型、匹配、筛选、界面做扎实。
2. **阶段二：A + B**。对用户配置的常用范围建立索引；被索引覆盖的范围走索引，其余范围仍走实时遍历。两者共用同一个查询模型和匹配器。
3. C 不作为主路径，以后可作为可选的"加速源"。

### 3.3 技术栈选型

| 方案 | 遍历性能 | 安装包体积 | 开发难度 | 评价 |
| --- | --- | --- | --- | --- |
| **Rust + Tauri 2** | 极高 | 小（约 5–15 MB） | 较高 | **推荐** |
| Go + Wails | 高 | 小（约 10–20 MB） | 中 | 备选：不熟 Rust 时首选 |
| C# (.NET) + Avalonia | 高 | 中（自包含约 30–60 MB） | 中 | 备选：熟悉 .NET 时 |
| Python + PySide6 | 中 | 大（约 50–100 MB） | 低 | 适合快速做原型，不适合全盘搜索 |
| Electron + Node.js | 中 | 大（100 MB+） | 低 | 不推荐：体积和内存开销大 |

**推荐 Rust + Tauri 2**，理由：

- 文件遍历和匹配是 CPU + IO 密集型工作，Rust 无 GC、多线程安全，性能上限最高；
- 生态成熟，可直接复用知名命令行搜索工具（ripgrep、fd）背后的库：
  - `ignore`：并行目录遍历，内置隐藏文件判断、符号链接循环检测、子树剪枝；
  - `globset` / `regex`：通配符和正则匹配；
  - `memchr`：高速子串查找；
  - `notify`：跨平台文件变化监听（macOS FSEvents、Windows ReadDirectoryChangesW）；
  - `rayon`：数据并行（索引查询）；
  - `clap`：CLI 参数解析；
  - `unicode-normalization`：Unicode 规范化（macOS 文件名需要）；
  - `directories`：各平台配置 / 缓存目录；
  - `tracing`：日志。
- Tauri 2 使用系统 WebView（macOS 的 WKWebView、Windows 的 WebView2），安装包小；自带打包、签名、自动更新工具链；
- CLI 可编译成单个无依赖的可执行文件。

GUI 前端：~~TypeScript + Svelte~~ → **原生 HTML / CSS / JavaScript，无构建步骤**（M2 实施时调整）。理由：界面规模小（搜索框、筛选、列表、状态栏），原生 JS 足够；不引入 Node.js / npm 工具链，`cargo run` 即可启动，CI 只需 Rust。结果列表为自写的虚拟滚动（DOM 中只保留可见的几十行）：实测 10.7 万条结果时滚动约 1 ms/次，按名称排序约 210 ms。界面变复杂后可再迁移到 Svelte，Rust 侧不受影响（M3 加入筛选面板、设置页后仍用原生 JS，`app.js` 约 1200 行）。

> 如果对 Rust 不熟，换成 Go + Wails，整体架构和模块划分不变。

---

## 4. 总体架构

```
   [GUI: Tauri + TypeScript]          [CLI: clap]
             │  Tauri command / Channel      │  直接函数调用
             └───────────────┬───────────────┘
                             ▼
        应用服务层  SearchService
          - 搜索会话：启动 / 取消 / 输入防抖
          - 结果批量聚合、进度统计
          - 配置、搜索历史
                             │
                             ▼
        核心引擎  searcher-core
          - QueryParser → SearchQuery（查询模型）
          - Matcher（名称匹配 + 过滤器链）
          - LiveScanner（并行实时遍历，阶段一）
          - IndexEngine（内存索引 + 快照 + 文件监听，阶段二）
                             │
                             ▼
        平台抽象层  platform（按 target_os 条件编译）
          - 根目录枚举、默认排除列表、隐藏判断
          - 打开文件、在文件管理器中显示
          - 卷类型（本地 / 网络 / 可移动）、权限检测
```

### 一次搜索的数据流

1. 用户输入 → 防抖 150 ms → `QueryParser` 解析为 `SearchQuery`；
2. `SearchService` 取消上一个会话，创建新会话（会话 id + 取消标志）；
3. 判断搜索范围：已被索引覆盖 → `IndexEngine`；否则 → `LiveScanner`；
4. 扫描线程：读目录 → 排除规则剪枝 → 只用文件名做名称匹配（不 stat）→ 需要时再读元数据做大小 / 时间过滤 → 命中项发入通道；
5. 聚合线程：每 50 ms 或攒满 500 条打包推送一次结果；每 200 ms 推送一次进度；
6. 扫描完成 / 被取消 / 达到结果上限 → 推送 `Done`（含统计信息）。

---

## 5. 核心模块设计

### 5.1 查询模型

```rust
pub struct SearchQuery {
    pub terms: Vec<Term>,               // 多个关键字，全部满足才算命中
    pub match_target: MatchTarget,      // Name（默认）| FullPath
    pub kind: KindFilter,               // Any | File | Dir
    pub roots: Vec<PathBuf>,
    pub excludes: GlobSet,
    pub include_hidden: bool,
    pub follow_symlinks: bool,
    pub same_file_system: bool,         // 不跨越挂载点
    pub max_depth: Option<usize>,
    pub extensions: Option<HashSet<String>>,   // 小写、不含点
    pub size: Option<SizeRange>,
    pub modified: Option<TimeRange>,
    pub limit: Option<usize>,
}

pub struct Term {
    pub kind: TermKind,                 // Substring | Glob | Regex（P2：Pinyin）
    pub negate: bool,                   // 以 - 开头表示排除
    pub case_sensitive: bool,           // 由智能大小写规则或用户设置决定
}

pub struct SearchHit {
    pub path: PathBuf,
    pub kind: EntryKind,                // File | Dir | Symlink
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
}

pub enum SearchEvent {
    Hits(Vec<SearchHit>),
    Progress { dirs: u64, entries: u64, current: PathBuf },
    Warning { path: PathBuf, reason: WarnKind },   // 无权限、读取失败、链接循环……
    Done(SearchStats),                             // 耗时、命中数、是否取消 / 截断
}
```

### 5.2 查询语法（GUI 搜索框与 CLI 共用）

GUI 里所有筛选既可以用控件设置，也可以直接写在搜索框里：

```
报告 2026 ext:pdf,docx size:>10MB modified:<7d type:file in:~/Documents -草稿
```

| 写法 | 含义 |
| --- | --- |
| `报告 2026` | 名称同时包含"报告"和"2026" |
| `"年度 报告"` | 引号内作为一个整体短语 |
| `-草稿` | 名称不包含"草稿" |
| `*.log`、`IMG_????.jpg` | 含 `*` `?` 时按通配符处理 |
| `re:^IMG_\d+\.heic$` | 正则表达式 |
| `type:file` / `type:dir` | 类型 |
| `ext:pdf,docx` | 扩展名 |
| `size:>10MB`、`size:1KB..1MB` | 大小 |
| `modified:<7d`、`modified:2026-01-01..2026-06-30` | 修改时间 |
| `in:~/Documents` | 搜索范围（可多个） |
| `path:` 前缀或关键字中含路径分隔符 | 对完整路径而不是文件名做匹配 |

实现（M3，`searcher-core/src/syntax.rs`）补充说明：

- 筛选名不区分大小写；不认识的 `xxx:` 按普通关键字处理（`C:`、`12:30` 不会报错）；值为空（正在输入 `ext:`）时忽略。
- 整个 token 用引号括起来按字面处理：`"ext:pdf"` 查找名称含 `ext:pdf` 的项。
- `re:` 和 `path:` 可以取反（`-path:node_modules`）；其他筛选条件取反会报错。
- 多个 `ext:` 合并，多个 `size:` / `modified:` 取交集，`in:` 可写多个。
- 与界面控件的关系：搜索框里写了的条件**覆盖**界面上的同类设置（类型按钮、筛选面板、范围标签），没写的沿用界面设置。
- 正则模式（`.*` 按钮）下整段文本作为一个正则，不解析筛选条件；需要正则加筛选时用 `re:` 前缀。

### 5.3 匹配器与过滤器链

过滤器按"便宜 → 昂贵"排序，尽早淘汰：

1. **排除规则**：命中则整棵子树跳过（目录级剪枝，收益最大）；
2. **隐藏判断**；
3. **类型**：使用目录项自带的文件类型，不需要额外 stat；
4. **扩展名**；
5. **名称匹配**：子串用 `memchr::memmem`，通配符用 `globset`，正则用 `regex`；
6. **大小 / 时间**：需要读取元数据，放在最后。

**拼音匹配**（`searcher-core/src/pinyin.rs`，`SearchQuery::pinyin`；图形界面默认开启，命令行用 `--pinyin`）：

- 数据来自 `pinyin` crate（mozillazg/rust-pinyin，MIT），含多音字；只用不带声调的读音，命令行程序因此大约增加 0.5 MB。
- 规则：每个汉字用它任一读音的非空前缀匹配（整个拼音、首字母、声母都行，可以混用），非汉字字符原样匹配，必须是名称里连续的一段；ü 写作 `v` 或 `u`，ê 写作 `e`。按"字 × 关键字位置"做带记忆的回溯，最坏是两者的乘积。
- 只用于名称上的子串关键字，且需要不区分大小写（智能大小写下全小写）、全是 ASCII 字母数字、至少两个字符、含字母；名称没有汉字时直接跳过。原样匹配不上时才尝试拼音；取反关键字同样按拼音判断（`-cg` 排除"草稿"）。
- 打分：原样匹配照常；只有拼音匹配上时，覆盖整个名称（或去扩展名部分）4、从开头 3、其他位置 1。
- 不预先把拼音存进索引：实测 2 万个全中文名称的目录里拼音查询 3.7 毫秒（普通子串 0.8 毫秒），主目录 32 万项里 3–5 毫秒，没必要增加索引体积。
- 界面高亮只针对原样出现的关键字，拼音匹配到的部分不高亮。

**相关度排序**（M5 之后加入，`Matcher::score`）：每条结果带一个分数，界面默认按分数从高到低排列，点表头改为按列排序，第三次点击恢复相关度。分数只取决于名称和相对搜索目录的深度（查索引和实时遍历算出的值相同），依次比较：

1. 名称关键字的匹配质量，多个关键字相加：名称完全相同 5（隐藏文件开头的 `.` 不计），去掉扩展名后相同 4，开头相同 3，从词的开头匹配 2（前一个字符不是字母数字，或 `camelCase` 的大写处），其他位置 1；取反、通配符、正则、路径关键字不计分；
2. 深度：越浅越靠前；
3. 名称长度：越短越靠前；同分时界面按路径排列。

结果超过上限时：查索引的搜索拿到全部匹配后留下分数最高的 N 条；实时遍历为了能提前停止，仍然留下最先找到的 N 条。没有用修改时间、打开次数等参与打分：实时遍历默认不读元数据，而打开次数需要额外记录。

**文本规范化规则**（保证两平台一致）：

- 文件名和关键字都先做 Unicode **NFC 规范化**再比较。macOS 的文件名可能以 NFD 形式存储（例如"é"、部分中日韩字符被分解存储），不规范化会导致"看起来一样却匹配不上"。只在名称含非 ASCII 字符时才做规范化，避免额外开销；
- 不区分大小写时使用 Unicode 小写折叠，而不是只处理 ASCII；
- 对完整路径做匹配时，统一把 `\` 视作 `/`，通配模式在两平台写法一致。

### 5.4 实时遍历器 LiveScanner

基于 `ignore::WalkBuilder` 的并行遍历：

- 线程数可配置。默认值：macOS 上为 min(CPU 核数, 4)，其他平台交给 `ignore` 自动决定。实测（M 系列 12 核，48.6 万条目，热缓存）：macOS 上多个线程同时读目录会在内核里争锁，3–4 个线程最快（约 1.3 秒，比 `find` 快约 33%），12 个线程反而退化到约 2.0 秒。Windows 上的最佳线程数待实测；
- 关闭 `.gitignore` 规则（通用文件搜索不应受其影响），作为可选项提供；
- `filter_entry` 中执行排除规则，实现子树剪枝；
- 默认不跟随符号链接；开启跟随时由库负责检测循环；
- 元数据懒加载：Windows 上目录枚举已带回大小和时间，代价很低；macOS 上需逐个 `lstat`，因此只在有大小 / 时间筛选，或对**已命中**的结果补充显示信息时才读取；
- 每处理一个目录项检查一次取消标志，被取消时立即退出。

### 5.5 结果流与取消

- 扫描线程 → 有界通道（容量 4096）→ 聚合线程 → 前端；
- 前端用 Tauri 2 的 `Channel` 接收批量结果，避免逐条 IPC；
- 输入时防抖，新搜索自动取消旧搜索；`Esc` 手动取消；
- GUI 内存中最多保留 10 万条结果（可配置），超出则停止并提示"结果过多，请缩小范围"。

### 5.6 索引引擎 IndexEngine（阶段二）

**数据结构**（内存）：

```rust
struct Index {
    names: Vec<u8>,          // 所有文件名（NFC + 小写）首尾相接的大缓冲区
    entries: Vec<Entry>,
}
struct Entry {
    name_off: u32, name_len: u16,
    parent: u32,             // 父目录在 entries 中的下标，用于还原完整路径
    flags: u8,               // 是否目录、是否隐藏……
    size: u64, mtime: i64,
}
```

- 查询：用 `rayon` 把 `entries` 分片并行扫描，对 `names` 做子串匹配；百万条目可在几十毫秒内完成，不需要倒排索引；
- 持久化：定期把索引序列化为二进制快照（带格式版本号）存到缓存目录，启动时直接加载，后台再做校验；
- 备选：如需复杂查询，可改用 SQLite + FTS5 trigram 分词器。

**增量更新**：

| 平台 | 机制 | 说明 |
| --- | --- | --- |
| macOS | FSEvents（经 `notify`） | 事件可能合并、只精确到目录 → 收到事件后重扫该目录（非递归）并比对差异；保存最后的事件 ID，下次启动可补回离线期间的变化 |
| Windows | ReadDirectoryChangesW（经 `notify`） | 缓冲区溢出时重扫对应根目录 |
| Windows（可选） | NTFS USN Journal | 全盘变化追踪最快，但读取需要管理员权限，作为可选增强 |

**一致性**：监听可能丢事件 → 定期后台校验；展示结果时懒验证，已不存在的条目置灰并从索引删除。

**M4 实现说明**（`crates/searcher-core/src/index/`）：

- 数据结构按上面的设计实现（名称缓冲区 + 每条目约 32 字节）；名称保存原样（不预先小写），查询时直接复用实时遍历的 `Matcher`，保证两种方式语义完全一致。测试里有一组 25 种查询的对照测试，逐条比较索引与实时遍历的结果。
- 条目按"父目录下标小于子条目"的顺序存放，查询时顺序走一遍就能算出每个条目相对搜索目录的深度、是否被隐藏目录挡住，因此索引里包含隐藏条目，"包含隐藏项"、最大深度、搜索子目录都在查询时处理。
- 索引按设置里的排除规则、符号链接、跨文件系统选项建立；这些设置与搜索不一致时（例如命令行传了不同的排除规则）不使用索引。搜索目录本身被排除时也改为实时遍历。
- 增量更新不依赖事件类型：对事件里的每个路径按磁盘当前状态修正（不存在就删除子树，不在索引里就从最近的已索引上级目录把整级加入，是目录就扫描子树）。事件先去抖 200 毫秒（最多攒 2 秒）；监听报告丢事件（`Rescan`）或一批超过 5 万个路径时重新完整扫描。删除只做标记，积累到四分之一以上再压缩。
- 一批事件常集中在同一个目录（解压、导入照片）。每批里每个目录只读一次磁盘、只建一次名称表（`update.rs` 的 `Batch`），耗时与文件数成正比：往一个目录放入 1.6 万个文件，索引 0.7 秒跟上（最初逐个重读目录要 41 秒并占满一个核心）。
- 快照为自定义二进制格式（带版本号、设置指纹、根目录校验），有变化时每小时和退出时保存（每次都要重写整个文件，34 万条目约 17 MB；启动时反正会重新扫描核对，常驻时不必频繁写盘）。**与设计的差异**：没有保存 FSEvents 事件 ID 来补回离线期间的变化，而是启动时先加载快照（立即可搜），同时在后台完整扫描一遍再替换；结果的懒验证也未实现，靠监听和启动时的重新扫描保证一致。
- 索引在图形界面进程内运行，没有单独的后台服务；开启"常驻"（默认开启）后关闭窗口只是隐藏，进程和索引继续运行，见 §8 `[general]` 与下方"常驻与快捷键"。命令行版本不使用索引。
- 实测（Apple Silicon，/System + /usr，56.9 万条目）：建立 2.7 秒，查询 2–44 毫秒（路径匹配最慢），实时遍历约 1.6 秒；峰值内存约 130 MB（含建立期间的临时数据）。

### 5.7 平台抽象层

```rust
pub trait Platform {
    fn default_roots() -> Vec<PathBuf>;          // Windows：所有本地固定磁盘；macOS：用户主目录
    fn default_excludes() -> Vec<PathBuf>;
    fn is_hidden(entry: &DirEntry) -> bool;
    fn volume_kind(path: &Path) -> VolumeKind;   // Local | Network | Removable
    fn open(path: &Path) -> Result<()>;          // 用默认程序打开
    fn reveal(path: &Path) -> Result<()>;        // 在 Finder / 资源管理器中选中
    fn check_permissions() -> PermissionStatus;  // macOS：是否有"完全磁盘访问权限"
}
```

实现放在 `platform/windows.rs`、`platform/macos.rs`，用 `#[cfg(target_os = "...")]` 选择。

---

## 6. 平台差异与注意事项

| 问题 | Windows | macOS | 处理方式 |
| --- | --- | --- | --- |
| 根目录 | 盘符 `C:\`、`D:\`，UNC 路径 `\\server\share` | 单一根 `/`，外接磁盘在 `/Volumes` | 平台层枚举本地磁盘；默认排除网络盘 |
| 路径分隔符 | `\`（也接受 `/`） | `/` | 内部用 `PathBuf`；路径匹配时统一按 `/` 处理 |
| 大小写 | NTFS 默认不区分 | APFS 默认不区分 | 匹配规则由本程序决定（智能大小写），不依赖文件系统 |
| Unicode | 一般为 NFC | 可能为 NFD | 统一 NFC 规范化后比较 |
| 隐藏文件 | 文件属性 `HIDDEN`；`HIDDEN + SYSTEM` 为受保护系统文件 | 以 `.` 开头；或带 `UF_HIDDEN` 标志 | 默认按各平台惯例判断；macOS 的 `UF_HIDDEN` 需要 stat，作为"精确判断"选项 |
| 链接 | 符号链接、目录联接（junction，如 `Application Data`） | 符号链接、别名 | 默认不跟随；junction 按链接处理 |
| 重复遍历 | — | 从 `/` 开始时，`/System/Volumes/Data` 与 `/Users` 等通过 firmlink 指向同一数据 | 根为 `/` 时默认排除 `/System/Volumes/Data` |
| 系统权限 | 部分系统目录拒绝访问 | 桌面、文稿、下载、iCloud 等受 TCC 隐私保护，需授权；未授予"完全磁盘访问权限"时部分目录读不到 | 记为警告不中断；macOS 检测权限并引导用户到"系统设置 → 隐私与安全性 → 完全磁盘访问权限" |
| 长路径 | 传统 260 字符限制 | 无实际问题 | 应用清单声明 `longPathAware`；Rust 标准库会自动处理大部分长路径情况；加入测试覆盖 |
| 云端占位文件 | OneDrive 按需文件 | iCloud 未下载文件 | 只读元数据不会触发下载；内容搜索（P2）必须跳过这类文件 |
| 默认排除 | `$Recycle.Bin`、`System Volume Information`、`C:\Windows\WinSxS` | `/System/Volumes/Data`、`/private/var/vm`、`/dev`、`~/.Trash` | 内置列表，用户可修改 |
| 打开 / 定位 | `ShellExecute`；`explorer /select,<路径>` | `open <路径>`；`open -R <路径>` | 平台层封装 |
| 配置目录 | `%APPDATA%\com.dapaonline.searcher\` | `~/Library/Application Support/com.dapaonline.searcher/` | 由 Tauri 按应用标识符获取（M3 实施时调整） |
| 日志目录 | `%LOCALAPPDATA%\Searcher\logs\` | `~/Library/Logs/Searcher/` | 尚未实现，届时与配置目录用同一套规则 |

---

## 7. 界面设计

### 7.1 CLI

```
searcher [选项] <关键字> [目录...]
```

| 选项 | 说明 |
| --- | --- |
| `-t, --type <f\|d>` | 只找文件 / 只找文件夹 |
| `-g, --glob` | 关键字按通配符处理 |
| `-r, --regex` | 关键字按正则处理 |
| `-i, --ignore-case` / `-s, --case-sensitive` | 大小写（默认智能大小写） |
| `-p, --full-path` | 匹配完整路径而非文件名 |
| `-e, --ext <列表>` | 扩展名，逗号分隔 |
| `-H, --hidden` | 包含隐藏文件 |
| `-E, --exclude <模式>` | 排除模式，可多次使用 |
| `-d, --max-depth <N>` | 最大深度 |
| `-L, --follow` | 跟随符号链接 |
| `-x, --one-file-system` | 不跨越挂载点 |
| `--size <+10M\|-1k>` | 大于 / 小于指定大小 |
| `--changed-within <7d>` / `--changed-before <日期>` | 修改时间 |
| `--limit <N>` | 最多输出 N 条 |
| `--json` | 每行一个 JSON 对象（便于脚本处理） |
| `-0, --print0` | 以 `\0` 分隔输出（配合 `xargs -0`） |

退出码：`0` 找到结果，`1` 没有结果，`2` 出错。

示例：

```bash
# 在当前目录查找名称包含 report 的文件和文件夹
searcher report

# 在两个目录中找 7 天内修改过、大于 1MB 的 PDF
searcher -t f -e pdf --size +1M --changed-within 7d report ~/Documents ~/Desktop

# 正则：查找照片
searcher -r '^IMG_\d{4}\.(jpe?g|heic)$' ~/Pictures

# 只找文件夹，包含隐藏项，JSON 输出
searcher -t d -H --json node_modules ~/projects
```

### 7.2 GUI

```
+----------------------------------------------------------------------+
| [ 搜索：报告 ext:pdf                                   ]  [Aa] [.*]  |
| 范围：[ ~/Documents  v ] [+]   类型：(o)全部 ( )文件 ( )文件夹  [筛选 >] |
+----------------------------------------------------------------------+
| 名称              | 所在位置                  | 大小     | 修改时间    |
| 年度报告.pdf      | ~/Documents/2026          | 1.2 MB   | 2026-12-01 |
| 报告模板.docx     | ~/Documents/templates     | 48 KB    | 2026-03-15 |
| ...                                                                  |
+----------------------------------------------------------------------+
| 找到 1,234 项 · 已扫描 482,113 项 · 2.3 秒 · 跳过 12 个无权限目录 [详情] |
+----------------------------------------------------------------------+
```

- **搜索框**：支持 5.2 的查询语法；`[Aa]` 切换大小写，`[.*]` 切换正则；
- **筛选面板**：展开后用控件设置扩展名、大小、时间、最大深度。~~和搜索框文本双向同步~~（M3 实施时简化）：两者各自独立，搜索框里写了的同类条件优先；面板有生效条件时“筛选”按钮上显示数量。排除规则放在设置里；
- **结果列表**：虚拟滚动、默认按相关度排列、点击表头排序、匹配部分高亮；
- **状态栏**：命中数、扫描量、耗时、警告数（点击可查看无权限目录列表）；
- **快捷键**：

| 操作 | Windows | macOS |
| --- | --- | --- |
| 打开 | `Enter` / 双击 | `Enter` / 双击 |
| 在文件管理器中显示 | `Ctrl+Enter` | `Cmd+Enter` |
| 复制完整路径 | `Ctrl+Shift+C` | `Cmd+Shift+C` |
| 聚焦搜索框 | `Ctrl+F` | `Cmd+F` |
| 取消搜索 | `Esc` | `Esc` |

- **右键菜单**：打开、打开所在文件夹、复制路径、复制文件名、在终端中打开；
- **首次运行（macOS）**：检测到没有完全磁盘访问权限时，顶部显示提示条和"去设置"按钮，而不是静默漏掉结果。

---

## 8. 配置

配置文件为 TOML（M3 已实现，`app/src-tauri/src/settings.rs`），由图形界面的设置对话框读写，也可以手工编辑。
位置由 Tauri 按应用标识符决定：macOS 为 `~/Library/Application Support/com.dapaonline.searcher/config.toml`，
Windows 为 `%APPDATA%\com.dapaonline.searcher\config.toml`。缺少的项取默认值，多余的项忽略；文件有误时使用默认设置并提示，不覆盖原文件。

```toml
[general]
resident        = true         # 关闭窗口后在菜单栏 / 通知区域常驻，索引保持最新
shortcut        = "Alt+Space"  # 呼出 / 隐藏窗口的全局快捷键；"" 表示不用
launch_at_login = false        # 登录时自动启动（在后台常驻，不弹出窗口）；需要 resident = true

[search]
follow_symlinks      = false
same_file_system     = false   # 不进入其他磁盘和挂载点
use_default_excludes = true    # 平台默认排除列表（回收站、/System/Volumes/Data 等）
excludes             = []      # 例：["node_modules", ".git", "~/Library/Caches"]
max_results          = 100000  # 100 ~ 1000000
threads              = 0       # 0 = 自动

[index]
enabled = true                 # 为常用文件夹建立索引（M4）
roots   = ["~"]                # 默认为主目录；例：["~", "D:\\Projects"]；互相包含的只保留外层

[ui]
theme = "system"               # system | light | dark
```

索引快照放在缓存目录的 `index/` 下（macOS：`~/Library/Caches/com.dapaonline.searcher/`，Windows：`%LOCALAPPDATA%\com.dapaonline.searcher\`）。

**常驻与快捷键**（F19，`app/src-tauri/src/shell.rs`）：

- 常驻时在 macOS 菜单栏放一个黑白模板图标（随深浅色自动着色），Windows 通知区域用彩色应用图标；菜单有"显示 Searcher""设置…""退出 Searcher"。Windows 上左键单击图标直接打开窗口。
- 常驻时关闭窗口只是隐藏（macOS 上同时隐藏整个应用，焦点回到之前的程序）；⌘Q 或菜单里的"退出"才真正退出并保存索引。不常驻时关闭窗口即退出，与之前相同。
- 全局快捷键默认 `Alt+Space`（macOS 上即 ⌥Space），窗口在最前面时按下隐藏，否则显示并选中搜索框。设置页里点输入框后按组合键录制，至少要有一个修改键（F1–F24 除外）；注册失败（被其他程序占用）时不保存设置并提示。焦点在搜索框里时再按 Esc 也会隐藏窗口。
- 每次显示窗口时在后台重做一遍当前搜索，完成后一次性替换列表（`app.js` 的 `refreshResults`）：隐藏期间的文件变化能反映出来，旧结果在此之前照常显示，选中项和滚动位置不变。上次搜索超过 3 秒的（没有索引的大范围）不自动刷新，避免每次呼出都扫一遍磁盘。
- 登录时启动：macOS 写入 `~/Library/LaunchAgents` 下的启动项，Windows 写注册表 Run 项（`tauri-plugin-autostart`）；启动参数 `--hidden`，只在后台常驻不弹窗口。
- 单实例（`tauri-plugin-single-instance`）：已经在运行时再次启动只会叫出已有窗口，避免两个进程各建一份索引。主窗口在配置里默认不显示，由启动代码按是否 `--hidden` 决定。
- macOS 程序坞图标保留：窗口隐藏后点程序坞图标重新显示窗口。

与最初设想的差异：

- 当前搜索范围、包含隐藏项、类型、大小写 / 正则开关、筛选面板、收藏的文件夹和搜索历史属于界面状态，保存在 WebView 的 localStorage 里（只在本机），不写进配置文件；因此没有 `default_roots`、`include_hidden`，首次启动默认搜索主目录。
- `smart_case` 由搜索框的 `Aa` 按钮控制；`language` 暂不需要（界面只有中文）。
- 命令行版本暂不读取配置文件，所有选项通过参数指定。

---

## 9. 错误处理与日志

- **单个路径的错误不中断搜索**：无权限、读取失败、链接失效、链接循环都转为 `Warning` 事件，计数后在状态栏展示；
- **致命错误**（如搜索根目录不存在）立即返回明确的错误信息；
- 日志使用 `tracing`，写入日志目录，按天滚动、保留 7 天；默认 `info` 级别，设置中可调为 `debug`；
- 不收集任何遥测数据，日志不离开本机。

---

## 10. 测试策略

| 层级 | 内容 | 工具 |
| --- | --- | --- |
| 单元测试 | 查询语法解析；子串 / 通配符 / 正则匹配；智能大小写；NFC/NFD；中文；大小、时间表达式解析 | `cargo test` |
| 集成测试 | 用临时目录构造测试树：隐藏文件、符号链接循环、无权限目录、超长路径（Windows）、NFD 文件名、深层嵌套；验证结果集完全一致 | `tempfile` |
| CLI 快照测试 | 固定测试树上各种参数组合的输出 | `insta` |
| 性能基准 | 脚本生成 100 万文件的测试树，测量扫描耗时、首个结果延迟、内存；索引查询延迟 | `criterion` |
| GUI 测试 | 手动测试清单（两平台）：流式结果、取消、大结果集滚动、权限提示、快捷键 | 手动 |
| 持续集成 | 每次提交在 `windows-latest`、`macos-latest` 上构建 + 测试 + `clippy` + `fmt` | GitHub Actions |

---

## 11. 打包与发布

| 项目 | Windows | macOS |
| --- | --- | --- |
| GUI 安装包 | NSIS `.exe` 或 `.msi`（Tauri 打包工具生成） | `.app` + `.dmg`，Universal 二进制（arm64 + x86_64） |
| 运行依赖 | WebView2（Win11 自带，旧版 Win10 由安装包引导安装） | 无 |
| 代码签名 | 建议购买代码签名证书，否则会触发 SmartScreen 警告 | 需 Apple 开发者账号（99 美元 / 年）签名 + 公证，否则 Gatekeeper 会拦截 |
| CLI 分发 | GitHub Releases 的 zip；Scoop / winget | GitHub Releases 的 tar.gz；Homebrew |
| 自动更新 | Tauri updater 插件（P2） | 同左 |

> 如果只是自用，可以先不签名：macOS 上右键"打开"即可运行，Windows 上在 SmartScreen 中选择"仍要运行"。

**M5 实现说明**（按"自用"范围完成，签名、公证、自动更新留待公开发布时再做）：

- 打包：`cargo tauri build`（在 `app/src-tauri` 下执行；本机需先 `cargo install tauri-cli --version "^2" --locked`）。macOS 产出 `.app` 和 `.dmg`，Windows 产出 NSIS 安装包（按当前用户安装，不需要管理员权限，界面中文）。没有打 `.msi`。
- 版本号只在根 `Cargo.toml` 的 `workspace.package.version` 里维护，`tauri.conf.json` 不再单独写版本，命令行 `--version` 与安装包版本一致。当前为 1.1.0（M3 = 1.0，M4 = 1.1）。
- macOS 用 ad-hoc 签名（`signingIdentity: "-"`）：自己编译、自己安装时不会被 Gatekeeper 拦截；从网上下载的 dmg 仍会提示"无法验证开发者"，需右键"打开"或在"隐私与安全性"里放行。
- **与设计的差异**：macOS 只打本机架构（Apple Silicon 上为 arm64），没有打 Universal 二进制；需要时用 `rustup target add x86_64-apple-darwin` 后加 `--target universal-apple-darwin`。dmg 打包时设置 `CI=true`，跳过用 Finder 排列窗口图标的那一步（那一步要求"自动化"权限，在无人值守时会超时失败），因此 dmg 窗口里是默认排列。
- 发布流程：`.github/workflows/release.yml`，打 `v*` 标签或手动触发时在 macOS、Windows 上测试并打包，安装包和命令行程序作为构建产物上传。仓库目前没有推送到 GitHub，这个流程还没实际跑过。
- 安装后首次索引或搜索"桌面""文稿""下载"时，macOS 会逐个弹出访问授权；给 Searcher"完全磁盘访问权限"可以一次解决（界面顶部的提示里有入口）。

---

## 12. 目录结构

```
searcher/
├── Cargo.toml                # Rust workspace
├── crates/
│   ├── searcher-core/        # 核心引擎：查询、匹配、遍历、索引
│   │   └── src/
│   │       ├── query/        # SearchQuery、查询语法解析
│   │       ├── matcher/      # 名称匹配、过滤器链
│   │       ├── scanner/      # LiveScanner
│   │       ├── index/        # IndexEngine（阶段二）
│   │       ├── platform/     # windows.rs / macos.rs
│   │       └── service.rs    # SearchService：会话、聚合、取消
│   └── searcher-cli/         # CLI 可执行程序
├── app/                      # GUI
│   ├── src-tauri/            # Tauri 后端：调用 searcher-core
│   └── ui/                   # 前端：原生 HTML/CSS/JS（mock.js 用于浏览器预览）
├── tests/fixtures/           # 测试树生成脚本
├── benches/                  # 性能基准
├── .github/workflows/        # CI 与发布流程
└── DESIGN.md
```

---

## 13. 里程碑

按一名熟悉所选技术栈的开发者估算：

| 阶段 | 内容 | 预计 | 交付物 |
| --- | --- | --- | --- |
| M0 | 项目骨架、workspace、CI（两平台构建 + 测试） | 0.5 周 | 能在两平台编译的空项目 |
| M1 | 核心引擎 + CLI：F1–F7，跨平台差异处理，单元 / 集成测试 | 1–2 周 | 可用的 CLI 版本 |
| M2 | GUI 基础版：搜索框、流式结果列表、取消、打开 / 定位、权限提示 | 2 周 | 可用的 GUI 版本（已完成基础版，待两平台实机验证） |
| M3 | 增强筛选：F9–F15，查询语法、设置页 | 1–2 周 | 功能完整的 v1.0（已完成：搜索框筛选语法、筛选面板、CSV / JSON 导出、设置文件与设置页、主题、搜索历史、收藏文件夹；待两平台实机验证） |
| M4 | 索引即时搜索：F16，快照持久化、文件监听 | 2–3 周 | v1.1（已完成：内存索引、文件监听增量更新、快照、设置页索引管理与状态；待 Windows 实机验证） |
| M5 | 打包发布：签名、公证、安装包、自动更新 | 1 周 | 正式安装包（已完成自用范围：dmg / NSIS 安装包、ad-hoc 签名、发布流程；签名、公证、自动更新待公开发布时再做） |
| 可选 | 内容搜索、拼音匹配、全局快捷键、托盘 | — | 已完成：全局快捷键、菜单栏 / 通知区域常驻、登录时启动（`app/src-tauri/src/shell.rs`）；拼音匹配（`searcher-core/src/pinyin.rs`）；待 Windows 实机验证 |

---

## 14. 风险与应对

| 风险 | 影响 | 应对 |
| --- | --- | --- |
| macOS 隐私权限限制 | 未授权时部分目录结果缺失，用户以为"搜不到" | 主动检测并提示，状态栏列出被跳过的目录 |
| 网络盘 / 慢速磁盘拖慢搜索 | 搜索卡住、取消不及时 | 默认排除网络卷；慢速卷单独线程池；取消标志细粒度检查 |
| 索引与磁盘不一致 | 出现已删除的结果，或漏掉新文件 | 定期校验；结果懒验证；提供"重建索引"按钮 |
| 两平台 WebView 差异 | 界面在某一平台显示异常 | 只用成熟的前端特性；每个版本两平台都过一遍测试清单 |
| Rust 学习曲线 | 开发周期变长 | 先做 CLI 熟悉生态；或换 Go + Wails，架构不变 |
| 签名成本 | 未签名的安装包体验差 | 自用阶段不签名；公开发布前再购买证书 |

---

## 15. 待确认问题

以下问题的答案会影响方案细节，请确认：

1. **形态**：GUI 和 CLI 都要，还是只要其中一个？
2. **搜索范围**：主要是在指定目录里搜，还是需要"全盘秒搜"（需要阶段二的索引和常驻后台）？
3. **内容搜索**：是否需要按文件内容查找？
4. **技术栈**：更熟悉哪门语言？（Rust / Go / C# / Python）
5. **分发方式**：自用还是公开发布？（决定是否需要购买代码签名证书和 Apple 开发者账号）
6. **Linux**：是否需要顺带支持？（以上方案支持 Linux 的额外成本很低）
