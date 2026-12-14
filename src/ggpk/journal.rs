//! Temporary write-ahead journal, removed once the archive and backups are verified.
//! Recovery needs every original live record and FREE header, but not the unused
//! payload of an existing FREE record beyond the new end of the archive.
#[cfg(test)]
mod test_diff;

use super::archive::{Archive, WritePlan, read_at};
use crate::{
    Backup, Change,
    storage::{self, digest, read_optional, replace, sync_dir},
    subtitles::TRACKS,
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::{self, File},
    io::{Seek, SeekFrom, Write},
    path::Path,
};
use tempfile::NamedTempFile;

const MAGIC: &[u8; 8] = b"POE2LOG1";
pub const PENDING: &str = "ggpk.pending";

#[derive(Clone, Copy)]
pub struct Stamp {
    pub len: u64,
    pub layout: [u8; 32],
}
impl From<&Archive> for Stamp {
    fn from(a: &Archive) -> Self {
        Self {
            len: a.space.end,
            layout: a.signature(),
        }
    }
}

#[cfg_attr(test, derive(Clone))]
struct Span {
    at: u64,
    old: Vec<u8>,
    new: Vec<u8>,
}

#[cfg_attr(test, derive(Clone))]
struct External {
    key: Backup,
    old: Option<Vec<u8>>,
    new: Option<Vec<u8>>,
}

#[cfg_attr(test, derive(Clone))]
pub struct Journal {
    from: Stamp,
    to: Stamp,
    spans: Vec<Span>,
    external: Vec<External>,
}

fn keys() -> impl Iterator<Item = Backup> {
    [Backup::Languages, Backup::Icons]
        .into_iter()
        .chain(TRACKS.iter().map(|&(n, _)| Backup::Subtitle(n)))
}

fn save_new(path: &Path, data: &[u8]) -> Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = NamedTempFile::new_in(dir)?;
    temp.write_all(data)?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(path)
        .with_context(|| format!("无法新建 {}，已有文件不会被覆盖", path.display()))?;
    sync_dir(dir)?;
    ensure!(storage::read(path)? == data, "恢复日志文件写后校验失败");
    Ok(())
}

impl Journal {
    pub fn plan(
        file: &File,
        from: Stamp,
        to: Stamp,
        writes: WritePlan,
        backups: &Path,
        changes: &[Change],
        install: bool,
    ) -> Result<Self> {
        let mut spans = Vec::new();
        for (at, new) in writes.records {
            let n = from.len.saturating_sub(at).min(new.len() as u64);
            let old = read_at(file, at, n as usize)?;
            if old != new {
                spans.push(Span { at, old, new });
            }
        }
        if to.len < from.len {
            // The removed suffix may contain original files (including a moved
            // directory), interleaved with pre-existing FREE records. Keep the
            // live bytes and each of those 16-byte headers, even across a cut.
            let mut cursor = to.len;
            let mut save_through = |start: u64, end: u64| -> Result<()> {
                if start < end {
                    let n = usize::try_from(end - start)?;
                    ensure!(n <= crate::bundle::LIMIT, "GGPK 尾部有效记录过大");
                    spans.push(Span {
                        at: start,
                        old: read_at(file, start, n)?,
                        new: Vec::new(),
                    });
                }
                Ok(())
            };
            for (at, len) in writes.previous_free {
                let end = at + u64::from(len);
                if end > cursor {
                    save_through(cursor, at + 16)?;
                    cursor = end;
                }
            }
            save_through(cursor, from.len)?;
        }
        let mut external = Vec::new();
        for c in changes {
            let key = c.backup;
            let old = read_optional(&key.path(backups))?;
            let new = if install {
                match key {
                    Backup::Subtitle(_) => {
                        if c.before.is_none() {
                            ensure!(old == c.stale_backup, "字幕旧备份在准备期间发生变化");
                        } else {
                            ensure!(old.is_none() || old == c.before, "字幕备份已变化");
                        }
                        c.before.clone()
                    }
                    _ => {
                        let mut data = digest(c.after.as_deref().context("缺少补丁资源")?).to_vec();
                        data.extend(c.before.as_ref().context("缺少原资源包")?);
                        Some(data)
                    }
                }
            } else {
                let original = key.load(backups, c.before.as_deref().context("缺少已安装资源")?)?;
                ensure!(original == c.after, "还原前备份已变化");
                None
            };
            // Also guard an expected absence, e.g. a new opening with no backup.
            external.push(External { key, old, new });
        }
        let journal = Self {
            from,
            to,
            spans,
            external,
        };
        journal.validate()?;
        Ok(journal)
    }

