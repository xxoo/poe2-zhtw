//! Every write is confined to a fresh directory, even for an installed patch.
use super::*;
use std::{cell::Cell, collections::BTreeMap, fs};

fn exercise(root: &Path, backups: &Path, idx: &Index) -> Result<()> {
    let prepare = |action| Plan::prepare(root, backups, idx, action);
    let perform = |action| -> Result<usize> {
        let plan = prepare(action)?;
        if !plan.changes.is_empty() {
            let cleanup =
                storage::commit(&plan.changes, backups, action == Action::Apply, || Ok(()))?;
            assert!(cleanup.warnings.is_empty());
            if action == Action::Restore {
                assert_eq!(cleanup.removed, plan.changes.len());
            } else {
                assert_eq!(cleanup.removed, 0);
            }
        }
        Ok(plan.changes.len())
    };
    let snapshot = || -> Result<BTreeMap<PathBuf, Vec<u8>>> {
        [LANGUAGES, ICONS]
            .into_iter()
            .map(|key| {
                let path = index::checked_file(root, &idx[key].bundle)?;
                let bytes = read(&path)?;
                Ok((path, bytes))
            })
            .collect()
    };
    let originals = snapshot()?;
    let status = prepare(Action::Status)?;
    assert_eq!(status.installed, 0);
    ensure!(snapshot()? == originals, "只读检查改动了文件");

    // Simulate a failed installation and an interruption between bundles.
    let install = prepare(Action::Apply)?;
    let checked = Cell::new(0);
    let result = storage::commit(&install.changes, backups, true, || {
        checked.set(checked.get() + 1);
        ensure!(checked.get() < 3, "模拟安装期间 Steam 更新");
        Ok(())
    });
    assert!(result.is_err() && checked.get() == 3);
    ensure!(snapshot()? == originals, "安装中止后未能恢复原版");
    storage::commit(&install.changes[..1], backups, true, || Ok(()))?;
    assert_eq!(perform(Action::Apply)?, status.total - 1);
    assert_eq!(prepare(Action::Status)?.installed, status.total);
    let installed = snapshot()?;
    let path = backups.join("languages.bak");
    let saved = read(&path)?;
    assert_eq!(fs::read_dir(backups)?.count(), status.total);
    assert_eq!(perform(Action::Apply)?, 0);
    assert_eq!(read(&path)?, saved);
    assert!(Plan::prepare(root, &root.join("missing"), idx, Action::Restore).is_err());

    // Reject a mismatched patched hash, a corrupt payload, and even a changed
    // reserved bundle header byte that doesn't affect the decoded data.
    for pos in [0, 32, 32 + 44] {
        let mut bad = saved.clone();
        bad[pos] ^= 1;
        fs::write(&path, &bad)?;
        assert!(perform(Action::Restore).is_err());
        assert_eq!(read(&path)?, bad);
        ensure!(snapshot()? == installed, "备份不匹配时改动了游戏资源");
    }
    fs::write(&path, &saved)?;

    let history = backups.join("history.bak");
    fs::write(&history, b"unrelated")?;
    assert_eq!(perform(Action::Restore)?, status.total);
    assert_eq!(perform(Action::Restore)?, 0);
    assert_eq!(fs::read_dir(backups)?.count(), 1);
    assert_eq!(read(&history)?, b"unrelated");
    ensure!(snapshot()? == originals, "未能还原至最初的 Steam 文件");
    assert_eq!(perform(Action::Apply)?, status.total);
    ensure!(snapshot()? == installed, "重新安装后的文件不一致");
    assert_eq!(perform(Action::Restore)?, status.total);
    assert_eq!(fs::read_dir(backups)?.count(), 1);
    assert_eq!(read(&history)?, b"unrelated");
    ensure!(snapshot()? == originals, "二次还原失败");
    Ok(())
}

