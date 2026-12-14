use super::*;
use crate::{
    bundle, patch,
    storage::{digest, read_optional},
    subtitles::{OPENING, TRACKS},
};
use archive::{Space, key};
use std::collections::BTreeMap;

#[test]
fn fits_exactly_or_leaves_a_complete_free_header() {
    let mut s = Space {
        end: 500,
        free: BTreeMap::from([(28, 115), (150, 116), (275, 130)]),
    };
    assert_eq!(s.allocate(100).unwrap(), 150);
    assert_eq!(s.free[&250], 16);
    assert_eq!(s.allocate(115).unwrap(), 28);
    assert_eq!(s.allocate(129).unwrap(), 500);
    assert_eq!(s.end, 629);
    assert_eq!(s.free.len(), 2);
}

#[test]
fn merges_both_neighbors_before_allocation() {
    let mut s = Space {
        end: 400,
        free: BTreeMap::from([(28, 100), (200, 180)]),
    };
    s.release(128, 72).unwrap();
    assert_eq!(s.free.len(), 1);
    assert!(s.release(120, 50).is_err());
    assert_eq!(s.allocate(352).unwrap(), 28);
    assert!(s.free.is_empty());
    assert_eq!(s.end, 400);
}

// A small standalone game archive with a real index, bundle wrappers, a
// nested directory, one existing Japanese subtitle and six absent tracks.
struct Fixture {
    _temp: tempfile::TempDir,
    game: PathBuf,
    pack: PathBuf,
    backups: PathBuf,
    original: Vec<u8>,
}

fn record(buf: &mut Vec<u8>, version: u32, name: &str, body: &[u8], entries: &[(u32, u64)]) -> u64 {
    let at = buf.len();
    let dir = !entries.is_empty();
    buf.extend(0u32.to_le_bytes());
    buf.extend(if dir { b"PDIR" } else { b"FILE" });
    buf.extend((name.len() as u32 + 1).to_le_bytes());
    if dir {
        buf.extend((entries.len() as u32).to_le_bytes());
    }
    let mut entries = entries.to_vec();
    entries.sort();
    let hashes = entries
        .iter()
        .flat_map(|(_, off)| {
            let off = *off as usize;
            let start = off
                + if &buf[off + 4..off + 8] == b"PDIR" {
                    16
                } else {
                    12
                };
            buf[start..start + 32].iter().copied()
        })
        .collect::<Vec<_>>();
    buf.extend(digest(if dir { &hashes } else { body }));
    for ch in name.bytes().chain([0]) {
        buf.extend((ch as u16).to_le_bytes());
        if version == 4 {
            buf.extend([0, 0]);
        }
    }
    for (id, offset) in entries {
        buf.extend(id.to_le_bytes());
        buf.extend(offset.to_le_bytes());
    }
    buf.extend(body);
    let len = buf.len() - at;
    buf[at..at + 4].copy_from_slice(&(len as u32).to_le_bytes());
    at as u64
}

fn resources() -> [Vec<u8>; 3] {
    let [lang, icons] = patch::tests::fixtures();
    let ui = "Noto Sans CJK TC"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<u8>>();
    let mut strings = 1u32.to_le_bytes().to_vec();
    strings.extend(8u64.to_le_bytes());
    strings.extend((8u64 + if cfg!(target_os = "macos") { 36 } else { 18 }).to_le_bytes());
    strings.extend([0xbb; 8]);
    for c in "GameName\0流亡黯道2\0".chars() {
        if cfg!(target_os = "macos") {
            strings.extend((c as u32).to_le_bytes());
        } else {
            strings.extend((c as u16).to_le_bytes());
        }
    }
    let mut first = lang.clone();
    let mut rows = Vec::new();
    for (name, id, offset, len) in [
        (index::LANGUAGES, 0u32, 0, lang.len()),
        (index::ICONS, 1, 0, icons.len()),
    ] {
        rows.extend(index::hash(name).to_le_bytes());
        rows.extend(id.to_le_bytes());
        rows.extend((offset as u32).to_le_bytes());
        rows.extend((len as u32).to_le_bytes());
    }
    for (name, data) in [
        (index::FONT, b"OTTO".as_slice()),
        (index::UI, &ui),
        (index::CLIENT, &strings),
    ] {
        rows.extend(index::hash(name).to_le_bytes());
        rows.extend(0u32.to_le_bytes());
        rows.extend((first.len() as u32).to_le_bytes());
        rows.extend((data.len() as u32).to_le_bytes());
        first.extend(data);
    }
    let mut idx = 2u32.to_le_bytes().to_vec();
    for (name, length) in [("Tiny", first.len()), ("Folders/art", icons.len())] {
        idx.extend((name.len() as u32).to_le_bytes());
        idx.extend(name.as_bytes());
        idx.extend((length as u32).to_le_bytes());
    }
    idx.extend(5u32.to_le_bytes());
    idx.extend(rows);
    idx.extend(1u32.to_le_bytes());
    idx.extend(0xf42a94e69cff42fe_u64.to_le_bytes());
    idx.extend([0; 12]);
    [
        bundle::fixture(&idx),
        bundle::fixture(&first),
        bundle::fixture(&icons),
    ]
}

