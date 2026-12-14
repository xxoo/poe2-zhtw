mod bundle;
mod ggpk;
mod index;
mod patch;
#[cfg(test)]
mod roundtrip;
mod storage;
mod subtitles;

use anyhow::{Context, Result, bail, ensure};
use bundle::Bundle;
use index::{CLIENT, FONT, ICONS, Index, LANGUAGES, Resource, UI};
use patch::State;
use std::{
    env,
    io::{self, Write},
    path::{Path, PathBuf},
};
use storage::{Backup, Change, LockedIndex, digest, read};

const REMINDER: &str = "请先完全退出游戏。游戏更新或验证文件期间，请勿使用本工具。";
const TIP: &str = "安装后请在「选项」>「游戏」>「语言」中选择「繁體中文」，并开启「啟用字幕」。聊天列表中的「繁體中文」仍对应日语频道。";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Status,
    Apply,
    Restore,
}

fn decoded(file: &[u8], expected: usize) -> Result<Vec<u8>> {
    let container = Bundle::parse(file)?;
    ensure!(container.size == expected, "索引与资源包的解压长度不一致");
    container.decode()
}

fn check_assets(root: &Path, idx: &Index) -> Result<()> {
    check_assets_from(idx, |path| read(&index::checked_file(root, path)?))
}

fn check_assets_from(idx: &Index, load: impl Fn(&Path) -> Result<Vec<u8>>) -> Result<()> {
    for key in [UI, FONT, CLIENT] {
        let r = &idx[key];
        let data = decoded(&load(&r.bundle)?, r.decoded_len)?;
        let bytes = &data[r.range.clone()];
        match key {
            CLIENT => {
                let (count, title) = patch::check_client(bytes)?;
                println!("繁中资源  {title}，界面文本表 {count} 行");
            }
            UI => ensure!(
                patch::utf16(bytes)?.contains("Noto Sans CJK TC"),
                "繁中界面字体设置已改变"
            ),
            FONT => ensure!(
                bytes.starts_with(&[0, 1, 0, 0]) || bytes.starts_with(b"OTTO"),
                "繁中字型损坏"
            ),
            _ => unreachable!(),
        }
    }
    Ok(())
}

// Swap the Japanese and Traditional Chinese resources, or undo that swap.
fn toggle_bundle(plain: &[u8], entries: &[(&str, &Resource)]) -> Result<(State, Vec<u8>)> {
    let mut target = plain.to_vec();
    let mut status = None;
    for &(name, r) in entries {
        ensure!(
            r.decoded_len == plain.len(),
            "索引和 {} 长度不符",
            r.bundle.display()
        );
        let range = r.range.clone();
        ensure!(
            target[range.clone()] == plain[range.clone()],
            "索引中的目标区域重叠"
        );
        let (state, replacement) = patch::toggle(name, &plain[range.clone()])
            .with_context(|| format!("核对 {name} 失败"))?;
        ensure!(
            status.is_none_or(|old| old == state),
            "同一包内有不一致的补丁状态"
        );
        status = Some(state);
        target[range].copy_from_slice(&replacement);
    }
    Ok((status.context("未找到需要处理的资源")?, target))
}

#[derive(Default)]
struct Plan {
    changes: Vec<Change>,
    installed: usize,
    total: usize,
}

impl Plan {
    fn prepare(root: &Path, backups: &Path, idx: &Index, action: Action) -> Result<Self> {
        Self::from_bundles(backups, idx, action, |relative| {
            let path = index::checked_file(root, relative)?;
            let before = read(&path)?;
            Ok((path, before))
        })
    }

    fn from_bundles(
        backups: &Path,
        idx: &Index,
        action: Action,
        load: impl Fn(&Path) -> Result<(PathBuf, Vec<u8>)>,
    ) -> Result<Self> {
        let mut groups: Vec<(&Path, Vec<(&str, &Resource)>)> = vec![];
        for name in [LANGUAGES, ICONS] {
            let r = &idx[name];
            if let Some((_, entries)) = groups.iter_mut().find(|(p, _)| *p == r.bundle) {
                entries.push((name, r));
            } else {
                groups.push((&r.bundle, vec![(name, r)]));
            }
        }
        let mut plan = Plan {
            changes: vec![],
            installed: 0,
            total: groups.len(),
        };
        for (relative, entries) in groups {
            let (path, before) = load(relative)?;
            // If both resources ever share a bundle, keep one original in languages.bak.
            let backup = if relative == idx[LANGUAGES].bundle {
                Backup::Languages
            } else {
                Backup::Icons
            };
            let src = Bundle::parse(&before)?;
            let plain = src.decode()?;
            let (state, target) = toggle_bundle(&plain, &entries)?;
            let after = match state {
                State::Original => {
                    let patched = src.rewrite(&plain, &target)?;
                    println!("原版，内存校验通过  {}", relative.display());
                    (action == Action::Apply).then_some(patched)
                }
                State::Patched => {
                    let original = backup
                        .original(backups, &before)
                        .context("无法确认原版。请检查对应备份，或用客户端验证游戏文件完整性")?;
                    // The header identifies the patched file. Check the saved
                    // original independently in both directions before using it.
                    let saved = Bundle::parse(&original).context("备份中的资源包已损坏")?;
                    ensure!(
                        saved.size == src.size && saved.decode()? == target,
                        "备份与反向核对结果不一致"
                    );
                    ensure!(
                        saved.rewrite(&target, &plain)? == before,
                        "使用备份无法重建当前补丁文件，已停止"
                    );
                    plan.installed += 1;
                    println!("已安装，日语入口 ja-JP，备份已验证  {}", relative.display());
                    (action == Action::Restore).then_some(original)
                }
            };
            if let Some(after) = after {
                plan.changes.push(Change {
                    path,
                    backup,
                    stale_backup: None,
                    before: Some(before),
                    after: Some(after),
                });
            }
        }
        Ok(plan)
    }
}

