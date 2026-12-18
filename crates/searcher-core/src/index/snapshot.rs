//! 索引快照：把内存结构存成一个二进制文件，下次启动直接加载，不必等重新扫描。
//!
//! 格式（小端）：
//!
//! ```text
//! "SRCHIDX\0"  格式版本 u32  配置指纹 u64  保存时间 i64（纳秒）  根目录 str
//! 名称缓冲区 bytes
//! 条目数 u32，每个条目：父目录 u32 名称位置 u32 名称长度 u16 标志 u8 大小 u64 修改时间 i64
//! 无法读取的目录总数 u64，保留的条数 u32，每条：路径 str 类型 u8 说明 str
//! ```
//!
//! `str` / `bytes` 为 u32 长度 + 内容。加载时会检查格式版本、指纹、根目录和
//! 所有下标，任何一项不对都当作没有快照（重新建立索引），不会读出错误的数据。

use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::data::{Entry, IndexData, NO_PARENT, nanos_from_time, time_from_nanos};
use crate::service::{SearchWarning, WarningKind};

const MAGIC: &[u8; 8] = b"SRCHIDX\0";
const VERSION: u32 = 1;

/// 保存快照（先写临时文件再改名）。
pub(crate) fn save(path: &Path, data: &IndexData, fingerprint: u64) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    {
        let mut w = BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
        let (names, entries) = data.compacted();
        w.write_all(MAGIC)?;
        w.write_all(&VERSION.to_le_bytes())?;
        w.write_all(&fingerprint.to_le_bytes())?;
        w.write_all(&nanos_from_time(SystemTime::now()).to_le_bytes())?;
        write_str(&mut w, &data.root().to_string_lossy())?;
        write_str(&mut w, &names)?;
        w.write_all(&(entries.len() as u32).to_le_bytes())?;
        for e in &entries {
            w.write_all(&e.parent.to_le_bytes())?;
            w.write_all(&e.name_off.to_le_bytes())?;
            w.write_all(&e.name_len.to_le_bytes())?;
            w.write_all(&[e.flags])?;
            w.write_all(&e.size.to_le_bytes())?;
            w.write_all(&e.mtime.to_le_bytes())?;
        }
        w.write_all(&data.unreadable_total.to_le_bytes())?;
        w.write_all(&(data.unreadable.len() as u32).to_le_bytes())?;
        for warning in &data.unreadable {
            write_str(&mut w, &warning.path.as_deref().map(|p| p.to_string_lossy()).unwrap_or_default())?;
            w.write_all(&[warning_kind_byte(warning.kind)])?;
            write_str(&mut w, &warning.message)?;
        }
        w.into_inner().map_err(|e| e.into_error())?.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

/// 读取快照。返回索引数据和保存时间；格式不对、指纹或根目录不符时返回错误。
pub(crate) fn load(
    path: &Path,
    root: &Path,
    fingerprint: u64,
) -> io::Result<(IndexData, Option<SystemTime>)> {
    let mut bytes = Vec::new();
    File::open(path)?.read_to_end(&mut bytes)?;
    let mut r = Reader { bytes: &bytes, pos: 0 };
    if r.take(8)? != MAGIC || r.u32()? != VERSION {
        return Err(invalid("格式版本不符"));
    }
    if r.u64()? != fingerprint {
        return Err(invalid("索引设置已改变"));
    }
    let saved = time_from_nanos(r.i64()?);
    if Path::new(&r.str()?) != root {
        return Err(invalid("根目录不符"));
    }
    let names = r.str()?;
    let count = r.u32()? as usize;
    if count == 0 || count > r.remaining() / 27 {
        return Err(invalid("条目数不对"));
    }
    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        let e = Entry {
            parent: r.u32()?,
            name_off: r.u32()?,
            name_len: r.u16()?,
            flags: r.u8()?,
            size: r.u64()?,
            mtime: r.i64()?,
        };
        let (start, end) = (e.name_off as usize, e.name_off as usize + e.name_len as usize);
        let parent_ok = if i == 0 { e.parent == NO_PARENT } else { (e.parent as usize) < i };
        if !parent_ok || end > names.len() || !names.is_char_boundary(start) || !names.is_char_boundary(end) {
            return Err(invalid("条目数据损坏"));
        }
        entries.push(e);
    }
    let unreadable_total = r.u64()?;
    let kept = r.u32()? as usize;
    let mut unreadable = Vec::with_capacity(kept.min(super::data::MAX_UNREADABLE));
    for _ in 0..kept {
        let path = r.str()?;
        let kind = warning_kind_from(r.u8()?);
        let message = r.str()?;
        unreadable.push(SearchWarning {
            path: (!path.is_empty()).then(|| PathBuf::from(path)),
            kind,
            message,
        });
    }
    let data = IndexData::from_parts(root.to_path_buf(), names, entries, unreadable, unreadable_total);
    Ok((data, saved))
}

fn write_str(w: &mut impl Write, s: &str) -> io::Result<()> {
    w.write_all(&(u32::try_from(s.len()).map_err(|_| invalid("字符串过长"))?).to_le_bytes())?;
    w.write_all(s.as_bytes())
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("索引快照无效：{msg}"))
}

fn warning_kind_byte(kind: WarningKind) -> u8 {
    match kind {
        WarningKind::PermissionDenied => 0,
        WarningKind::NotFound => 1,
        WarningKind::Loop => 2,
        WarningKind::Other => 3,
    }
}

fn warning_kind_from(b: u8) -> WarningKind {
    match b {
        0 => WarningKind::PermissionDenied,
        1 => WarningKind::NotFound,
        2 => WarningKind::Loop,
        _ => WarningKind::Other,
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn remaining(&self) -> usize {
        self.bytes.len() - self.pos
    }
    fn take(&mut self, n: usize) -> io::Result<&[u8]> {
        if self.remaining() < n {
            return Err(invalid("文件不完整"));
        }
        let s = &self.bytes[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    fn array<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        Ok(self.take(N)?.try_into().expect("长度已检查"))
    }
    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> io::Result<u16> {
        Ok(u16::from_le_bytes(self.array()?))
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.array()?))
    }
    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.array()?))
    }
    fn i64(&mut self) -> io::Result<i64> {
        Ok(i64::from_le_bytes(self.array()?))
    }
    fn str(&mut self) -> io::Result<String> {
        let n = self.u32()? as usize;
        String::from_utf8(self.take(n)?.to_vec()).map_err(|_| invalid("文本不是 UTF-8"))
    }
}