impl Fixture {
    fn new(version: u32, free: u32) -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let game = temp.path().canonicalize()?;
        let pack = game.join("Content.ggpk");
        let backups = game.join(".poe2-zhtw-backups");
        let mut b = 28u32.to_le_bytes().to_vec();
        b.extend(b"GGPK");
        b.extend(version.to_le_bytes());
        b.extend([0; 16]);
        let [idx, tiny, art] = resources();
        let f = |b: &mut Vec<u8>, name: &str, bytes: &[u8]| {
            (key(name), record(b, version, name, bytes, &[]))
        };
        let d = |b: &mut Vec<u8>, name: &str, e: &[(u32, u64)]| {
            (key(name), record(b, version, name, &[], e))
        };
        let idx = f(&mut b, "_.index.bin", &idx);
        let tiny = f(&mut b, "Tiny.bundle.bin", &tiny);
        let art = f(&mut b, "art.bundle.bin", &art);
        let folders = d(&mut b, "Folders", &[art]);
        let bundles = d(&mut b, "Bundles2", &[idx, tiny, folders]);
        let old = std::str::from_utf8(TRACKS[0].1)?.replace('\u{feff}', "");
        let subtitle = f(&mut b, TRACKS[0].0, old.as_bytes());
        let untouched = f(&mut b, "Other.srt", b"not part of the patch");
        let videos = d(&mut b, "Videos", &[subtitle, untouched]);
        let videos = d(&mut b, "Art", &[videos]);
        let root = d(&mut b, "", &[bundles, videos]);
        b[12..20].copy_from_slice(&root.1.to_le_bytes());
        if free > 0 {
            let p = b.len();
            b[20..28].copy_from_slice(&(p as u64).to_le_bytes());
            b.extend(free.to_le_bytes());
            b.extend(b"FREE");
            b.extend(0u64.to_le_bytes());
            b.resize(p + free as usize, 0x4d);
        }
        fs::write(&pack, &b)?;
        Ok(Self {
            _temp: temp,
            game,
            pack,
            backups,
            original: b,
        })
    }

    fn run(&self, action: Action, name: &str) -> Result<()> {
        record_step(&self.game, action, &self.game.join(name), None)
    }

    fn check(&self, installed: bool) -> Result<()> {
        let f = File::open(&self.pack)?;
        let a = Archive::scan(&f)?;
        for &(name, srt) in TRACKS {
            let data = a.read(&f, &Path::new("Art/Videos").join(name))?;
            if installed {
                assert_eq!(data.as_deref(), Some(srt));
            } else if name != TRACKS[0].0 {
                assert!(data.is_none());
            } else {
                assert_eq!(data.as_deref(), Some(&srt[3..]));
            }
        }
        assert_eq!(
            a.required(&f, Path::new("Art/Videos/Other.srt"))?,
            b"not part of the patch"
        );
        assert_eq!(
            fs::read_dir(&self.backups)?.count(),
            if installed { 3 } else { 0 }
        );
        if installed {
            assert_eq!(fs::read(self.backups.join(TRACKS[0].0))?, &TRACKS[0].1[3..]);
        }
        Ok(())
    }
}

