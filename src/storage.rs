//! One fixed backup per target. The sole header field is SHA-256 of the
//! patched bundle, followed by the original bundle, including compressed bytes.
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
}

impl Backup {
    fn path(self, dir: &Path) -> PathBuf {
        dir.join(match self {
            Self::Languages => "languages.bak",
            Self::Icons => "icons.bak",
        })
    }

    pub fn original(self, dir: &Path, patched: &[u8]) -> Result<Vec<u8>> {
        ensure!(
            dir.symlink_metadata().is_ok_and(|m| m.is_dir()),
            "缺少有效的备份目录"
        );
        let path = self.path(dir);
        let mut data = read(&path).with_context(|| format!("无法读取备份 {}", path.display()))?;
        ensure!(data.len() > 32, "备份不完整 {}", path.display());
        ensure!(
            data[..32] == digest(patched),
            "备份中的 SHA-256 与当前补丁文件不匹配 {}",
            path.display()
        );
        data.drain(..32);
        Ok(data)
    }
}

pub struct Change {
    pub path: PathBuf,
    pub backup: Backup,
    pub before: Vec<u8>,
    pub after: Vec<u8>,
}

impl Change {
    fn save_backup(&self, dir: &Path) -> Result<()> {
        let dest = self.backup.path(dir);
        match dest.symlink_metadata() {
            Ok(meta) => ensure!(meta.is_file(), "备份路径不是普通文件 {}", dest.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        let mut tmp = NamedTempFile::new_in(dir)?;
        tmp.write_all(&digest(&self.after))?;
        tmp.write_all(&self.before)?;
        tmp.as_file().sync_all()?;
        tmp.persist(&dest)?;
        sync_dir(dir)?;
        ensure!(
            self.backup.original(dir, &self.after)? == self.before,
            "备份写入后校验失败 {}",
            dest.display()
        );
        Ok(())
    }

    // Recheck the header and payload in case the fixed file was replaced.
    fn remove_used_backup(&self, dir: &Path) -> Result<()> {
        let path = self.backup.path(dir);
        ensure!(
            self.backup.original(dir, &self.before)? == self.after,
            "备份内容已变化，保留文件 {}",
            path.display()
        );
        fs::remove_file(&path).with_context(|| format!("无法删除备份 {}", path.display()))
    }
}

fn sync_dir(_dir: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(_dir)?.sync_all()?;
    Ok(())
}

fn replace(path: &Path, expected: &[u8], output: &[u8]) -> Result<()> {
    let parent = path.parent().context("缺少目标文件夹")?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(output)?;
    tmp.as_file()
        .set_permissions(fs::metadata(path)?.permissions())?;
    tmp.as_file().sync_all()?;
    ensure!(read(tmp.path())? == output, "临时文件写入校验失败");
    ensure!(
        read(path)? == expected,
        "文件在准备期间被更新，拒绝覆盖 {}",
        path.display()
    );
    tmp.persist(path)?;
    sync_dir(parent)?;
    ensure!(read(path)? == output, "{} 写入后校验失败", path.display());
    Ok(())
}

#[derive(Default, Debug)]
pub struct Cleanup {
    pub removed: usize,
    pub warnings: Vec<anyhow::Error>,
}

// A crash between files leaves both individual files valid. The next
// invocation classifies each bundle independently and can resume or undo.
pub fn commit(
    changes: &[Change],
    backups: &Path,
    installing: bool,
    check_index: impl Fn() -> Result<()>,
) -> Result<Cleanup> {
    // Validate the whole plan before replacing even a single old backup.
    check_index()?;
    for (i, c) in changes.iter().enumerate() {
        ensure!(
            changes[..i].iter().all(|prev| prev.backup != c.backup),
            "多个资源包使用相同的备份路径"
        );
        ensure!(
            read(&c.path)? == c.before,
            "资源已被更新，请重试 {}",
            c.path.display()
        );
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
        for c in changes {
            attempted += 1;
            replace(&c.path, &c.before, &c.after)
                .with_context(|| format!("无法写入 {}", c.path.display()))?;
        }
        check_index()?;
        // An earlier bundle could have changed while the later ones were
        // being written. Verify the whole restore before discarding anything.
        if !installing {
            for c in changes {
                ensure!(
                    read(&c.path)? == c.after,
                    "还原结果发生变化 {}",
                    c.path.display()
                );
            }
        }
        Ok::<_, anyhow::Error>(())
    })();
    if let Err(error) = result {
        let mut problems = Vec::new();
        for c in changes[..attempted].iter().rev() {
            let undone = (|| -> Result<()> {
                if read(&c.path)? != c.before {
                    replace(&c.path, &c.after, &c.before)?;
                }
                Ok(())
            })();
            if let Err(e) = undone {
                problems.push(format!("{} ({e:#})", c.path.display()));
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
    // Deletion is best-effort and deliberately outside the rollback scope.
    let mut cleanup = Cleanup::default();
    if !installing {
        for c in changes {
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
                before: vec![i; 13],
                after: vec![i + 2; 21],
            };
            fs::write(&c.path, &c.before)?;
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
        assert_eq!(&read(&history)?[32..], changes[0].after);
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
            assert_eq!(read(&c.path)?, c.before);
            assert_eq!(c.backup.original(&dir, &c.before)?, c.after);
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
            changes[0].backup.original(&dir, &changes[1].before)?,
            changes[1].after
        );
        assert!(!second.try_exists()?);
        for c in &changes {
            assert_eq!(read(&c.path)?, c.after);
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
                c.before = vec![id; 40 + generation as usize];
                c.after = vec![id + 10; 80];
                fs::write(&c.path, &c.before)?;
                assert!(c.backup.original(&dir, &c.after).is_err());
            }
            commit(&changes, &dir, true, || Ok(()))?;
            assert_eq!(fs::read_dir(&dir)?.count(), 2);
            for (name, c) in ["languages.bak", "icons.bak"].into_iter().zip(&changes) {
                let data = read(&dir.join(name))?;
                assert_eq!(data[..32], digest(&c.after));
                assert_eq!(data[32..], c.before);
            }
        }
        for c in &mut changes {
            std::mem::swap(&mut c.before, &mut c.after);
        }
        assert_eq!(commit(&changes, &dir, false, || Ok(()))?.removed, 2);
        for c in changes {
            assert_eq!(read(&c.path)?, c.after);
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
        fs::write(&second, &changes[1].before)?;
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
            before: vec![1; 80],
            after: vec![2; 100],
        };
        fs::write(&c.path, &c.before)?;
        let dir = temp.path().join("backups");
        let changes = std::slice::from_ref(&c);
        commit(changes, &dir, true, || Ok(()))?;
        assert_eq!(c.backup.original(&dir, &c.after)?, c.before);
        assert!(c.backup.original(&dir, b"other build").is_err());
        fs::write(c.backup.path(&dir), [0; 112])?;
        assert!(c.backup.original(&dir, &c.after).is_err());
        fs::write(c.backup.path(&dir), digest(&c.after))?;
        assert!(c.backup.original(&dir, &c.after).is_err());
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
                before: vec![n; 12],
                after: vec![n + 2; 23],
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
            assert_eq!(read(&c.path)?, c.before);
        }
        Ok(())
    }
}