    pub fn removed(&self) -> usize {
        self.external
            .iter()
            .filter(|b| b.new.is_none() && b.old.is_some())
            .count()
    }

    fn validate(&self) -> Result<()> {
        let shrinking = self.to.len < self.from.len;
        let mut end = 0;
        let smaller = self.from.len.min(self.to.len);
        let larger = self.from.len.max(self.to.len);
        ensure!(smaller >= 28 && !self.spans.is_empty(), "恢复日志长度无效");
        for s in &self.spans {
            let len = s.old.len().max(s.new.len()) as u64;
            ensure!(
                s.at >= end && len > 0 && (s.at >= 28 || s.at == 20 && len == 8),
                "恢复日志区域无效或重叠"
            );
            ensure!(shrinking || s.at <= end.max(smaller), "恢复日志末尾不连续");
            end = s.at.checked_add(len).context("恢复日志偏移溢出")?;
            ensure!(
                end <= larger
                    && s.old.len() as u64 == len.min(self.from.len.saturating_sub(s.at))
                    && s.new.len() as u64 == len.min(self.to.len.saturating_sub(s.at)),
                "恢复日志记录长度不符"
            );
        }
        ensure!(
            shrinking || larger == smaller || end == larger,
            "缺少文件尾部恢复日志"
        );
        for (i, e) in self.external.iter().enumerate() {
            ensure!(
                self.external[..i].iter().all(|b| b.key != e.key),
                "重复的备份目标"
            );
        }
        Ok(())
    }

    fn encode(&self) -> Result<Vec<u8>> {
        self.encode_with_magic(MAGIC)
    }

    fn encode_with_magic(&self, magic: &[u8; 8]) -> Result<Vec<u8>> {
        let mut b = magic.to_vec();
        for stamp in [self.from, self.to] {
            b.extend(stamp.len.to_le_bytes());
            b.extend(stamp.layout);
        }
        b.extend((self.spans.len() as u32).to_le_bytes());
        for s in &self.spans {
            b.extend(s.at.to_le_bytes());
            for bytes in [&s.old, &s.new] {
                b.extend(u32::try_from(bytes.len())?.to_le_bytes());
                b.extend(bytes);
            }
        }
        b.extend((self.external.len() as u32).to_le_bytes());
        for e in &self.external {
            b.push(keys().position(|k| k == e.key).context("未知的备份项")? as u8);
            for bytes in [&e.old, &e.new] {
                if let Some(data) = bytes {
                    b.extend(u32::try_from(data.len())?.to_le_bytes());
                    b.extend(data);
                } else {
                    b.extend(u32::MAX.to_le_bytes());
                }
            }
        }
        ensure!(
            b.len() <= crate::bundle::LIMIT,
            "GGPK 恢复日志过大，停止写入"
        );
        b.extend(digest(&b));
        Ok(b)
    }

    pub fn decode(b: &[u8]) -> Result<Self> {
        Self::decode_with_magic(b, MAGIC)
    }