#[test]
fn v3_and_v4_full_cycle_and_reverse_diffs() -> Result<()> {
    assert_eq!(key("Act2_Transition_JA.srt"), 128854952);
    for (v, free) in [(3, 0), (4, 32768)] {
        let f = Fixture::new(v, free)?;
        run(&f.game, Action::Status)?;
        assert!(!f.backups.exists());
        f.run(Action::Apply, "install.diff")?;
        f.check(true)?;
        let patched = fs::read(&f.pack)?;
        if free == 0 {
            assert!(patched.len() > f.original.len());
        } else {
            assert!(patched.len() < f.original.len());
        }
        f.run(Action::Apply, "unused.diff")?;
        assert!(!f.game.join("unused.diff").exists());
        assert_eq!(fs::read(&f.pack)?, patched);
        f.run(Action::Restore, "restore.diff")?;
        f.check(false)?;
        let restored = fs::read(&f.pack)?;
        assert_eq!(restored.len(), f.original.len() - free as usize);
        let install = f.game.join("install.diff");
        // A test diff cannot stand in for a production recovery journal.
        assert!(Journal::decode(&fs::read(&install)?).is_err());
        assert!(undo(&f.game, &install).is_err());
        assert_eq!(fs::read(&f.pack)?, restored);
        undo(&f.game, &f.game.join("restore.diff"))?;
        assert_eq!(fs::read(&f.pack)?, patched);
        f.check(true)?;
        undo(&f.game, &install)?;
        assert_eq!(fs::read(&f.pack)?, f.original);
        f.check(false)?;
    }
    Ok(())
}

#[test]
fn corrupt_or_overlapping_free_chain_is_rejected() -> Result<()> {
    let f = Fixture::new(4, 1024)?;
    let mut data = f.original.clone();
    let at = data.len() - 1024;
    data[at + 8..at + 16].copy_from_slice(&(at as u64).to_le_bytes());
    fs::write(&f.pack, &data)?;
    assert!(f.run(Action::Apply, "invalid.diff").is_err());
    assert_eq!(fs::read(&f.pack)?, data);
    assert!(!f.backups.exists());
    data[at + 8..at + 16].fill(0);
    data[12..20].copy_from_slice(&(at as u64).to_le_bytes());
    fs::write(&f.pack, &data)?;
    assert!(Archive::scan(&File::open(&f.pack)?).is_err());
    Ok(())
}

#[test]
fn interrupted_write_and_recovery_restore_backups_too() -> Result<()> {
    let f = Fixture::new(4, 32768)?;
    fs::create_dir(&f.backups)?;
    fs::write(f.backups.join(OPENING), b"old custom file")?;
    let bytes = planned_pending(&f.game)?;
    f.run(Action::Apply, "a.diff")?;
    assert!(read_optional(&f.backups.join(OPENING))?.is_none());
    let pending = f.backups.join(PENDING);

    let mut corrupt = bytes.clone();
    corrupt[48] ^= 1;
    fs::write(&pending, corrupt)?;
    let patched = fs::read(&f.pack)?;
    assert!(recover(&f.game).is_err());
    assert_eq!(fs::read(&f.pack)?, patched);
    fs::write(&pending, bytes)?;
    // Simulate interruption with a partially updated root of the free chain.
    let mut partial = patched.clone();
    partial[20..24].copy_from_slice(&f.original[20..24]);
    fs::write(&f.pack, &partial)?;
    assert!(run(&f.game, Action::Restore).is_err());
    recover(&f.game)?;
    // The discarded filler bytes after the FREE header have no semantics.
    let end = f.original.len() - 32768 + 16;
    let recovered = fs::read(&f.pack)?;
    assert_eq!(recovered.len(), f.original.len());
    assert_eq!(&recovered[..end], &f.original[..end]);
    Archive::scan(&File::open(&f.pack)?)?;
    assert_eq!(fs::read(f.backups.join(OPENING))?, b"old custom file");
    assert!(!pending.exists());
    Ok(())
}

#[test]
fn backup_tamper_or_existing_diff_never_changes_archive() -> Result<()> {
    let f = Fixture::new(3, 4096)?;
    fs::write(f.game.join("taken"), b"keep")?;
    assert!(f.run(Action::Apply, "taken").is_err());
    assert_eq!(fs::read(f.game.join("taken"))?, b"keep");
    assert_eq!(fs::read(&f.pack)?, f.original);
    f.run(Action::Apply, "ok.diff")?;
    let before = fs::read(&f.pack)?;
    let file = f.backups.join("icons.bak");
    let mut backup = fs::read(&file)?;
    backup[0] ^= 1;
    fs::write(&file, &backup)?;
    assert!(f.run(Action::Restore, "bad.diff").is_err());
    assert!(undo(&f.game, &f.game.join("ok.diff")).is_err());
    assert!(!f.game.join("bad.diff").exists());
    assert_eq!(fs::read(&f.pack)?, before);
    assert_eq!(fs::read(file)?, backup);
    Ok(())
}

