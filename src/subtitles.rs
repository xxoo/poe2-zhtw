//! Offline Traditional Chinese subtitles in the Steam client's Japanese slot.
use super::{Action, Backup, Change, Plan, storage};
use anyhow::{Context, Result, ensure};
use std::path::Path;

pub const OPENING: &str = "cinematic_video_JA.srt";

macro_rules! track {
    ($file:literal) => {
        ($file, include_bytes!(concat!("../subtitles/", $file)))
    };
}

// Store the exact on-disk SRT bytes, including the BOM and CRLF line endings.
pub const TRACKS: &[(&str, &[u8])] = &[
    track!("Act1_Transition_JA.srt"),
    track!("Act2_Transition_JA.srt"),
    track!("Act3_Transition_JA.srt"),
    track!("Act4_Transition_JA.srt"),
    track!("Act4_Interlude_Transition_JA.srt"),
    track!("Act5_TheFall_JA.srt"),
    track!("cinematic_video_JA.srt"),
];

fn timeline(srt: &str) -> impl Iterator<Item = &str> {
    srt.lines()
        .filter(|line| line.contains("-->"))
        .map(str::trim)
}

fn check_chapter(name: &str, original: Option<&[u8]>, translation: &[u8]) -> Result<()> {
    if name != OPENING
        && let Some(bytes) = original
    {
        let source =
            std::str::from_utf8(bytes).with_context(|| format!("无法读取日语字幕文本 {name}"))?;
        ensure!(
            timeline(source).eq(timeline(std::str::from_utf8(translation)?)),
            "过场字幕时间轴已改变 {name}"
        );
    }
    Ok(())
}

pub fn prepare(game: &Path, backups: &Path, action: Action, plan: &mut Plan) -> Result<()> {
    let videos = game.join("Art/Videos");
    ensure!(
        videos
            .canonicalize()
            .context("找不到 Art/Videos 字幕目录")?
            == videos,
        "拒绝链接的 Art/Videos 目录"
    );
    prepare_from(&videos, backups, action, plan, storage::read_optional)
}