    fn decode_with_magic(b: &[u8], magic: &[u8; 8]) -> Result<Self> {
        fn take<'a>(b: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
            let (v, rest) = b.split_at_checked(n).context("恢复日志文件截断")?;
            *b = rest;
            Ok(v)
        }
        fn num(b: &mut &[u8]) -> Result<u32> {
            Ok(u32::from_le_bytes(take(b, 4)?.try_into()?))
        }
        fn long(b: &mut &[u8]) -> Result<u64> {
            Ok(u64::from_le_bytes(take(b, 8)?.try_into()?))
        }
        fn stamp(b: &mut &[u8]) -> Result<Stamp> {
            Ok(Stamp {
                len: long(b)?,
                layout: take(b, 32)?.try_into()?,
            })
        }
        fn blob(b: &mut &[u8]) -> Result<Vec<u8>> {
            let n = num(b)?;
            Ok(take(b, n as usize)?.to_vec())
        }
        fn opt(b: &mut &[u8]) -> Result<Option<Vec<u8>>> {
            let n = num(b)?;
            if n == u32::MAX {
                Ok(None)
            } else {
                Ok(Some(take(b, n as usize)?.to_vec()))
            }
        }
        ensure!(b.len() >= 32, "GGPK 恢复日志不完整");
        let (mut b, sha) = b.split_at(b.len() - 32);
        ensure!(
            digest(b) == sha && take(&mut b, 8)? == magic,
            "GGPK 恢复日志校验不通过"
        );
        let from = stamp(&mut b)?;
        let to = stamp(&mut b)?;
        let mut spans = Vec::new();
        let count = num(&mut b)?;
        ensure!(count <= 1_000_000, "恢复日志记录过多");
        for _ in 0..count {
            spans.push(Span {
                at: long(&mut b)?,
                old: blob(&mut b)?,
                new: blob(&mut b)?,
            });
        }
        let mut external = Vec::new();
        let count = num(&mut b)? as usize;
        ensure!(count <= keys().count(), "备份项过多");
        for _ in 0..count {
            let key = keys()
                .nth(take(&mut b, 1)?[0] as usize)
                .context("恢复日志备份编号无效")?;
            external.push(External {
                key,
                old: opt(&mut b)?,
                new: opt(&mut b)?,
            });
        }
        ensure!(b.is_empty(), "恢复日志文件尾部异常");
        let journal = Self {
            from,
            to,
            spans,
            external,
        };
        journal.validate()?;
        Ok(journal)
    }

    fn reverse(&mut self) {
        std::mem::swap(&mut self.from, &mut self.to);
        for s in &mut self.spans {
            std::mem::swap(&mut s.old, &mut s.new);
        }
        for b in &mut self.external {
            std::mem::swap(&mut b.old, &mut b.new);
        }
    }

    // A stale plan must never truncate a newer pack. Only interrupted writes
    // can contain a mix of original and intended bytes.
    fn check(&self, f: &File, dir: &Path, partial: bool) -> Result<u64> {
        let len = f.metadata()?.len();
        ensure!(
            len == self.from.len
                || partial
                    && (self.from.len.min(self.to.len)..=self.from.len.max(self.to.len))
                        .contains(&len),
            "GGPK 文件长度已变化"
        );
        for s in &self.spans {
            let n = len
                .saturating_sub(s.at)
                .min(s.old.len().max(s.new.len()) as u64);
            let data = read_at(f, s.at, n as usize)?;
            let known = partial
                && data
                    .iter()
                    .enumerate()
                    .all(|(i, b)| s.old.get(i) == Some(b) || s.new.get(i) == Some(b));
            ensure!(
                data == s.old || known,
                "GGPK 恢复日志范围已被其他程序修改，偏移 {}",
                s.at
            );
        }
        for e in &self.external {
            let path = e.key.path(dir);
            let data = read_optional(&path)?;
            ensure!(
                data == e.old || partial && data == e.new,
                "外部备份已变化 {}",
                path.display()
            );
        }
        Ok(len)
    }

    // A crashed in-place write may have broken the live directory or FREE
    // chain. Read the projected rollback layout before touching any bytes.
    // This also rejects a stale pending journal after an unrelated update.
    fn preview(&self, file: &File) -> Result<()> {
        let view = Archive::scan_view(self.to.len, &|at, n| {
            let end = at
                .checked_add(n as u64)
                .filter(|&x| x <= self.to.len)
                .context("恢复日志视图越界")?;
            let mut buf = Vec::with_capacity(n);
            let mut pos = at;
            let first = self
                .spans
                .partition_point(|s| s.at + s.new.len() as u64 <= at);
            for s in &self.spans[first..] {
                if s.at >= end {
                    break;
                }
                if pos < s.at {
                    buf.extend(read_at(file, pos, (s.at - pos) as usize)?);
                    pos = s.at;
                }
                let stop = end.min(s.at + s.new.len() as u64);
                if pos < stop {
                    buf.extend_from_slice(&s.new[(pos - s.at) as usize..(stop - s.at) as usize]);
                    pos = stop;
                }
            }
            if pos < end {
                buf.extend(read_at(file, pos, (end - pos) as usize)?);
            }
            Ok(buf)
        })?;
        ensure!(
            view.signature() == self.to.layout,
            "恢复日志目标与当前 GGPK 布局不一致，停止回滚"
        );
        // Only an old FREE payload may be missing in a sparse journal.
        // Never extend the archive over an unrecorded live record.
        if self.to.len > self.from.len {
            let unused = |start: u64, end: u64| {
                start >= end
                    || view
                        .space
                        .free
                        .range(..=start)
                        .next_back()
                        .is_some_and(|(&at, &len)| at + 16 <= start && end <= at + u64::from(len))
            };
            let mut cursor = self.from.len;
            for s in &self.spans {
                ensure!(unused(cursor, s.at), "恢复日志缺少有效记录");
                cursor = cursor.max(s.at + s.new.len() as u64);
            }
            ensure!(unused(cursor, self.to.len), "恢复日志缺少尾部数据");
        }
        Ok(())
    }

    fn external(&self, dir: &Path, remove: bool) -> Result<()> {
        for e in self.external.iter().filter(|e| e.new.is_none() == remove) {
            let path = e.key.path(dir);
            if read_optional(&path)? != e.new {
                replace(&path, e.old.as_deref(), e.new.as_deref())?;
            }
        }
        Ok(())
    }

    fn write(
        &self,
        mut f: &File,
        dir: &Path,
        mut expected_len: u64,
        verify: impl FnOnce(&Archive) -> Result<()>,
    ) -> Result<()> {
        self.external(dir, false)?;
        ensure!(
            f.metadata()?.len() == expected_len,
            "写入前 GGPK 长度发生变化"
        );
        for s in &self.spans {
            if !s.new.is_empty() {
                f.seek(SeekFrom::Start(s.at))?;
                f.write_all(&s.new)?;
                expected_len = expected_len.max(s.at + s.new.len() as u64);
            }
        }
        ensure!(
            f.metadata()?.len() == expected_len,
            "调整长度前 GGPK 已被其他程序修改"
        );
        if expected_len != self.to.len {
            // Normally this shrinks the file. Recovery can instead restore an
            // old FREE header and extend its discarded payload as a hole.
            f.set_len(self.to.len)?;
        }
        f.sync_all()?;
        let after = Archive::scan(f)?;
        ensure!(
            after.signature() == self.to.layout && after.space.end == self.to.len,
            "写入后 GGPK 目录或空闲链表不符"
        );
        for s in &self.spans {
            ensure!(
                read_at(f, s.at, s.new.len())? == s.new,
                "GGPK 写后校验失败 {}",
                s.at
            );
        }
        verify(&after)?;
        self.external(dir, true)?;
        Ok(())
    }

    pub fn rollback(&mut self, f: &File, dir: &Path) -> Result<()> {
        self.reverse();
        let length = self.check(f, dir, true)?;
        self.preview(f)?;
        self.write(f, dir, length, |_| Ok(()))?;
        clear(dir)
    }

    pub fn commit(
        mut self,
        f: &File,
        dir: &Path,
        verify: impl FnOnce(&Archive) -> Result<()>,
    ) -> Result<()> {
        let mtime = f.metadata()?.modified()?;
        let length = self.check(f, dir, false)?;
        let data = self.encode()?;
        let pending = dir.join(PENDING);
        save_new(&pending, &data)?;
        if f.metadata()?.modified()? != mtime {
            clear(dir)?;
            bail!("准备日志时 GGPK 已变化，取消写入");
        }
        let result = self.write(f, dir, length, verify);
        if let Err(err) = result {
            return match self.rollback(f, dir) {
                Ok(()) => Err(err.context("操作中止，已回滚本次 GGPK 及备份写入")),
                Err(e) => bail!(
                    "{err:#}\n回滚未完成，请保留 {} 并检查后使用 recover。{e:#}",
                    pending.display()
                ),
            };
        }
        clear(dir)
    }
}

fn clear(dir: &Path) -> Result<()> {
    fs::remove_file(dir.join(PENDING)).context("尚未移除 GGPK 恢复日志")?;
    sync_dir(dir)
}