#[test]
fn failed_validation_rolls_back_an_append_and_backup_files() -> Result<()> {
    let f = Fixture::new(4, 0)?;
    let handle = File::options().read(true).write(true).open(&f.pack)?;
    let mut a = Archive::scan(&handle)?;
    let mut plan = Plan::default();
    subtitles::prepare_from(
        Path::new("Art/Videos"),
        &f.backups,
        Action::Apply,
        &mut plan,
        |p| a.read(&handle, p),
    )?;
    let from = Stamp::from(&a);
    let writes = a.plan(&plan.changes)?;
    let to = Stamp::from(&a);
    assert!(to.len > from.len);
    fs::create_dir(&f.backups)?;
    let d = Journal::plan(&handle, from, to, writes, &f.backups, &plan.changes, true)?;
    let err = d
        .commit(&handle, &f.backups, |_| {
            assert_eq!(handle.metadata()?.len(), to.len);
            assert!(f.backups.join(PENDING).is_file());
            assert!(f.backups.join(TRACKS[0].0).is_file());
            anyhow::bail!("模拟归档写后校验失败")
        })
        .unwrap_err();
    assert!(format!("{err:#}").contains("模拟归档写后校验失败"));
    drop(handle);
    assert_eq!(fs::read(&f.pack)?, f.original);
    assert_eq!(fs::read_dir(&f.backups)?.count(), 0);
    Ok(())
}

#[test]
fn recovery_checks_the_unmodified_directory_before_writing() -> Result<()> {
    let f = Fixture::new(4, 32768)?;
    let bytes = planned_pending(&f.game)?;
    f.run(Action::Apply, "apply.diff")?;
    let mut data = fs::read(&f.pack)?;
    let root = u64::from_le_bytes(data[12..20].try_into()?) as usize;
    data[root + 16] ^= 1;
    fs::write(&f.pack, &data)?;
    fs::write(f.backups.join(PENDING), bytes)?;
    assert!(recover(&f.game).is_err());
    assert_eq!(fs::read(&f.pack)?, data);
    assert!(f.backups.join(PENDING).is_file());
    assert!(f.backups.join("languages.bak").is_file());
    Ok(())
}

#[test]
fn stale_diff_cannot_truncate_an_appended_update() -> Result<()> {
    use std::io::Write;
    let f = Fixture::new(3, 0)?;
    f.run(Action::Apply, "apply.diff")?;
    File::options()
        .append(true)
        .open(&f.pack)?
        .write_all(b"new client data")?;
    let before = fs::read(&f.pack)?;
    assert!(undo(&f.game, &f.game.join("apply.diff")).is_err());
    assert_eq!(fs::read(&f.pack)?, before);
    Ok(())
}

#[test]
fn conflicting_installs_and_double_writers_are_refused() -> Result<()> {
    let f = Fixture::new(3, 128)?;
    let lock = Pack::open(&f.game, true)?;
    assert!(Pack::open(&f.game, true).is_err());
    drop(lock);
    fs::create_dir(f.game.join("Bundles2"))?;
    fs::write(f.game.join("Bundles2/_.index.bin"), b"loose index")?;
    assert!(crate::run(&f.game, Action::Apply).is_err());
    assert_eq!(fs::read(&f.pack)?, f.original);
    assert!(!f.backups.exists());
    Ok(())
}

fn planned_pending(game: &Path) -> Result<Vec<u8>> {
    let pack = Pack::open(game, false)?;
    let (journal, _) = pack.prepare(Action::Apply)?.context("没有修改计划")?;
    journal.pending_bytes()
}

fn record_step(game: &Path, action: Action, output: &Path, program: Option<&Path>) -> Result<()> {
    let pack = Pack::open(game, true)?;
    let Some((journal, plan)) = pack.prepare(action)? else {
        return Ok(());
    };
    journal.record_test_diff(&pack.file, output)?;
    if let Some(binary) = program {
        // Check the packaged binary independently. Only this test harness
        // knows how to create or consume the saved byte-for-byte diff.
        drop(pack);
        let command = if action == Action::Apply {
            "apply"
        } else {
            "restore"
        };
        let status = std::process::Command::new(binary)
            .arg(command)
            .arg("--game")
            .arg(game)
            .status()?;
        ensure!(status.success(), "正式版执行失败");
        let pack = Pack::open(game, false)?;
        Journal::test_undo_plan(&pack.file, &pack.backups, output)?;
    } else {
        pack.commit(game, action, journal, &plan)?;
    }
    Ok(())
}

