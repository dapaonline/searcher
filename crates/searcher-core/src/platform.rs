//! 平台抽象层：所有与操作系统相关的差异集中在这里，其他模块不出现 `cfg`。

use std::path::{Path, PathBuf};

/// 平台默认排除的目录（绝对路径）。只在遍历到这些路径本身时生效，
/// 如果用户把它们直接作为搜索目录，仍然会搜索。
pub fn default_excludes() -> Vec<PathBuf> {
    imp::default_excludes()
}

/// "所有本地磁盘"对应的搜索根目录。
pub fn local_roots() -> Vec<PathBuf> {
    imp::local_roots()
}

/// 判断两个路径是否相同（Windows 上不区分大小写）。
pub fn same_path(a: &Path, b: &Path) -> bool {
    imp::same_path(a, b)
}

/// 判断同一目录下的两个名称是否指同一个条目（Windows 上不区分大小写）。
pub fn same_name(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b) || (!a.is_ascii() && a.to_lowercase() == b.to_lowercase())
    } else {
        a == b
    }
}

/// 是否为隐藏条目，规则与遍历库 `ignore` 一致：名称以 `.` 开头；Windows 上
/// 带"隐藏"属性的也算。
pub fn is_hidden(name: &str, metadata: Option<&std::fs::Metadata>) -> bool {
    if name.starts_with('.') {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        /// `FILE_ATTRIBUTE_HIDDEN`
        const HIDDEN: u32 = 0x2;
        if metadata.is_some_and(|md| md.file_attributes() & HIDDEN != 0) {
            return true;
        }
    }
    #[cfg(not(windows))]
    let _ = metadata;
    false
}

/// 用户主目录（macOS / Linux 取 `HOME`，Windows 取 `USERPROFILE`）。
pub fn home_dir() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).filter(|h| !h.is_empty()).map(PathBuf::from)
}

/// 展开开头的 `~`（`~`、`~/x`，Windows 上也接受 `~\x`）。其他写法原样返回。
pub fn expand_tilde(path: &str) -> PathBuf {
    let rest = match path.strip_prefix('~') {
        Some("") => Some(""),
        Some(r) if r.starts_with('/') || (cfg!(windows) && r.starts_with('\\')) => Some(&r[1..]),
        _ => None,
    };
    match (rest, home_dir()) {
        (Some(""), Some(home)) => home,
        (Some(r), Some(home)) => home.join(r),
        _ => PathBuf::from(path),
    }
}

/// 遇到"无权限"错误时给用户的提示。
pub fn permission_hint() -> Option<&'static str> {
    imp::permission_hint()
}

/// macOS 上本程序（或启动它的终端）是否有"完全磁盘访问权限"。
/// 其他平台、或无法判断时返回 `None`。
pub fn has_full_disk_access() -> Option<bool> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    // `~/Library/Safari` 受隐私保护，只有获得完全磁盘访问权限才能读取。
    let probe = home_dir()?.join("Library/Safari");
    match std::fs::read_dir(probe) {
        Ok(_) => Some(true),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Some(false),
        Err(_) => None,
    }
}

/// 打开系统中"完全磁盘访问权限"设置页面的 URL（仅 macOS）。
pub fn privacy_settings_url() -> Option<&'static str> {
    cfg!(target_os = "macos")
        .then_some("x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles")
}

/// 默认扫描线程数（用户未指定时）。0 表示交给遍历库自动决定。
///
/// macOS（APFS）上多个线程同时读目录会在内核里争锁：实测 12 核机器上 3–4 个线程
/// 最快，12 个线程反而比单线程还慢。
pub fn default_threads() -> usize {
    if cfg!(target_os = "macos") {
        std::thread::available_parallelism().map_or(4, |n| n.get().min(4))
    } else {
        0
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;

    pub fn default_excludes() -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = [
            // 从 `/` 开始遍历时，`/System/Volumes/Data` 与 `/Users` 等通过 firmlink
            // 指向同一份数据，排除它以免重复。
            "/System/Volumes/Data",
            "/private/var/vm",
            "/dev",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect();
        if let Some(home) = std::env::var_os("HOME") {
            v.push(PathBuf::from(home).join(".Trash"));
        }
        v
    }

    pub fn local_roots() -> Vec<PathBuf> {
        vec![PathBuf::from("/")]
    }

    pub fn same_path(a: &Path, b: &Path) -> bool {
        a == b
    }

    pub fn permission_hint() -> Option<&'static str> {
        Some(
            "部分目录受 macOS 系统完整性保护或隐私权限限制，无法读取。\
             如果要搜索“桌面”“文稿”“下载”、iCloud 云盘等位置，\
             请在“系统设置 → 隐私与安全性 → 完全磁盘访问权限”中允许你的终端（或本程序）。",
        )
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};

    /// `GetDriveTypeW` 的返回值：固定磁盘。
    const DRIVE_FIXED: u32 = 3;

    pub fn default_excludes() -> Vec<PathBuf> {
        let mut v = Vec::new();
        for root in local_roots() {
            v.push(root.join("$Recycle.Bin"));
            v.push(root.join("System Volume Information"));
        }
        if let Some(sysroot) = std::env::var_os("SystemRoot") {
            v.push(PathBuf::from(sysroot).join("WinSxS"));
        }
        v
    }

    pub fn local_roots() -> Vec<PathBuf> {
        // SAFETY: 无参数的系统调用，返回盘符位图。
        let mask = unsafe { GetLogicalDrives() };
        (0..26u8)
            .filter(|i| mask & (1 << i) != 0)
            .map(|i| format!("{}:\\", (b'A' + i) as char))
            .filter(|root| {
                let wide: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
                // SAFETY: `wide` 是以 0 结尾的 UTF-16 字符串，在调用期间有效。
                unsafe { GetDriveTypeW(wide.as_ptr()) == DRIVE_FIXED }
            })
            .map(PathBuf::from)
            .collect()
    }

    pub fn same_path(a: &Path, b: &Path) -> bool {
        a.as_os_str().len() == b.as_os_str().len()
            && a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
    }

    pub fn permission_hint() -> Option<&'static str> {
        Some("部分系统目录需要管理员权限才能访问。")
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    use super::*;

    pub fn default_excludes() -> Vec<PathBuf> {
        ["/proc", "/sys", "/dev", "/run"].into_iter().map(PathBuf::from).collect()
    }

    pub fn local_roots() -> Vec<PathBuf> {
        vec![PathBuf::from("/")]
    }

    pub fn same_path(a: &Path, b: &Path) -> bool {
        a == b
    }

    pub fn permission_hint() -> Option<&'static str> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_local_roots_and_excludes() {
        let roots = local_roots();
        assert!(!roots.is_empty());
        assert!(roots.iter().all(|r| r.is_absolute()));
        assert!(default_excludes().iter().all(|p| p.is_absolute()));
    }
}
