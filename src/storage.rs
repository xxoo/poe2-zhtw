//! One fixed backup per target. Bundles store the patched SHA-256.
//! Each existing subtitle is backed up verbatim. A newly created subtitle
//! has no backup, while an originally empty file has a zero-byte backup.
use crate::bundle::LIMIT;
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

pub fn digest(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

pub fn read(path: &Path) -> Result<Vec<u8>> {
    ensure!(
        path.symlink_metadata()?.is_file(),
        "拒绝链接或非普通文件 {}",
        path.display()
    );
    read_handle(&File::open(path)?).with_context(|| format!("无法读取 {}", path.display()))
}

pub fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match path.symlink_metadata() {
        Ok(_) => read(path).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn read_handle(f: &File) -> Result<Vec<u8>> {
    let len = f.metadata()?.len();
    ensure!(len <= LIMIT as u64 + 32, "文件超出支持范围");
    let mut data = Vec::with_capacity(len as usize);
    f.take(len + 1).read_to_end(&mut data)?;
    ensure!(data.len() == len as usize, "读取期间文件发生了改变");
    Ok(data)
}

// Keep the index lock for the whole transaction. Windows does not allow a
// second handle (even in this process) to read an exclusively locked range.
pub struct LockedIndex {
    file: File,
    #[cfg(unix)]
    path: PathBuf,
}

impl LockedIndex {
    pub fn open(path: &Path, exclusive: bool) -> Result<Self> {
        let mut options = File::options();
        options.read(true);
        #[cfg(windows)]
        if exclusive {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_SHARE_READ: a writer cannot replace the index while we
            // validate the original handle. Read-only checks use normal sharing.
            options.share_mode(1);
        }
        let file = options
            .open(path)
            .context("无法打开资源索引，请确认 Steam 已完成更新")?;
        if exclusive {
            file.try_lock().context("资源索引正被占用，请稍后再试")?;
        }
        Ok(Self {
            file,
            #[cfg(unix)]
            path: path.to_owned(),
        })
    }

    pub fn read(&self) -> Result<Vec<u8>> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let current = self.path.symlink_metadata()?;
            let locked = self.file.metadata()?;
            ensure!(
                (current.dev(), current.ino()) == (locked.dev(), locked.ino()),
                "资源索引已被替换，请更新结束后重试"
            );
        }
        let mut file = &self.file;
        file.rewind()?;
        read_handle(file).context("读取资源索引失败")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Backup {
    Languages,
    Icons,
    Subtitle(&'static str),
}

impl Backup {
    pub fn path(self, dir: &Path) -> PathBuf {
        match self {
            Self::Languages => dir.join("languages.bak"),
            Self::Icons => dir.join("icons.bak"),
            Self::Subtitle(name) => dir.join(name),
        }
    }

    fn read_backup(self, dir: &Path) -> Result<Vec<u8>> {
        ensure!(
            dir.symlink_metadata().is_ok_and(|m| m.is_dir()),
            "缺少有效的备份目录"
        );
        let path = self.path(dir);
        read(&path).with_context(|| format!("无法读取备份 {}", path.display()))
    }

    pub fn original(self, dir: &Path, patched: &[u8]) -> Result<Vec<u8>> {
        let mut data = self.read_backup(dir)?;
        ensure!(data.len() > 32, "备份不完整 {}", self.path(dir).display());
        ensure!(
            data[..32] == digest(patched),
            "备份中的 SHA-256 与当前补丁文件不匹配 {}",
            self.path(dir).display()
        );
        data.drain(..32);
        Ok(data)
    }

    pub fn load(self, dir: &Path, patched: &[u8]) -> Result<Option<Vec<u8>>> {
        match self {
            Self::Subtitle(_) => read_optional(&self.path(dir)),
            Self::Languages | Self::Icons => self.original(dir, patched).map(Some),
        }
    }
}

pub struct Change {
    pub path: PathBuf,
    pub backup: Backup,
    // Snapshot for reversible cleanup if a previously backed-up subtitle vanished.
    pub stale_backup: Option<Vec<u8>>,
    pub before: Option<Vec<u8>>,
    pub after: Option<Vec<u8>>,
}

impl Change {
    fn save_backup(&self, dir: &Path) -> Result<()> {
        let dest = self.backup.path(dir);
        if matches!(self.backup, Backup::Subtitle(_)) {
            // No original to save. Any stale backup is removed with the game writes.
            if self.before.is_none() {
                return Ok(());
            }
            let saved = read_optional(&dest)?;
            // A retry after rollback may already have the right backup.
            if saved == self.before {
                return Ok(());
            }
            ensure!(
                saved.is_none(),
                "字幕备份已变化，拒绝覆盖 {}",
                dest.display()
            );
            return replace(&dest, None, self.before.as_deref());
        }
        match dest.symlink_metadata() {
            Ok(meta) => ensure!(meta.is_file(), "备份路径不是普通文件 {}", dest.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        let mut tmp = NamedTempFile::new_in(dir)?;
        let patched = self.after.as_deref().context("缺少补丁内容")?;
        tmp.write_all(&digest(patched))?;
        tmp.write_all(self.before.as_deref().context("缺少原始资源包")?)?;
        tmp.as_file().sync_all()?;
        tmp.persist(&dest)?;
        sync_dir(dir)?;
        ensure!(
            self.backup.load(dir, patched)? == self.before,
            "备份写入后校验失败 {}",
            dest.display()
        );
        Ok(())
    }

    // Recheck the backup in case it was replaced during the restore.
    fn remove_used_backup(&self, dir: &Path) -> Result<()> {
        let path = self.backup.path(dir);
        ensure!(
            self.backup
                .load(dir, self.before.as_deref().context("缺少已安装文件")?)?
                == self.after,
            "备份内容已变化，保留文件 {}",
            path.display()
        );
        fs::remove_file(&path).with_context(|| format!("无法删除备份 {}", path.display()))
    }
}

pub fn sync_dir(_dir: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(_dir)?.sync_all()?;
    Ok(())
}

pub fn replace(path: &Path, expected: Option<&[u8]>, output: Option<&[u8]>) -> Result<()> {
    let parent = path.parent().context("缺少目标文件夹")?;
    let check = || -> Result<()> {
        ensure!(
            read_optional(path)?.as_deref() == expected,
            "文件在准备期间被更新，拒绝覆盖 {}",
            path.display()
        );
        Ok(())
    };
    match output {
        Some(data) => {
            let mut tmp = NamedTempFile::new_in(parent)?;
            tmp.write_all(data)?;
            if expected.is_some() {
                tmp.as_file()
                    .set_permissions(fs::metadata(path)?.permissions())?;
            }
            tmp.as_file().sync_all()?;
            ensure!(read(tmp.path())? == data, "临时文件写入校验失败");
            check()?;
            if expected.is_some() {
                tmp.persist(path)?;
            } else {
                tmp.persist_noclobber(path)?;
            }
        }
        None => {
            ensure!(expected.is_some(), "没有可移除的补丁文件");
            check()?;
            fs::remove_file(path)?;
        }
    }
    sync_dir(parent)?;
    ensure!(
        read_optional(path)?.as_deref() == output,
        "{} 写入后校验失败",
        path.display()
    );
    Ok(())
}

#[derive(Default, Debug)]
pub struct Cleanup {
    pub removed: usize,
    pub warnings: Vec<anyhow::Error>,
}

// A crash between files leaves both individual files valid. The next
// invocation classifies each file independently and can resume or undo.
pub fn commit(
    changes: &[Change],
    backups: &Path,
    installing: bool,
    check_index: impl Fn() -> Result<()>,
) -> Result<Cleanup> {
    // Validate the whole plan before replacing even a single old backup.
    check_index()?;
    let mut writes = Vec::with_capacity(changes.len());
    for (i, c) in changes.iter().enumerate() {
        ensure!(
            changes[..i].iter().all(|prev| prev.backup != c.backup),
            "多个文件使用相同的备份路径"
        );
        if matches!(c.backup, Backup::Subtitle(_)) && (!installing || c.before.is_none()) {
            let path = c.backup.path(backups);
            let expected = if installing {
                &c.stale_backup
            } else {
                &c.after
            };
            ensure!(
                read_optional(&path)? == *expected,
                "字幕备份已变化，请重试 {}",
                path.display()
            );
            // Remove the old backup before recreating the subtitle. Both
            // writes are checked and reversed together on failure.
            if installing && let Some(old) = expected.as_deref() {
                writes.push((path, Some(old), None));
            }
        }
        ensure!(
            read_optional(&c.path)? == c.before,
            "资源已被更新，请重试 {}",
            c.path.display()
        );
        writes.push((c.path.clone(), c.before.as_deref(), c.after.as_deref()));
    }
    if installing {
        if !backups.try_exists()? {
            fs::create_dir(backups)?;
        }
        ensure!(backups.symlink_metadata()?.is_dir(), "备份目录不能为链接");
        for c in changes {
            c.save_backup(backups).context("备份失败，未写入游戏资源")?;
        }
        check_index()?;
    }
    let mut attempted = 0;
    let result = (|| -> Result<()> {
        for (path, before, after) in &writes {
            attempted += 1;
            replace(path, *before, *after)
                .with_context(|| format!("无法写入 {}", path.display()))?;
        }
        check_index()?;
        // Check all targets after the last write and before retiring backups.
        for (path, _, after) in &writes {
            ensure!(
                read_optional(path)?.as_deref() == *after,
                "写入结果发生变化 {}",
                path.display()
            );
        }
        Ok::<_, anyhow::Error>(())
    })();
    if let Err(error) = result {
        let mut problems = Vec::new();
        for (path, before, after) in writes[..attempted].iter().rev() {
            let undone = (|| -> Result<()> {
                if read_optional(path)?.as_deref() != *before {
                    replace(path, *after, *before)?;
                }
                Ok(())
            })();
            if let Err(e) = undone {
                problems.push(format!("{} ({e:#})", path.display()));
            }
        }
        if !problems.is_empty() {
            bail!(
                "{error:#}\n未能安全回滚 {}。请使用 Steam 验证游戏文件完整性。",
                problems.join("、")
            );
        }
        return Err(error.context("操作中止，已回滚本次写入"));
    }
    let mut cleanup = Cleanup::default();
    if installing {
        cleanup.removed = writes.len() - changes.len();
    } else {
        // Only cleanup after a successful restore is best-effort.
        for c in changes.iter().filter(|c| c.after.is_some()) {
            match c.remove_used_backup(backups) {
                Ok(()) => cleanup.removed += 1,
                Err(e) => cleanup.warnings.push(e),
            }
        }
        if cleanup.removed > 0
            && let Err(e) = sync_dir(backups)
        {
            cleanup.warnings.push(e.context("无法同步备份目录"));
        }
    }
    Ok(cleanup)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn installed_pair(root: &Path, backups: &Path) -> Result<Vec<Change>> {
        let mut changes = Vec::new();
        for i in 1..=2 {
            let c = Change {
                path: root.join(i.to_string()),
                backup: if i == 1 {
                    Backup::Languages
                } else {
                    Backup::Icons
                },
                stale_backup: None,
                before: Some(vec![i; 13]),
                after: Some(vec![i + 2; 21]),
            };
            fs::write(&c.path, c.before.as_deref().unwrap())?;
            changes.push(c);
        }
        commit(&changes, backups, true, || Ok(()))?;
        for c in &mut changes {
            std::mem::swap(&mut c.before, &mut c.after);
        }
        Ok(changes)
    }

    #[test]
    fn restore_removes_only_consumed_backups() -> Result<()> {
        let t = tempfile::tempdir()?;
        let dir = t.path().join("backups");
        let changes = installed_pair(t.path(), &dir)?;
        let history = dir.join(format!("{}.bak", "e".repeat(64)));
        let used = dir.join("languages.bak");
        let unused = dir.join("icons.bak");
        // An older patch can have the exact same original payload.
        fs::copy(&used, &history)?;
        fs::write(dir.join("note"), b"keep")?;
        let cleanup = commit(&changes[..1], &dir, false, || Ok(()))?;
        assert_eq!(cleanup.removed, 1);
        assert!(cleanup.warnings.is_empty());
        assert!(!used.try_exists()?);
        assert_eq!(&read(&history)?[32..], changes[0].after.as_deref().unwrap());
        assert!(unused.is_file());
        assert_eq!(read(&dir.join("note"))?, b"keep");
        Ok(())
    }

    #[test]
    fn failed_restore_keeps_every_backup() -> Result<()> {
        let t = tempfile::tempdir()?;
        let dir = t.path().join("backups");
        let changes = installed_pair(t.path(), &dir)?;
        let checked = Cell::new(false);
        let result = commit(&changes, &dir, false, || {
            ensure!(!checked.replace(true), "模拟还原后索引变化");
            Ok(())
        });
        assert!(result.is_err() && checked.get());
        for c in &changes {
            assert_eq!(read_optional(&c.path)?, c.before);
            assert_eq!(c.backup.load(&dir, c.before.as_deref().unwrap())?, c.after);
        }
        Ok(())
    }

    #[test]
    fn changed_backup_is_preserved_without_undoing_restore() -> Result<()> {
        let t = tempfile::tempdir()?;
        let dir = t.path().join("backups");
        let changes = installed_pair(t.path(), &dir)?;
        let first = changes[0].backup.path(&dir);
        let second = changes[1].backup.path(&dir);
        let checked = Cell::new(false);
        let cleanup = commit(&changes, &dir, false, || {
            if checked.replace(true) {
                fs::copy(&second, &first)?;
            }
            Ok(())
        })?;
        assert_eq!(cleanup.removed, 1);
        assert_eq!(cleanup.warnings.len(), 1);
        assert_eq!(
            changes[0]
                .backup
                .load(&dir, changes[1].before.as_deref().unwrap())?,
            changes[1].after
        );
        assert!(!second.try_exists()?);
        for c in &changes {
            assert_eq!(read_optional(&c.path)?, c.after);
        }
        Ok(())
    }

    #[test]
    fn steam_updates_reuse_the_same_two_files() -> Result<()> {
        let t = tempfile::tempdir()?;
        let dir = t.path().join("backups");
        let mut changes = installed_pair(t.path(), &dir)?;
        for generation in 1..=6 {
            // Steam replaced both bundles with a new unpatched build.
            for (index, c) in changes.iter_mut().enumerate() {
                let id = 2 * generation + index as u8;
                c.before = Some(vec![id; 40 + generation as usize]);
                c.after = Some(vec![id + 10; 80]);
                fs::write(&c.path, c.before.as_deref().unwrap())?;
                assert!(c.backup.load(&dir, c.after.as_deref().unwrap()).is_err());
            }
            commit(&changes, &dir, true, || Ok(()))?;
            assert_eq!(fs::read_dir(&dir)?.count(), 2);
            for (name, c) in ["languages.bak", "icons.bak"].into_iter().zip(&changes) {
                let data = read(&dir.join(name))?;
                assert_eq!(data[..32], digest(c.after.as_deref().unwrap()));
                assert_eq!(&data[32..], c.before.as_deref().unwrap());
            }
        }
        for c in &mut changes {
            std::mem::swap(&mut c.before, &mut c.after);
        }
        assert_eq!(commit(&changes, &dir, false, || Ok(()))?.removed, 2);
        for c in changes {
            assert_eq!(read_optional(&c.path)?, c.after);
        }
        Ok(())
    }

    #[test]
    fn stale_install_plan_keeps_existing_backups() -> Result<()> {
        let t = tempfile::tempdir()?;
        let dir = t.path().join("backups");
        let mut changes = installed_pair(t.path(), &dir)?;
        let first = changes[0].backup.path(&dir);
        let saved = read(&first)?;
        let second = changes[1].path.clone();
        fs::write(&second, b"Steam update")?;
        assert!(commit(&changes, &dir, true, || Ok(())).is_err());
        assert_eq!(read(&first)?, saved);
        fs::write(&second, changes[1].before.as_deref().unwrap())?;
        changes[1].backup = changes[0].backup;
        assert!(commit(&changes, &dir, true, || Ok(())).is_err());
        assert_eq!(read(&first)?, saved);
        Ok(())
    }

    #[test]
    fn index_lock_allows_rereads_and_rejects_a_second_writer() -> Result<()> {
        let t = tempfile::tempdir()?;
        let p = t.path().join("_.index.bin");
        fs::write(&p, b"index contents")?;
        let index = LockedIndex::open(&p, true)?;
        assert_eq!(index.read()?, b"index contents");
        assert!(LockedIndex::open(&p, true).is_err());
        assert_eq!(index.read()?, b"index contents");
        let new = t.path().join("new");
        fs::write(&new, b"replacement")?;
        #[cfg(unix)]
        {
            fs::rename(&new, &p)?;
            assert!(index.read().is_err());
        }
        #[cfg(windows)]
        assert!(fs::rename(&new, &p).is_err());
        drop(index);
        LockedIndex::open(&p, true)?;
        Ok(())
    }

    #[test]
    fn backup_is_verified_and_update_never_overwritten() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let c = Change {
            path: temp.path().join("lang"),
            backup: Backup::Languages,
            stale_backup: None,
            before: Some(vec![1; 80]),
            after: Some(vec![2; 100]),
        };
        fs::write(&c.path, c.before.as_deref().unwrap())?;
        let dir = temp.path().join("backups");
        let changes = std::slice::from_ref(&c);
        commit(changes, &dir, true, || Ok(()))?;
        assert_eq!(c.backup.load(&dir, c.after.as_deref().unwrap())?, c.before);
        assert!(c.backup.load(&dir, b"other build").is_err());
        fs::write(c.backup.path(&dir), [0; 112])?;
        assert!(c.backup.load(&dir, c.after.as_deref().unwrap()).is_err());
        fs::write(c.backup.path(&dir), digest(c.after.as_deref().unwrap()))?;
        assert!(c.backup.load(&dir, c.after.as_deref().unwrap()).is_err());
        fs::write(&c.path, b"steam update")?;
        assert!(commit(changes, &dir, false, || Ok(())).is_err());
        assert_eq!(read(&c.path)?, b"steam update");
        Ok(())
    }

    #[test]
    fn rolls_back_across_bundles_on_index_change() -> Result<()> {
        let t = tempfile::tempdir()?;
        let mut changes = Vec::new();
        for n in 1..=2 {
            let path = t.path().join(n.to_string());
            fs::write(&path, [n; 12])?;
            changes.push(Change {
                path,
                backup: if n == 1 {
                    Backup::Languages
                } else {
                    Backup::Icons
                },
                stale_backup: None,
                before: Some(vec![n; 12]),
                after: Some(vec![n + 2; 23]),
            });
        }
        let checked = Cell::new(0);
        let result = commit(&changes, &t.path().join("backup"), true, || {
            checked.set(checked.get() + 1);
            ensure!(checked.get() < 3, "模拟索引被更新");
            Ok(())
        });
        assert!(result.is_err() && checked.get() == 3);
        for c in changes {
            assert_eq!(read_optional(&c.path)?, c.before);
        }
        Ok(())
    }
}
