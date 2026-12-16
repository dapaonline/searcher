# Searcher

跨平台（Windows / macOS）的文件、文件夹查找工具。设计说明见 [DESIGN.md](DESIGN.md)。

当前进度：M1，核心引擎和命令行版本已完成，图形界面（M2）尚未开始。

## 构建

需要 Rust 1.88 及以上版本。

```bash
cargo build --release
```

生成的可执行文件位于 `target/release/searcher`（Windows 上为 `searcher.exe`）。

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

# 只找文件夹，包含隐藏项，输出 JSON
searcher -t d -H --json node_modules ~/projects
```

`searcher --help` 列出全部选项。退出码：`0` 找到结果，`1` 没有结果，`2` 出错。

### 匹配规则

- **大小写**：默认"智能大小写"，即关键字全小写时不区分大小写，含大写字母时区分；`-i` / `-s` 可强制。
- **Unicode**：文件名和关键字都先做 NFC 规范化。macOS 上以分解形式（NFD）存储的文件名也能正确匹配。
- **隐藏文件**：默认跳过，`-H` 包含。Windows 上按"隐藏"属性判断，macOS 上按 `.` 开头判断。
- **默认排除**：回收站、`System Volume Information`、`/System/Volumes/Data`（避免 macOS 重复遍历）等，`--no-default-excludes` 关闭。
- **符号链接**：默认不跟随，`-L` 跟随（会自动检测循环）。

## 开发

```bash
cargo test --all                               # 单元 + 集成测试
cargo clippy --all-targets -- -D warnings
cargo fmt --all
```

代码结构：

```
crates/searcher-core   核心引擎：查询模型、匹配、排除、并行遍历、搜索服务、平台抽象层
crates/searcher-cli    命令行程序 `searcher`
```