fn undo(game: &Path, input: &Path) -> Result<()> {
    let pack = Pack::open(game, true)?;
    let inv = Journal::test_undo_plan(&pack.file, &pack.backups, input)?;
    pack.unchanged()?;
    inv.commit(&pack.file, &pack.backups, |_| Ok(()))
}

// Explicit, throwaway GGPK copy only. Run this ignored test in four separate
// steps to allow independent hashing of each intermediate archive. Set
// POE2_TEST_GGPK_COPY, POE2_TEST_DIFF_DIR, POE2_TEST_STEP and optionally
// POE2_TEST_PROGRAM to exercise the actual release binary on the same copy.
#[test]
#[ignore = "mutates an explicitly selected disposable GGPK test copy"]
fn standalone_copy_step() -> Result<()> {
    let env = |k: &str| std::env::var(k).with_context(|| format!("缺少测试环境变量 {k}"));
    let game = PathBuf::from(env("POE2_TEST_GGPK_COPY")?).canonicalize()?;
    ensure!(
        !game.join("Path of Exile 2.app").exists()
            && !game.join("PathOfExile.exe").exists()
            && !game.join("HashCache.dat").exists(),
        "仅限独立测试副本"
    );
    let dir = PathBuf::from(env("POE2_TEST_DIFF_DIR")?).canonicalize()?;
    let install = dir.join("install.diff");
    let restore = dir.join("restore.diff");
    let program = std::env::var_os("POE2_TEST_PROGRAM").map(PathBuf::from);
    match env("POE2_TEST_STEP")?.as_str() {
        "apply" => record_step(&game, Action::Apply, &install, program.as_deref()),
        "restore" => record_step(&game, Action::Restore, &restore, program.as_deref()),
        "undo-restore" => undo(&game, &restore),
        "undo-install" => undo(&game, &install),
        _ => anyhow::bail!("未知的测试操作"),
    }
}

#[test]
fn trim_follows_physical_adjacency_and_stops_at_live_data() -> Result<()> {
    let start = 1000;
    let chunk = 0x6000_0000u32;
    let last = start + 2 * u64::from(chunk);
    let mut s = Space {
        end: last + 16,
        free: BTreeMap::new(),
    };
    s.release(28, 32)?;
    s.release(last, 16)?;
    s.release(start, chunk)?;
    s.trim_tail();
    assert_eq!(s.end, last);
    // Releasing the intervening record joins two regions whose total size
    // cannot fit in one GGPK record. Both must disappear, even unmerged.
    s.release(start + u64::from(chunk), chunk)?;
    assert_eq!(s.free.len(), 3);
    s.trim_tail();
    assert_eq!(s.end, start);
    assert_eq!(s.free, BTreeMap::from([(28, 32)]));
    assert_eq!(s.allocate(32)?, 28);
    assert_eq!(s.allocate(48)?, start);
    assert_eq!(s.end, start + 48);
    Ok(())
}

#[test]
fn unordered_tail_chain_is_removed_and_restored_by_test_diff() -> Result<()> {
    let f = Fixture::new(4, 0)?;
    let mut data = f.original.clone();
    let start = data.len() as u64;
    let mid = start + 40;
    let last = mid + 40000;
    data[20..28].copy_from_slice(&mid.to_le_bytes());
    for (size, next) in [(40u32, 0), (40000, last), (80, start)] {
        let end = data.len() + size as usize;
        data.extend(size.to_le_bytes());
        data.extend(b"FREE");
        data.extend(next.to_le_bytes());
        data.resize(end, 0xa7);
    }
    fs::write(&f.pack, &data)?;
    run(&f.game, Action::Status)?;
    assert_eq!(fs::read(&f.pack)?, data);
    for (action, name) in [(Action::Apply, "i.diff"), (Action::Restore, "r.diff")] {
        f.run(action, name)?;
        f.check(action == Action::Apply)?;
        let s = Archive::scan(&File::open(&f.pack)?)?.space;
        assert!(s.end < data.len() as u64);
        assert!(s.free.iter().all(|(&at, &len)| at + u64::from(len) < s.end));
    }
    assert_eq!(fs::metadata(&f.pack)?.len(), start);
    undo(&f.game, &f.game.join("r.diff"))?;
    undo(&f.game, &f.game.join("i.diff"))?;
    assert_eq!(fs::read(&f.pack)?, data);
    Ok(())
}

