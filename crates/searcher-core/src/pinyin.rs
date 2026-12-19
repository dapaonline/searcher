//! 拼音匹配：用拼音或拼音首字母查找中文名称，例如 `bg`、`baogao`、`baog` 都能找到"报告"。
//!
//! 规则：
//! - 每个汉字可以用它任一读音（多音字的每个读音都算）的**非空前缀**来匹配，因此整个拼音、
//!   首字母、声母都可以，也可以混着用（`niandubg`、`2026ndbg`）；
//! - 非汉字字符必须原样匹配（不区分大小写）；
//! - ü 可以输入 `v` 或 `u`，ê 输入 `e`；
//! - 匹配的是名称里一段连续的字。
//!
//! 只在关键字全是 ASCII 字母和数字、至少两个字符且含字母时使用（见 [`eligible`]），
//! 名称里没有汉字时直接跳过，因此对英文名称没有额外开销。

use pinyin::{Pinyin, ToPinyinMulti};

/// 关键字最长多少字节时尝试拼音匹配（再长的拼音几乎不会有人输入）。
const MAX_NEEDLE: usize = 64;

/// 这个（已小写的）关键字是否适合做拼音匹配。
pub fn eligible(needle: &str) -> bool {
    (2..=MAX_NEEDLE).contains(&needle.len())
        && needle.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && needle.bytes().any(|b| b.is_ascii_lowercase())
}

/// 一次拼音匹配的位置（按字计算）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinyinMatch {
    /// 匹配从第几个字开始。
    pub start: usize,
    /// 匹配到第几个字之前结束。
    pub end: usize,
    /// 名称一共几个字。
    pub len: usize,
}

enum Unit {
    /// 小写 ASCII 字符。
    Ascii(u8),
    /// 汉字的各个读音（不带声调）。
    Han(Vec<&'static str>),
    /// 其他字符：拼音关键字只含 ASCII，不可能匹配，相当于断开。
    Other,
}

/// 在 `name` 中查找能用拼音 `needle`（已小写，满足 [`eligible`]）匹配的一段。
pub fn find(name: &str, needle: &str) -> Option<PinyinMatch> {
    if name.is_ascii() {
        return None;
    }
    let mut has_han = false;
    let units: Vec<Unit> = name
        .chars()
        .map(|c| {
            if c.is_ascii() {
                Unit::Ascii(c.to_ascii_lowercase() as u8)
            } else if let Some(multi) = c.to_pinyin_multi() {
                has_han = true;
                Unit::Han(multi.into_iter().map(Pinyin::plain).collect())
            } else {
                Unit::Other
            }
        })
        .collect();
    if !has_han {
        return None;
    }
    let needle = needle.as_bytes();
    let mut search = Search { units: &units, needle, failed: vec![false; units.len() * (needle.len() + 1)] };
    (0..units.len())
        .find_map(|start| search.from(start, 0).map(|end| PinyinMatch { start, end, len: units.len() }))
}

struct Search<'a> {
    units: &'a [Unit],
    needle: &'a [u8],
    /// 已经确定匹配不上的 (字, 关键字位置)，避免重复尝试。
    failed: Vec<bool>,
}

impl Search<'_> {
    /// 从第 `i` 个字、关键字第 `j` 个字节开始，能否把关键字剩下的部分匹配完；返回结束的字。
    fn from(&mut self, i: usize, j: usize) -> Option<usize> {
        if j == self.needle.len() {
            return Some(i);
        }
        if i == self.units.len() {
            return None;
        }
        let slot = i * (self.needle.len() + 1) + j;
        if self.failed[slot] {
            return None;
        }
        let rest = &self.needle[j..];
        let found = match &self.units[i] {
            Unit::Ascii(b) if rest[0] == *b => self.from(i + 1, j + 1),
            Unit::Ascii(_) | Unit::Other => None,
            Unit::Han(readings) => {
                let longest = readings.iter().map(|r| common_prefix(r, rest)).max().unwrap_or(0);
                // 先试长的：输入完整拼音时一次就能匹配上。
                (1..=longest).rev().find_map(|k| self.from(i + 1, j + k))
            }
        };
        if found.is_none() {
            self.failed[slot] = true;
        }
        found
    }
}

/// 读音与关键字开头相同的字符数（ü 可写作 v 或 u，ê 写作 e）。
fn common_prefix(reading: &str, needle: &[u8]) -> usize {
    reading
        .chars()
        .zip(needle)
        .take_while(|&(c, &b)| match c {
            'ü' => b == b'v' || b == b'u',
            'ê' => b == b'e',
            _ => c as u32 == b as u32,
        })
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(name: &str, needle: &str) -> bool {
        assert!(eligible(needle), "{needle}");
        find(name, needle).is_some()
    }

    #[test]
    fn full_initials_and_mixed() {
        for q in ["baogao", "bg", "baog", "bgao", "bao", "gao"] {
            assert!(hit("年度报告.docx", q), "{q}");
        }
        assert!(hit("年度报告.docx", "niandubaogao"));
        assert!(hit("年度报告.docx", "ndbg"));
        assert!(hit("2026年度报告.docx", "2026ndbg"));
        assert!(hit("报告v2.docx", "bgv2"), "汉字后面直接接字母数字");
        assert!(!hit("年度报告.docx", "bgd"), "中间隔着点号");
        assert!(!hit("年度报告.docx", "nbg"), "字要连续");
        assert!(!hit("年度报告.docx", "baogaox"));
        assert!(!hit("report.docx", "bg"), "没有汉字");
    }

    #[test]
    fn heteronyms_and_special_vowels() {
        assert!(hit("银行流水.pdf", "yh")); // 行 háng
        assert!(hit("行程单.pdf", "xcd")); // 行 xíng
        assert!(hit("重庆.txt", "cq")); // 重 chóng
        assert!(hit("绿色.png", "lvse"));
        assert!(hit("绿色.png", "luse"));
        assert!(hit("女儿.jpg", "nver"));
    }

    #[test]
    fn match_position() {
        let m = find("年度报告", "bg").unwrap();
        assert_eq!((m.start, m.end, m.len), (2, 4, 4));
        let m = find("报告2026", "bg").unwrap();
        assert_eq!((m.start, m.end, m.len), (0, 2, 6));
    }

    #[test]
    fn eligibility() {
        assert!(eligible("bg"));
        assert!(eligible("2026ndbg"));
        assert!(!eligible("b"), "单个字母太宽泛");
        assert!(!eligible("2026"), "纯数字");
        assert!(!eligible("Bg"), "调用方传入小写");
        assert!(!eligible("报告"));
        assert!(!eligible("a-b"));
    }
}
