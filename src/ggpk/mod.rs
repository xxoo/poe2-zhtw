//! Standalone Content.ggpk storage backend.
mod archive;
mod journal;
#[cfg(test)]
mod tests;

use crate::{Action, Bundle, Plan, check_assets_from, finished, index, report, storage, subtitles};
use anyhow::{Context, Result, ensure};
use archive::Archive;
use journal::{Journal, PENDING, Stamp};
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
};

struct Pack {
    #[cfg(unix)]
    path: PathBuf,
    file: File,
    backups: PathBuf,
    original: fs::Metadata,
}

impl Pack {
    fn open(game: &Path, write: bool) -> Result<Self> {
        let path = game.join("Content.ggpk");
        ensure!(
            path.symlink_metadata()?.is_file() && path.canonicalize()? == path,
            "拒绝非普通文件或链接的 Content.ggpk"
        );
        let backups = game.join(".poe2-zhtw-backups");
        if backups.try_exists()? {
            ensure!(backups.symlink_metadata()?.is_dir(), "拒绝链接的备份目录");
        }
        let mut opts = File::options();
        opts.read(true).write(write);
        #[cfg(windows)]
        if write {
            use std::os::windows::fs::OpenOptionsExt;
            opts.share_mode(0);
        }
        let file = opts
            .open(&path)
            .context("无法打开 Content.ggpk，请确认游戏已退出且没有更新")?;
        if write {
            file.try_lock().context("Content.ggpk 正在使用")?;
        }
        let original = file.metadata()?;
        Ok(Self {
            #[cfg(unix)]
            path,
            file,
            backups,
            original,
        })
    }

    fn unchanged(&self) -> Result<()> {
        let meta = self.file.metadata()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let current = self.path.symlink_metadata()?;
            ensure!(
                (current.dev(), current.ino()) == (meta.dev(), meta.ino()),
                "GGPK 路径已被替换"
            );
        }
        ensure!(
            meta.len() == self.original.len() && meta.modified()? == self.original.modified()?,
            "GGPK 在准备期间已变化"
        );
        Ok(())
    }
}

pub fn run(game: &Path, action: Action) -> Result<()> {
    let pack = Pack::open(game, action != Action::Status)?;
    if let Some((journal, plan)) = pack.prepare(action)? {
        pack.commit(game, action, journal, &plan)?;
    }
    Ok(())
}

impl Pack {
    fn prepare(&self, action: Action) -> Result<Option<(Journal, Plan)>> {
        let dir = &self.backups;
        ensure!(
            !dir.join(PENDING).try_exists()?,
            "检测到未完成的 GGPK 操作，请先执行 recover"
        );
        let f = &self.file;
        let mut archive = Archive::scan(f)?;
        println!(
            "Content.ggpk  空闲区 {} 个，共 {} 字节",
            archive.space.free.len(),
            archive
                .space
                .free
                .values()
                .map(|&n| u64::from(n))
                .sum::<u64>()
        );
        let root = Path::new("Bundles2");
        let bundles = |rel: &Path| archive.required(f, &root.join(rel));
        let idx = {
            let bytes = bundles(Path::new("_.index.bin"))?;
            index::read(&Bundle::parse(&bytes)?.decode()?)?
        };
        if action != Action::Restore {
            check_assets_from(&idx, bundles)?;
        }
        let mut plan =
            Plan::from_bundles(dir, &idx, action, |rel| Ok((root.join(rel), bundles(rel)?)))?;
        subtitles::prepare_from(Path::new("Art/Videos"), dir, action, &mut plan, |path| {
            archive.read(f, path)
        })?;
        self.unchanged()?;
        if finished(&plan, action) {
            return Ok(None);
        }
        let before = Stamp::from(&archive);
        let writes = archive.plan(&plan.changes)?;
        let after = Stamp::from(&archive);
        let effect = match after.len.cmp(&before.len) {
            std::cmp::Ordering::Less => format!("缩短 {} 字节", before.len - after.len),
            std::cmp::Ordering::Greater => format!("增加 {} 字节", after.len - before.len),
            std::cmp::Ordering::Equal => "长度不变".to_owned(),
        };
        println!(
            "GGPK 计划写入 {} 个资源，归档{}",
            plan.changes.len(),
            effect
        );
        let journal = Journal::plan(
            f,
            before,
            after,
            writes,
            dir,
            &plan.changes,
            action == Action::Apply,
        )?;
        Ok(Some((journal, plan)))
    }

    fn commit(&self, game: &Path, action: Action, journal: Journal, plan: &Plan) -> Result<()> {
        let dir = &self.backups;
        let f = &self.file;
        let removed = journal.removed();
        if !dir.try_exists()? {
            fs::create_dir(dir)?;
            storage::sync_dir(game)?;
        }
        ensure!(dir.symlink_metadata()?.is_dir(), "备份目录无效");
        self.unchanged()?;
        journal.commit(f, dir, |new| {
            for change in &plan.changes {
                ensure!(
                    new.read(f, &change.path)? == change.after,
                    "归档资源校验失败 {}",
                    change.path.display()
                );
            }
            Ok(())
        })?;
        report(
            action,
            dir,
            storage::Cleanup {
                removed,
                warnings: vec![],
            },
        );
        Ok(())
    }
}

pub fn recover(game: &Path) -> Result<()> {
    let pack = Pack::open(game, true)?;
    let dir = &pack.backups;
    let mut journal =
        Journal::decode(&storage::read(&dir.join(PENDING)).context("未找到可用的 GGPK 恢复日志")?)?;
    pack.unchanged()?;
    journal.rollback(&pack.file, dir)?;
    println!("已回滚 GGPK 和对应外部备份，归档布局和资源已校验。");
    Ok(())
}