#[test]
fn failed_restore_recovers_live_records_truncated_at_eof() -> Result<()> {
    let f = Fixture::new(3, 0)?;
    run(&f.game, Action::Apply)?;
    let installed = fs::read(&f.pack)?;
    let pack = Pack::open(&f.game, true)?;
    let (journal, _) = pack.prepare(Action::Restore)?.context("缺少还原计划")?;
    let err = journal
        .commit(&pack.file, &f.backups, |a| {
            assert_eq!(a.space.end, f.original.len() as u64);
            assert!(a.space.end < installed.len() as u64);
            anyhow::bail!("模拟截短后校验失败")
        })
        .unwrap_err();
    assert!(format!("{err:#}").contains("模拟截短后校验失败"));
    drop(pack);
    assert_eq!(fs::read(&f.pack)?, installed);
    f.check(true)?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn sparse_free_tail_larger_than_journal_limit() -> Result<()> {
    use std::io::{Seek, SeekFrom, Write};
    let f = Fixture::new(4, 0)?;
    let start = f.original.len() as u64;
    let n = bundle::LIMIT as u32 + 16;
    let end = start + u64::from(n);
    {
        let mut file = File::options().write(true).open(&f.pack)?;
        file.seek(SeekFrom::Start(20))?;
        file.write_all(&start.to_le_bytes())?;
        file.seek(SeekFrom::Start(start))?;
        file.write_all(&n.to_le_bytes())?;
        file.write_all(b"FREE")?;
        file.write_all(&0u64.to_le_bytes())?;
        file.set_len(end)?;
    }
    let log = planned_pending(&f.game)?;
    assert!(log.len() < 128 * 1024);
    run(&f.game, Action::Apply)?;
    f.check(true)?;
    assert!(fs::metadata(&f.pack)?.len() < start + 32768);
    fs::write(f.backups.join(PENDING), &log)?;
    recover(&f.game)?;
    let space = Archive::scan(&File::open(&f.pack)?)?.space;
    assert_eq!(space.end, end);
    assert_eq!(space.free, BTreeMap::from([(start, n)]));
    f.check(false)?;
    Ok(())
}

#[test]
fn rollback_keeps_old_free_headers_and_newly_freed_files() -> Result<()> {
    let f = Fixture::new(4, 0)?;
    run(&f.game, Action::Apply)?;
    let mut installed = fs::read(&f.pack)?;
    let live_end = installed.len();
    let old_head: [u8; 8] = installed[20..28].try_into()?;
    installed[20..28].copy_from_slice(&(live_end as u64).to_le_bytes());
    // Ordinary restoration will drop the appended files and both old FREEs.
    // Recovery must restore live bytes and both FREE headers, even though
    // their unused payloads are not recorded.
    for next in [((live_end + 96) as u64).to_le_bytes(), old_head] {
        installed.extend(96u32.to_le_bytes());
        installed.extend(b"FREE");
        installed.extend(next);
        installed.extend([0xdb; 80]);
    }
    fs::write(&f.pack, &installed)?;
    let pack = Pack::open(&f.game, true)?;
    let (journal, _) = pack.prepare(Action::Restore)?.context("缺少还原计划")?;
    let err = journal
        .commit(&pack.file, &f.backups, |a| {
            assert!(a.space.end < live_end as u64);
            anyhow::bail!("校验时中断")
        })
        .unwrap_err();
    assert!(format!("{err:#}").contains("校验时中断"));
    drop(pack);
    let rolled_back = fs::read(&f.pack)?;
    assert_eq!(rolled_back.len(), installed.len());
    assert_eq!(&rolled_back[..live_end + 16], &installed[..live_end + 16]);
    assert_eq!(
        &rolled_back[live_end + 96..live_end + 112],
        &installed[live_end + 96..live_end + 112]
    );
    f.check(true)?;
    run(&f.game, Action::Restore)?;
    assert_eq!(fs::metadata(&f.pack)?.len(), f.original.len() as u64);
    f.check(false)?;
    Ok(())
}
