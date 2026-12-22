# Searcher

跨平台（Windows / macOS）的文件、文件夹查找工具。设计说明见 [DESIGN.md](DESIGN.md)。

当前进度：M5（自用范围），版本 1.1.0。核心引擎、命令行版本、图形界面（含筛选、导出、设置、历史与收藏）、索引即时搜索和安装包已完成。

## 构建

需要 Rust 1.94 及以上版本。图形界面基于 Tauri 2：macOS 需要 Xcode 命令行工具，Windows 需要 WebView2（Windows 11 自带）。不需要 Node.js。

```bash
cargo build --release -p searcher-cli   # 命令行：target/release/searcher
cargo run -p searcher-app               # 启动图形界面（调试版）
```

### 打包安装包

需要 Tauri 命令行工具（只装一次）：

```bash
cargo install tauri-cli --version "^2" --locked
```

然后在 `app/src-tauri` 下打包：

```bash
cd app/src-tauri && CI=true cargo tauri build
```

- macOS：`target/release/bundle/dmg/Searcher_<版本>_aarch64.dmg`，打开后把 Searcher 拖进“应用程序”即可。`CI=true` 用来跳过用 Finder 排列 dmg 窗口的步骤（那一步需要“自动化”权限，否则会超时失败）。
- Windows：`target\release\bundle\nsis\Searcher_<版本>_x64-setup.exe`，按当前用户安装，不需要管理员权限。
- 安装包没有正式签名：macOS 上自己打包自己装不会被拦；从别处拷来的 dmg 首次需右键“打开”。Windows 上 SmartScreen 提示时选“更多信息 → 仍要运行”。
- 默认会为主目录建立索引，所以第一次打开时 macOS 就会逐个询问是否允许访问“桌面”“文稿”“下载”“照片”等位置（回答之前索引会停在那里等待，不允许的位置搜不到）；也可以在“系统设置 → 隐私与安全性 → 完全磁盘访问权限”里一次性打开。
- 命令行版本可以装到 `~/.cargo/bin`：`cargo install --path crates/searcher-cli`。
- 版本号只在根目录 `Cargo.toml` 里改。推送 `v*` 标签（或手动触发）时，GitHub Actions 的 Release 流程会在两个平台上打包并上传构建产物。

## 图形界面

- 输入即搜：空格分隔多个关键字，`-词` 排除，`*.pdf` 通配符，`"年度 报告"` 作为整体；`Aa` 区分大小写，`.*` 正则。
- 拼音匹配（默认开启，设置 → 搜索里可以关）：`bg`、`baogao`、`baog` 都能找到“报告”，`2026ndbg` 找到“2026年度报告”；多音字的每个读音都算，ü 写作 `v` 或 `u`。只对全小写、全是字母数字、至少两个字符的关键字生效；拼音匹配到的部分不高亮。
- 搜索框里可以直接写筛选条件：

| 写法 | 含义 |
| --- | --- |
| `ext:pdf,docx` | 扩展名 |
| `size:>10MB`、`size:1MB..1GB` | 大小（只匹配文件） |
| `modified:<7d`、`modified:>1y`、`modified:2026-01-01..2026-06-30` | 修改时间 |
| `type:file` / `type:dir` | 类型 |
| `in:~/Documents`、`in:"D:\My Files"` | 搜索范围（可写多个，会替代上方选择的范围） |
| `re:^IMG_\d+$` | 单个关键字用正则 |
| `path:src/*.rs`，或关键字里带 `/` | 匹配完整路径而不是名称 |

- 筛选面板（工具栏“筛选”）：扩展名、大小、修改时间、最大深度。搜索框里写了的同类条件优先。
- 范围：默认主目录，可添加多个文件夹，或选“所有本地磁盘”；点范围标签上的 ☆ 收藏，之后在“常用文件夹”里一键选择。
- 结果：边搜边显示，匹配部分高亮；“导出”可按当前排序导出为 CSV（Excel 可直接打开）或 JSON。
  - 默认按相关度排列：名称与关键字完全相同的最前，其次是去掉扩展名相同、开头相同、从词的开头匹配（如 `Annual-Report` 里的 `report`）、中间包含；同一档里路径浅的、名称短的靠前。
  - 点表头按该列排序，再点倒序，第三次恢复相关度。
  - 结果超过上限时，查索引的搜索保留最相关的那些；实时搜索保留最先找到的那些。
- 搜索历史：搜索框右侧的时钟按钮；只保存在本机。
- 索引（设置 → 索引，默认为主目录开启）：为常用文件夹建立索引，之后在这些文件夹里搜索不再遍历磁盘，几毫秒出结果（57 万个条目上实测 2–44 毫秒，实时搜索约 1.6 秒）。
  - Searcher 打开期间监听文件变化、自动更新；每小时（有变化时）和退出时把索引保存到缓存目录，下次打开立即可用，同时在后台重新扫描核对。
  - 排除规则、符号链接等设置同样适用于索引；结果与实时搜索完全一致。索引还没建好时，这些文件夹照常实时搜索。
  - 状态栏会显示“查索引”或“索引尚未建好，本次为实时搜索”。