pub fn prepare_from(
    videos: &Path,
    backups: &Path,
    action: Action,
    plan: &mut Plan,
    load: impl Fn(&Path) -> Result<Option<Vec<u8>>>,
) -> Result<()> {
    if backups.try_exists()? {
        ensure!(backups.symlink_metadata()?.is_dir(), "备份目录不能为链接");
    }
    let mut installed = 0;
    for &(name, srt) in TRACKS {
        let path = videos.join(name);
        let backup = Backup::Subtitle(name);
        let before = load(&path).with_context(|| format!("读取字幕失败 {name}"))?;
        let saved = storage::read_optional(&backup.path(backups))
            .with_context(|| format!("读取字幕备份失败 {name}"))?;
        let mut stale_backup = None;
        let after = if before.is_none() {
            if action != Action::Apply {
                if saved.is_some() {
                    println!("字幕缺失，重新安装时将删除同名旧备份  {name}");
                }
                continue;
            }
            // A new installation must restore to the current absence, even
            // if an earlier installation backed up a file with this name.
            stale_backup = saved;
            Some(srt.to_vec())
        } else if before.as_deref() == Some(srt) {
            check_chapter(name, saved.as_deref(), srt)?;
            installed += 1;
            if action != Action::Restore {
                continue;
            }
            // No backup means the installer created this subtitle.
            saved
        } else {
            // A rollback may already have put the original back in place.
            ensure!(
                saved.is_none() || saved == before,
                "字幕已被其他程序修改，已保留当前文件和原备份 {name}"
            );
            if action == Action::Restore {
                continue;
            }
            check_chapter(name, before.as_deref(), srt)?;
            if action != Action::Apply {
                continue;
            }
            Some(srt.to_vec())
        };
        plan.changes.push(Change {
            path,
            backup,
            stale_backup,
            before,
            after,
        });
    }
    plan.total += TRACKS.len();
    plan.installed += installed;
    println!(
        "日语入口繁中字幕  已安装 {installed}/{}（开场及 6 段过场）",
        TRACKS.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, fs, path::PathBuf};

    struct Fixture {
        _temp: tempfile::TempDir,
        game: PathBuf,
        videos: PathBuf,
        backups: PathBuf,
    }

    impl Fixture {
        fn new(opening: Option<&[u8]>) -> Result<Self> {
            let temp = tempfile::tempdir()?;
            let game = temp.path().canonicalize()?;
            let videos = game.join("Art/Videos");
            let backups = game.join("backups");
            fs::create_dir_all(&videos)?;
            for &(name, srt) in TRACKS {
                if name != OPENING {
                    let jp = timeline(std::str::from_utf8(srt)?)
                        .enumerate()
                        .map(|(i, stamp)| format!("{}\r\n{stamp}\r\n日本語\r\n\r\n", i + 1))
                        .collect::<String>();
                    fs::write(videos.join(name), format!("\u{feff}{jp}"))?;
                } else if let Some(bytes) = opening {
                    fs::write(videos.join(name), bytes)?;
                }
            }
            fs::write(videos.join("Act1_Transition_EN.srt"), b"untouched")?;
            Ok(Self {
                _temp: temp,
                game,
                videos,
                backups,
            })
        }

        fn plan(&self, action: Action) -> Result<Plan> {
            let mut plan = Plan::default();
            prepare(&self.game, &self.backups, action, &mut plan)?;
            Ok(plan)
        }
    }

    #[test]
    fn tracks_use_the_japanese_slot_and_steam_srt_format() {
        let mut count = 0;
        for &(name, srt) in TRACKS {
            assert!(name.ends_with("_JA.srt"));
            let encoded = std::str::from_utf8(srt).unwrap();
            assert!(
                encoded.ends_with("\r\n") && !encoded.contains('\0'),
                "{name}"
            );
            let body = encoded.strip_prefix('\u{feff}').unwrap();
            assert!(!body.replace("\r\n", "").contains(['\r', '\n']));
            let mut previous = "";
            for (i, cue) in body.trim_end().split("\r\n\r\n").enumerate() {
                let mut lines = cue.lines();
                assert_eq!(lines.next().unwrap(), (i + 1).to_string());
                let (start, end) = lines.next().unwrap().split_once(" --> ").unwrap();
                assert!(previous <= start && start < end, "{name} {start} {end}");
                previous = end;
                let lines = lines.collect::<Vec<_>>();
                assert!((1..=2).contains(&lines.len()), "{name} {start}");
                assert!(lines.iter().all(|line| !line.trim().is_empty()));
                count += 1;
            }
        }
        assert_eq!(count, 117);
    }

    #[test]
    fn restore_preserves_custom_empty_and_absent_opening() -> Result<()> {
        for original in [None, Some(&b""[..]), Some(b"\xffcustom\r\n".as_slice())] {
            let f = Fixture::new(original)?;
            assert_eq!(f.plan(Action::Status)?.installed, 0);
            assert!(!f.backups.try_exists()?);
            let apply = f.plan(Action::Apply)?;
            assert_eq!(apply.changes.len(), TRACKS.len());
            storage::commit(&apply.changes, &f.backups, true, || Ok(()))?;
            assert_eq!(f.plan(Action::Status)?.installed, TRACKS.len());
            assert!(f.plan(Action::Apply)?.changes.is_empty());
            for &(name, srt) in TRACKS {
                assert_eq!(fs::read(f.videos.join(name))?, srt);
            }
            let expected = TRACKS.len() - usize::from(original.is_none());
            assert_eq!(fs::read_dir(&f.backups)?.count(), expected);
            for c in &apply.changes {
                assert_eq!(
                    storage::read_optional(&f.backups.join(c.path.file_name().unwrap()))?,
                    c.before
                );
            }
            let restore = f.plan(Action::Restore)?;
            let cleanup = storage::commit(&restore.changes, &f.backups, false, || Ok(()))?;
            assert_eq!(cleanup.removed, expected);
            assert!(cleanup.warnings.is_empty());
            assert!(f.plan(Action::Restore)?.changes.is_empty());
            for c in &apply.changes {
                assert_eq!(storage::read_optional(&c.path)?, c.before);
            }
            assert_eq!(
                fs::read(f.videos.join("Act1_Transition_EN.srt"))?,
                b"untouched"
            );
            assert_eq!(fs::read_dir(&f.backups)?.count(), 0);
        }
        Ok(())
    }

    #[test]
    fn reinstall_forgets_only_deleted_subtitles_and_restore_keeps_them_absent() -> Result<()> {
        let f = Fixture::new(Some(b""))?;
        let apply = f.plan(Action::Apply)?;
        storage::commit(&apply.changes, &f.backups, true, || Ok(()))?;
        let deleted = [OPENING, TRACKS[0].0];
        for name in deleted {
            fs::remove_file(f.videos.join(name))?;
        }
        let other = f.backups.join("other_JA.srt");
        fs::write(&other, b"unrelated")?;
        assert_eq!(f.plan(Action::Status)?.installed, TRACKS.len() - 2);
        let restore = f.plan(Action::Restore)?;
        assert_eq!(restore.changes.len(), TRACKS.len() - 2);
        let reinstall = f.plan(Action::Apply)?;
        assert_eq!(reinstall.changes.len(), 2);
        for name in deleted {
            assert!(f.backups.join(name).is_file());
            assert!(!f.videos.join(name).try_exists()?);
        }

        let cleanup = storage::commit(&reinstall.changes, &f.backups, true, || Ok(()))?;
        assert_eq!(cleanup.removed, 2);
        assert!(f.plan(Action::Apply)?.changes.is_empty());
        for (&(name, srt), original) in TRACKS.iter().zip(&apply.changes) {
            assert_eq!(fs::read(f.videos.join(name))?, srt);
            let saved = storage::read_optional(&f.backups.join(name))?;
            if deleted.contains(&name) {
                assert!(saved.is_none());
            } else {
                assert_eq!(saved, original.before);
            }
        }
        let restore = f.plan(Action::Restore)?;
        let cleanup = storage::commit(&restore.changes, &f.backups, false, || Ok(()))?;
        assert_eq!(cleanup.removed, TRACKS.len() - 2);
        for (&(name, _), original) in TRACKS.iter().zip(&apply.changes) {
            let current = storage::read_optional(&original.path)?;
            if deleted.contains(&name) {
                assert!(current.is_none());
            } else {
                assert_eq!(current, original.before);
            }
        }
        assert_eq!(fs::read(other)?, b"unrelated");
        Ok(())
    }

    #[test]
    fn stale_backup_cleanup_is_checked_and_rolled_back_with_the_subtitle() -> Result<()> {
        let f = Fixture::new(Some(b"old opening"))?;
        let apply = f.plan(Action::Apply)?;
        storage::commit(&apply.changes, &f.backups, true, || Ok(()))?;
        let opening = f.videos.join(OPENING);
        let backup = f.backups.join(OPENING);
        fs::remove_file(&opening)?;
        let retry = f.plan(Action::Apply)?;
        let install = || storage::commit(&retry.changes, &f.backups, true, || Ok(()));
        fs::write(&backup, b"new backup")?;
        assert!(install().is_err());
        assert_eq!(fs::read(&backup)?, b"new backup");
        assert!(!opening.try_exists()?);
        fs::write(&backup, b"old opening")?;
        fs::write(&opening, b"file returned")?;
        assert!(install().is_err());
        assert_eq!(fs::read(&opening)?, b"file returned");
        assert_eq!(fs::read(&backup)?, b"old opening");

        fs::remove_file(&opening)?;
        let result = storage::commit(&retry.changes, &f.backups, true, || {
            if opening.try_exists()? {
                assert!(!backup.try_exists()?);
                anyhow::bail!("模拟重装后索引变化");
            }
            Ok(())
        });
        assert!(format!("{:#}", result.unwrap_err()).contains("模拟重装后索引变化"));
        assert!(!opening.try_exists()?);
        assert_eq!(fs::read(&backup)?, b"old opening");
        assert_eq!(install()?.removed, 1);
        assert!(!backup.try_exists()?);
        assert!(opening.is_file());
        Ok(())
    }

    #[test]
    fn failed_install_and_restore_roll_back_new_opening() -> Result<()> {
        let f = Fixture::new(None)?;
        let opening = f.videos.join(OPENING);
        let apply = f.plan(Action::Apply)?;
        let step = Cell::new(0);
        let result = storage::commit(&apply.changes, &f.backups, true, || {
            step.set(step.get() + 1);
            ensure!(step.get() != 3, "模拟更新");
            Ok(())
        });
        assert!(result.is_err() && step.get() == 3);
        assert!(!opening.exists());
        let retry = f.plan(Action::Apply)?;
        storage::commit(&retry.changes, &f.backups, true, || Ok(()))?;
        let restore = f.plan(Action::Restore)?;
        let result = storage::commit(&restore.changes, &f.backups, false, || {
            ensure!(opening.exists(), "模拟还原后更新");
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(f.plan(Action::Status)?.installed, TRACKS.len());
        assert_eq!(fs::read_dir(&f.backups)?.count(), TRACKS.len() - 1);
        assert!(!Backup::Subtitle(OPENING).path(&f.backups).exists());
        Ok(())
    }

    #[test]
    fn restore_leaves_edited_opening_without_a_backup_alone() -> Result<()> {
        let f = Fixture::new(None)?;
        let apply = f.plan(Action::Apply)?;
        storage::commit(&apply.changes, &f.backups, true, || Ok(()))?;
        let path = f.videos.join(OPENING);
        let saved = Backup::Subtitle(OPENING).path(&f.backups);
        assert!(!saved.exists());
        fs::write(&path, b"custom replacement")?;
        let restore = f.plan(Action::Restore)?;
        assert!(restore.changes.iter().all(|c| c.path != path));
        let cleanup = storage::commit(&restore.changes, &f.backups, false, || Ok(()))?;
        assert_eq!(fs::read(path)?, b"custom replacement");
        assert!(!saved.exists());
        assert!(cleanup.warnings.is_empty());
        assert_eq!(cleanup.removed, TRACKS.len() - 1);
        Ok(())
    }

    #[test]
    fn user_edits_and_changes_to_the_planned_backup_are_preserved() -> Result<()> {
        let f = Fixture::new(Some(b"old"))?;
        let opening = f.videos.join(OPENING);
        let backup = Backup::Subtitle(OPENING).path(&f.backups);
        let apply = f.plan(Action::Apply)?;
        storage::commit(&apply.changes, &f.backups, true, || Ok(()))?;
        let saved = fs::read(&backup)?;
        let chinese = fs::read(&opening)?;
        fs::write(&opening, b"edited by user")?;
        for action in [Action::Apply, Action::Restore] {
            assert!(f.plan(action).is_err());
        }
        assert_eq!(fs::read(&opening)?, b"edited by user");
        assert_eq!(fs::read(&backup)?, saved);
        fs::write(&opening, &chinese)?;
        let restore = f.plan(Action::Restore)?;
        fs::write(&backup, &saved[..saved.len() - 1])?;
        assert!(storage::commit(&restore.changes, &f.backups, false, || Ok(())).is_err());
        assert_eq!(fs::read(&opening)?, chinese);
        Ok(())
    }

    #[test]
    fn one_byte_change_blocks_restore_even_after_planning() -> Result<()> {
        let f = Fixture::new(Some(b"original"))?;
        let apply = f.plan(Action::Apply)?;
        storage::commit(&apply.changes, &f.backups, true, || Ok(()))?;
        let restore = f.plan(Action::Restore)?;
        for name in [TRACKS[0].0, OPENING] {
            let path = f.videos.join(name);
            let installed = fs::read(&path)?;
            let mut modified = installed.clone();
            modified[0] ^= 1;
            fs::write(&path, &modified)?;
            assert!(f.plan(Action::Restore).is_err());
            assert!(storage::commit(&restore.changes, &f.backups, false, || Ok(())).is_err());
            assert_eq!(fs::read(&path)?, modified);
            assert_eq!(fs::read_dir(&f.backups)?.count(), TRACKS.len());
            fs::write(&path, &installed)?;
        }
        assert_eq!(f.plan(Action::Restore)?.changes.len(), TRACKS.len());
        Ok(())
    }

    #[test]
    fn mismatched_chapter_backup_prevents_restore() -> Result<()> {
        let f = Fixture::new(None)?;
        let apply = f.plan(Action::Apply)?;
        storage::commit(&apply.changes, &f.backups, true, || Ok(()))?;
        let backup = Backup::Subtitle(TRACKS[0].0).path(&f.backups);
        fs::write(&backup, b"bad timing")?;
        assert!(f.plan(Action::Restore).is_err());
        Ok(())
    }

    #[test]
    fn mismatched_chapter_timing_prevents_install() -> Result<()> {
        let f = Fixture::new(None)?;
        fs::write(f.videos.join(TRACKS[0].0), b"new timings")?;
        assert!(f.plan(Action::Apply).is_err());
        assert!(!f.backups.exists());
        assert!(!f.videos.join(OPENING).exists());
        Ok(())
    }
}