fn run(game: &Path, action: Action) -> Result<()> {
    if game.join("Content.ggpk").try_exists()? {
        ensure!(
            !game.join("Bundles2/_.index.bin").try_exists()?,
            "同时发现 Content.ggpk 和独立 Bundles2 索引，无法确定游戏版本"
        );
        return ggpk::run(game, action);
    }
    let root = game.join("Bundles2");
    ensure!(
        root.canonicalize().context("找不到 Bundles2")? == root,
        "拒绝链接的 Bundles2 目录"
    );
    let index_path = index::checked_file(&root, Path::new("_.index.bin"))?;
    let backups = game.join(".poe2-zhtw-backups");
    let index_file = LockedIndex::open(&index_path, action != Action::Status)?;
    let (stamp, idx) = {
        let file = index_file.read()?;
        let data = Bundle::parse(&file)?.decode().context("索引解压失败")?;
        (digest(&file), index::read(&data)?)
    };
    if action != Action::Restore {
        check_assets(&root, &idx)?;
    }
    let mut plan = Plan::prepare(&root, &backups, &idx, action)?;
    subtitles::prepare(game, &backups, action, &mut plan)?;
    if finished(&plan, action) {
        return Ok(());
    }
    let cleanup = storage::commit(&plan.changes, &backups, action == Action::Apply, || {
        ensure!(
            digest(&index_file.read()?) == stamp,
            "资源索引发生变化，请等待更新结束后重试"
        );
        Ok(())
    })?;
    report(action, &backups, cleanup);
    Ok(())
}

fn finished(plan: &Plan, action: Action) -> bool {
    if action == Action::Status {
        if plan.installed > 0 && plan.installed < plan.total {
            println!("部分资源已安装。用 apply 补齐，或用 restore 还原。");
        }
        println!("检查完成，未写入任何游戏文件。");
        return true;
    }
    if plan.changes.is_empty() {
        if action == Action::Apply {
            println!("日语入口版及繁中字幕已安装，无需重复写入。\n{TIP}");
        } else {
            println!("已是原版，无需还原。未删除任何备份。");
        }
        return true;
    }
    false
}

fn report(action: Action, backups: &Path, cleanup: storage::Cleanup) {
    if action == Action::Apply {
        if cleanup.removed > 0 {
            println!("已删除 {} 份缺失字幕的同名旧备份。", cleanup.removed);
        }
        println!("安装完成，备份位于 {}\n{TIP}", backups.display());
    } else {
        println!(
            "还原完成，原始文件已逐字节校验。已删除本次使用的 {} 份备份。",
            cleanup.removed
        );
        for warning in cleanup.warnings {
            eprintln!("还原已成功，清理备份时遇到问题。{warning:#}");
        }
    }
}

fn default_game() -> Result<PathBuf> {
    let exe = env::current_exe()?;
    let cwd = env::current_dir()?;
    for base in [exe.parent().unwrap_or(&cwd), cwd.as_path()] {
        for path in base.ancestors().take(5) {
            if path.join("Bundles2/_.index.bin").is_file() || path.join("Content.ggpk").is_file() {
                return Ok(path.to_path_buf());
            }
        }
    }
    bail!("未找到游戏目录。请用 --game 指定包含 Bundles2 或 Content.ggpk 的游戏根目录。")
}

fn cli() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let command = args.next().unwrap_or_else(|| "status".into());
    let action = match command.to_str() {
        Some("status") => Action::Status,
        Some("apply") => Action::Apply,
        Some("restore") => Action::Restore,
        Some("menu" | "recover") => Action::Status,
        Some("--help" | "-h") => {
            println!(
                "poe2-zhtw [status|apply|restore|menu|recover] [--game 游戏根目录]\nrecover 用于回滚中断的 GGPK 写入。\n默认只读检查。{REMINDER}\n{TIP}"
            );
            return Ok(());
        }
        _ => bail!("未知操作。运行 poe2-zhtw --help 查看用法"),
    };
    let mut root = None;
    while let Some(flag) = args.next() {
        let value = PathBuf::from(args.next().context("选项缺少路径")?);
        match flag.to_str() {
            Some("--game") if root.is_none() => root = Some(value),
            _ => bail!("未知或重复的参数"),
        }
    }
    let game = match root {
        Some(p) => p,
        None => default_game()?,
    }
    .canonicalize()
    .context("游戏路径无效")?;
    println!("POE2 繁中补丁 v{}", env!("CARGO_PKG_VERSION"));
    println!("游戏目录  {}", game.display());
    if command == "recover" {
        return ggpk::recover(&game);
    }
    if command != "menu" {
        return run(&game, action);
    }
    println!(
        "\n{REMINDER}\n\n借用日语入口显示繁中，安装后原有日语界面将不可选。\n包含开场及 6 段过场繁中字幕，使用日语字幕文件名。\n安装时会备份原文件，成功还原后自动删除备份。\n"
    );
    print!("1 安装    2 还原    3 只读检查    其他键退出\n请选择并回车 > ");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    match line.trim() {
        "1" => run(&game, Action::Apply),
        "2" => run(&game, Action::Restore),
        "3" => run(&game, Action::Status),
        _ => Ok(()),
    }
}

fn main() -> std::process::ExitCode {
    match cli() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("未完成。{err:#}");
            std::process::ExitCode::FAILURE
        }
    }
}