- 常驻与快捷键（设置 → 常驻与快捷键）：
  - 默认关闭窗口后在菜单栏（Windows：通知区域）常驻，索引保持最新；点图标可以显示窗口、打开设置或退出。⌘Q 或图标菜单里的“退出”才真正退出。
  - 全局快捷键默认 `⌥Space`（Windows：`Alt+Space`），在任何程序里按下呼出 Searcher 并选中搜索框，再按一次隐藏；呼出时会在后台把现有结果刷新一遍（上次搜索超过 3 秒的除外）；焦点在搜索框里时按 `Esc` 也会隐藏。可以在设置里点输入框后按下新的组合键，或选择“不用快捷键”。
  - 可选“登录时自动启动”：开机后在后台常驻，不弹出窗口。
  - 已经在运行时再次打开 Searcher，只会把已有窗口叫出来。
- 设置（工具栏齿轮或 `⌘,`）：常驻与快捷键、主题、跟随符号链接、不进入其他磁盘、系统目录排除、自定义排除规则、最多结果数、扫描线程数、索引。
  保存在配置文件里，也可以直接编辑：
  - macOS：`~/Library/Application Support/com.dapaonline.searcher/config.toml`
  - Windows：`%APPDATA%\com.dapaonline.searcher\config.toml`

  索引快照在缓存目录的 `index/` 下（macOS：`~/Library/Caches/com.dapaonline.searcher/`，Windows：`%LOCALAPPDATA%\com.dapaonline.searcher\`），删掉也没关系，只是下次要重新扫描。
- 快捷键（Windows 上 ⌘ 换成 Ctrl）：

| 操作 | 快捷键 |
| --- | --- |
| 打开 | `Enter` / 双击 |
| 在 Finder / 资源管理器中显示 | `⌘Enter` |
| 复制路径 | `⇧⌘C` |
| 上下移动选择 | `↑` `↓` `PageUp` `PageDown` |
| 聚焦搜索框 | `⌘F` |
| 设置 | `⌘,` |
| 取消搜索 / 关闭菜单和对话框 | `Esc` |

- 右键菜单：打开、显示所在位置、复制路径 / 名称 / 所在文件夹。
- macOS 上没有“完全磁盘访问权限”时，顶部会提示并提供“打开系统设置”按钮。

只改界面时，可以不启动应用，直接在浏览器里预览（使用 `app/ui/mock.js` 的模拟数据；浏览器里没有系统的文件选择器和保存对话框，这两项是模拟的）：

```bash
python3 scripts/preview.py
```

然后打开 `http://127.0.0.1:8799/`。可加参数 `?n=200000`（条目数）、`?platform=windows`、`?fda=1`。

## 用法

```
searcher [选项] [关键字] [目录...]
```

第一个位置参数是**关键字**，后面的才是目录。只想按条件筛选、不限名称时，用 `""` 作为关键字：

```bash
# 当前目录下名称包含 report 的文件和文件夹
searcher report

# 两个目录中 7 天内修改过、至少 1MB 的 PDF
searcher -t f -e pdf --size +1M --changed-within 7d report ~/Documents ~/Desktop

# 不限名称：~/Downloads 中大于 500MB 的文件
searcher -t f --size +500M "" ~/Downloads

# 通配符 / 正则
searcher -g '*.log' /var/log
searcher -r '^IMG_\d{4}\.(jpe?g|heic)$' ~/Pictures

# 多个关键字 / 排除关键字
searcher 报告 -a 2026 -n 草稿

# 拼音：找到“年度报告”“会议纪要”等
searcher --pinyin ndbg ~/Documents

# 只找文件夹，包含隐藏项，输出 JSON
searcher -t d -H --json node_modules ~/projects
```

`searcher --help` 列出全部选项。退出码：`0` 找到结果，`1` 没有结果，`2` 出错。

### 匹配规则

- **大小写**：默认"智能大小写"，即关键字全小写时不区分大小写，含大写字母时区分；`-i` / `-s` 可强制。
- **拼音**：`--pinyin` 让关键字同时按拼音匹配中文名称（命令行默认关闭，图形界面默认开启）。每个汉字可以用完整拼音或拼音的前几个字母（如首字母）匹配，非汉字原样匹配，要求是名称里连续的一段。
- **Unicode**：文件名和关键字都先做 NFC 规范化。macOS 上以分解形式（NFD）存储的文件名也能正确匹配。
- **隐藏文件**：默认跳过，`-H` 包含。Windows 上按"隐藏"属性判断，macOS 上按 `.` 开头判断。
- **默认排除**：回收站、`System Volume Information`、`/System/Volumes/Data`（避免 macOS 重复遍历）等，`--no-default-excludes` 关闭。
- **符号链接**：默认不跟随，`-L` 跟随（会自动检测循环）。

## 开发

```bash
cargo test --all                               # 单元 + 集成测试
cargo clippy --all-targets -- -D warnings
cargo fmt --all

# 索引性能测试：建立索引，并比较索引查询与实时遍历的耗时
cargo run --release -p searcher-core --example index_bench -- /System /usr
```

代码结构：

```
crates/searcher-core   核心引擎：查询模型、匹配、排除、并行遍历、索引（index/）、搜索服务、平台抽象层
crates/searcher-cli    命令行程序 `searcher`
app/src-tauri          图形界面后端（Tauri 命令：搜索、取消、打开、定位、复制、设置、导出、索引状态）
app/ui                 图形界面前端（原生 HTML/CSS/JS，无构建步骤）
scripts/preview.py     在浏览器里预览界面（不缓存的本地静态服务器）
```

应用图标由 `app/src-tauri/icons/generate.py` 生成（只用 Python 标准库）。
