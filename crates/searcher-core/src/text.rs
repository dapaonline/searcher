//! 文本规范化：保证同一个查询在 Windows / macOS 上的匹配语义一致。
//!
//! - 文件名和关键字都先做 Unicode NFC 规范化。macOS 上的文件名可能以 NFD
//!   形式存储（例如 `é` 被拆成 `e` + 组合重音符），不规范化会导致"看起来一样却匹配不上"。
//! - 不区分大小写时使用 Unicode 小写折叠，而不是只处理 ASCII。
//! - 对完整路径做匹配时，统一使用 `/` 作为分隔符。

use std::borrow::Cow;
use std::path::Path;

use unicode_normalization::{IsNormalized, UnicodeNormalization, is_nfc_quick};

/// NFC 规范化。纯 ASCII 或已经是 NFC 时不分配内存。
pub fn nfc(s: &str) -> Cow<'_, str> {
    if s.is_ascii() {
        return Cow::Borrowed(s);
    }
    match is_nfc_quick(s.chars()) {
        IsNormalized::Yes => Cow::Borrowed(s),
        _ => Cow::Owned(s.nfc().collect()),
    }
}

/// NFC 规范化 + 小写折叠，用于不区分大小写的比较。
pub fn fold(s: &str) -> Cow<'_, str> {
    if s.is_ascii() {
        if s.bytes().any(|b| b.is_ascii_uppercase()) {
            Cow::Owned(s.to_ascii_lowercase())
        } else {
            Cow::Borrowed(s)
        }
    } else {
        Cow::Owned(nfc(s).to_lowercase())
    }
}

/// 字符串里是否有大写字母（用于"智能大小写"）。
pub fn has_uppercase(s: &str) -> bool {
    s.chars().any(char::is_uppercase)
}

/// 正则表达式里是否有大写字母，忽略转义序列（`\D`、`\W`、`\p{Lu}` 等）。
pub fn regex_has_uppercase(pattern: &str) -> bool {
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('p' | 'P') if chars.peek() == Some(&'{') => {
                    for c in chars.by_ref() {
                        if c == '}' {
                            break;
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        if c.is_uppercase() {
            return true;
        }
    }
    false
}

/// 把路径转换成用于匹配的字符串：分隔符统一为 `/`。
pub fn path_for_matching(path: &Path) -> Cow<'_, str> {
    let s = path.to_string_lossy();
    if cfg!(windows) && s.contains('\\') { Cow::Owned(s.replace('\\', "/")) } else { s }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfc_composes_decomposed_text() {
        let decomposed = "cafe\u{301}";
        assert_eq!(nfc(decomposed), "café");
        assert!(matches!(nfc("abc"), Cow::Borrowed(_)));
        assert!(matches!(nfc("中文"), Cow::Borrowed(_)));
    }

    #[test]
    fn fold_lowercases_unicode() {
        assert_eq!(fold("Report.PDF"), "report.pdf");
        assert_eq!(fold("ÉCOLE"), "école");
        assert_eq!(fold("E\u{301}COLE"), "école");
        assert_eq!(fold("报告"), "报告");
    }

    #[test]
    fn regex_uppercase_ignores_escapes() {
        assert!(!regex_has_uppercase(r"^img_\d+\.jpe?g$"));
        assert!(!regex_has_uppercase(r"\D\W\S"));
        assert!(!regex_has_uppercase(r"\p{Lu}+"));
        assert!(regex_has_uppercase(r"^IMG_\d+"));
        assert!(regex_has_uppercase(r"\p{Han}A"));
    }
}