pub fn synthetic(files: [(&'static str, Vec<u8>); 2]) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let mut idx = Index::new();
    for (key, clean) in files {
        let bundle = PathBuf::from(format!("{}.bin", idx.len()));
        fs::write(root.join(&bundle), bundle::fixture(&clean))?;
        idx.insert(
            key,
            Resource {
                bundle,
                range: 0..clean.len(),
                decoded_len: clean.len(),
            },
        );
    }
    exercise(&root, &root.join("backups"), &idx)
}

pub fn synthetic_shared(files: [(&'static str, Vec<u8>); 2]) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let mut idx = Index::new();
    let mut plain = Vec::new();
    let size = files.iter().map(|(_, data)| data.len()).sum();
    for (key, data) in files {
        let start = plain.len();
        plain.extend(data);
        idx.insert(
            key,
            Resource {
                bundle: PathBuf::from("shared.bin"),
                range: start..plain.len(),
                decoded_len: size,
            },
        );
    }
    fs::write(root.join("shared.bin"), bundle::fixture(&plain))?;
    exercise(&root, &root.join("backups"), &idx)
}

#[test]
#[ignore = "uses the local Steam installation as a read-only source"]
fn steam_copy_roundtrip() -> Result<()> {
    let game = env::var_os("POE2_TEST_GAME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap()
                .to_owned()
        })
        .canonicalize()?;
    let source = game.join("Bundles2").canonicalize()?;
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?.join("Bundles2");
    let backups = dir.path().join(".poe2-zhtw-backups");
    let compressed = read(&source.join("_.index.bin"))?;
    let idx = index::read(&Bundle::parse(&compressed)?.decode()?)?;
    for r in idx.values() {
        let dest = root.join(&r.bundle);
        fs::create_dir_all(dest.parent().unwrap())?;
        fs::copy(index::checked_file(&source, &r.bundle)?, dest)?;
    }
    check_assets(&root, &idx)?;
    // If the Japanese patch is already installed, reconstruct the original
    // only inside the test directory, using the verified source backup.
    let initial = Plan::prepare(
        &root,
        &game.join(".poe2-zhtw-backups"),
        &idx,
        Action::Restore,
    )?;
    for c in initial.changes {
        fs::write(c.path, c.after.unwrap())?;
    }
    // Exercise the real CLI paths on copies only. Reconstruct the original
    // subtitle files first if the source already has the complete patch.
    let isolated = root.parent().unwrap();
    let videos = isolated.join("Art/Videos");
    fs::create_dir_all(&videos)?;
    let mut source_plan = Plan::default();
    subtitles::prepare(
        &game,
        &game.join(".poe2-zhtw-backups"),
        Action::Restore,
        &mut source_plan,
    )?;
    let mut originals = Vec::new();
    for &(name, _) in subtitles::TRACKS {
        let source = game.join("Art/Videos").join(name);
        let dest = videos.join(name);
        let original = match source_plan.changes.iter().find(|c| c.path == source) {
            Some(c) => c.after.clone(),
            None => storage::read_optional(&source)?,
        };
        if let Some(bytes) = &original {
            fs::write(&dest, bytes)?;
        }
        originals.push((dest, original));
    }
    fs::write(root.join("_.index.bin"), &compressed)?;
    let fingerprint = |key: &str| -> Result<_> { Ok(digest(&read(&root.join(&idx[key].bundle))?)) };
    let original = [fingerprint(LANGUAGES)?, fingerprint(ICONS)?];
    run(isolated, Action::Status)?;
    assert!(!backups.try_exists()?);
    // A failed combined install must roll back both bundles and loose files.
    let mut all = Plan::prepare(&root, &backups, &idx, Action::Apply)?;
    subtitles::prepare(isolated, &backups, Action::Apply, &mut all)?;
    let step = Cell::new(0);
    let failed = storage::commit(&all.changes, &backups, true, || {
        step.set(step.get() + 1);
        ensure!(step.get() != 3, "模拟写入字幕后索引变化");
        Ok(())
    });
    assert!(failed.is_err() && step.get() == 3);
    assert_eq!([fingerprint(LANGUAGES)?, fingerprint(ICONS)?], original);
    for (path, data) in &originals {
        assert_eq!(&storage::read_optional(path)?, data);
    }
    drop(all);
    // The previous release may already have installed just the UI.
    let ui = Plan::prepare(&root, &backups, &idx, Action::Apply)?;
    storage::commit(&ui.changes, &backups, true, || Ok(()))?;
    let saved_ui = read(&backups.join("languages.bak"))?;
    run(isolated, Action::Apply)?;
    assert_ne!(fingerprint(LANGUAGES)?, original[0]);
    assert_ne!(fingerprint(ICONS)?, original[1]);
    for (path, old) in &originals {
        assert_ne!(&storage::read_optional(path)?, old);
        let backup = backups.join(path.file_name().unwrap());
        assert_eq!(&storage::read_optional(&backup)?, old);
    }
    run(isolated, Action::Apply)?;
    assert_eq!(read(&backups.join("languages.bak"))?, saved_ui);
    assert_eq!(
        fs::read_dir(&backups)?.count(),
        ui.total + originals.iter().filter(|(_, old)| old.is_some()).count()
    );
    run(isolated, Action::Restore)?;
    for (key, expected) in [LANGUAGES, ICONS].into_iter().zip(original) {
        assert_eq!(fingerprint(key)?, expected);
    }
    for (path, data) in &originals {
        assert_eq!(&storage::read_optional(path)?, data);
    }
    assert_eq!(fs::read_dir(&backups)?.count(), 0);
    // Simulate a deleted custom opening on a Steam copy with both bundles patched.
    let opening = videos.join(subtitles::OPENING);
    let saved = backups.join(subtitles::OPENING);
    fs::write(&opening, b"custom opening")?;
    run(isolated, Action::Apply)?;
    fs::remove_file(&opening)?;
    run(isolated, Action::Status)?;
    assert_eq!(read(&saved)?, b"custom opening");
    run(isolated, Action::Apply)?;
    assert!(opening.is_file() && !saved.try_exists()?);
    assert_eq!(read(&backups.join("languages.bak"))?, saved_ui);
    run(isolated, Action::Restore)?;
    assert!(!opening.try_exists()?);
    assert_eq!(fs::read_dir(&backups)?.count(), 0);
    assert_eq!([fingerprint(LANGUAGES)?, fingerprint(ICONS)?], original);
    exercise(&root, &backups, &idx)
}

#[test]
fn missing_bundles_stops_every_action_before_writes() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let game = temp.path().canonicalize()?;
    for action in [Action::Status, Action::Apply, Action::Restore] {
        let err = run(&game, action).unwrap_err();
        assert!(err.to_string().contains("找不到 Bundles2"));
    }
    assert_eq!(fs::read_dir(&game)?.count(), 0);
    Ok(())
}
