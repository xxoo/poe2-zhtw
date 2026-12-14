use crate::{
    bundle::u32_at,
    index::{ICONS, LANGUAGES},
};
use anyhow::{Context, Result, bail, ensure};

const ZH: (&str, &str) = ("Traditional Chinese", "繁體中文");
const JA: (&str, &str) = ("Japanese", "日本語");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Original,
    Patched,
}

pub fn utf16(bytes: &[u8]) -> Result<String> {
    ensure!(bytes.len().is_multiple_of(2), "UTF-16 长度错误");
    Ok(String::from_utf16(
        &bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| u16::from_le_bytes(*b))
            .collect::<Vec<_>>(),
    )?)
}

fn string<'a>(data: &'a [u8], pos: &mut usize) -> Result<&'a [u8]> {
    let start = *pos;
    let n = data
        .get(start..)
        .context("语言表截断")?
        .as_chunks::<2>()
        .0
        .iter()
        .position(|pair| *pair == [0, 0])
        .context("语言表缺少字符串结尾")?;
    *pos += 2 * n + 2;
    Ok(&data[start..*pos - 2])
}

// Exchange exactly two variable-length spans without changing any other bytes.
fn exchange(b: &[u8], mut a: std::ops::Range<usize>, mut z: std::ops::Range<usize>) -> Vec<u8> {
    if a.start > z.start {
        std::mem::swap(&mut a, &mut z);
    }
    [
        &b[..a.start],
        &b[z.clone()],
        &b[a.end..z.start],
        &b[a],
        &b[z.end..],
    ]
    .concat()
}

fn languages(data: &[u8]) -> Result<(State, Vec<u8>)> {
    let count = u32_at(data, 0)?;
    ensure!(
        (11..=256).contains(&count) && data.len() <= 1024 * 1024,
        "语言表结构不兼容"
    );
    let mut pos = 4;
    let mut slots = Vec::new();
    for i in 0..count {
        let id = u32_at(data, pos)?;
        ensure!(id == i, "语言编号不连续，请检查游戏版本");
        pos += 4;
        let start = pos;
        let name = utf16(string(data, &mut pos)?)?;
        let label = utf16(string(data, &mut pos)?)?;
        let span = start..pos;
        let tag = utf16(string(data, &mut pos)?)?;
        let alias = utf16(string(data, &mut pos)?)?;
        let enabled = u32_at(data, pos + 4)?;
        let hidden = u32_at(data, pos + 8)?;
        pos += 12;
        if id == 6 || id == 10 {
            let expected = if id == 6 {
                ("zh-TW", "")
            } else {
                ("ja-JP", "jp")
            };
            ensure!(
                (tag.as_str(), alias.as_str()) == expected,
                "语言编号 {id} 的代码或别名已改变"
            );
            if id == 10 {
                ensure!(enabled == 1 && hidden == 0, "日语入口 ja-JP 不可用");
            }
            slots.push((span, name, label));
        } else {
            ensure!(
                !matches!(tag.as_str(), "zh-TW" | "ja-JP")
                    && !matches!(name.as_str(), "Traditional Chinese" | "Japanese"),
                "语言记录冲突，请先还原游戏资源"
            );
        }
    }
    ensure!(pos == data.len(), "无法完整解析语言表，停止处理");
    let values = [0usize, 1].map(|i| (slots[i].1.as_str(), slots[i].2.as_str()));
    let state = match values {
        [ZH, JA] => State::Original,
        [JA, ZH] => State::Patched,
        _ => bail!("无法识别日语和繁中记录，请先还原游戏资源"),
    };
    Ok((
        state,
        exchange(data, slots[0].0.clone(), slots[1].0.clone()),
    ))
}

// Exchange only the texture values of the two desktop flag keys. Do not
// rename keys, reorder lines or change the mobile image map.
fn icons(data: &[u8]) -> Result<(State, Vec<u8>)> {
    let mut text = utf16(data)?;
    let mut state = None;
    for prefix in ["", "4K/"] {
        let mut positions = Vec::new();
        for tag in ["jaJP", "zhTW"] {
            let key = format!("\"Art/2DArt/UIImages/Common/FlagIcons/{prefix}{tag}\" \"");
            let mut matches = text.match_indices(&key);
            let (pos, _) = matches
                .next()
                .with_context(|| format!("找不到登录图标 {prefix}{tag}"))?;
            ensure!(matches.next().is_none(), "图标名称重复");
            let value = pos + key.len();
            let path =
                format!("Art/Textures/Interface/2D/2DArt/UIImages/Common/FlagIcons/{prefix}");
            ensure!(text[value..].starts_with(&path), "登录图标路径已改变");
            let start = value + path.len();
            let end = start + text[start..].find(".dds\"").context("图标记录截断")?;
            positions.push(start..end);
        }
        let (a, z) = (positions[0].clone(), positions[1].clone());
        let s = match (&text[a.clone()], &text[z.clone()]) {
            ("jaJP", "zhTW") => State::Original,
            ("zhTW", "jaJP") => State::Patched,
            _ => bail!("登录图标引用不匹配，请先还原游戏资源"),
        };
        ensure!(
            state.is_none_or(|old| old == s),
            "普通图标与 4K 图标状态不一致"
        );
        state = Some(s);
        text = String::from_utf8(exchange(text.as_bytes(), a, z))?;
    }
    Ok((
        state.unwrap(),
        text.encode_utf16().flat_map(u16::to_le_bytes).collect(),
    ))
}

pub fn toggle(name: &str, data: &[u8]) -> Result<(State, Vec<u8>)> {
    let (s, out) = match name {
        LANGUAGES => languages(data)?,
        ICONS => icons(data)?,
        _ => bail!("不支持的资源 {name}"),
    };
    ensure!(
        out.len() == data.len() && out != data,
        "修改后的文件长度或内容异常"
    );
    Ok((s, out))
}

// Parse the first string pair rather than accepting an empty placeholder table.
pub fn check_client(data: &[u8]) -> Result<(u32, String)> {
    let count = u32_at(data, 0)?;
    let base = data
        .windows(8)
        .position(|b| b == [0xbb; 8])
        .context("找不到 ClientStrings 数据区")?;
    ensure!(
        count > 0
            && base >= 4
            && (base - 4).is_multiple_of(count as usize)
            && (base - 4) / (count as usize) >= 16,
        "ClientStrings 表头异常"
    );
    let width = if cfg!(target_os = "macos") { 4 } else { 2 };
    let read = |field: usize| -> Result<String> {
        let offset = u64::from_le_bytes(data[field..field + 8].try_into()?) as usize;
        ensure!(
            offset >= 8 && offset < data.len() - base,
            "ClientStrings 偏移异常"
        );
        let zone = &data[base + offset..];
        let n = zone
            .chunks_exact(width)
            .take(1024)
            .position(|x| x.iter().all(|b| *b == 0))
            .context("ClientStrings 字符串无效")?;
        let bytes = &zone[..width * n];
        if width == 2 {
            return utf16(bytes);
        }
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| char::from_u32(u32::from_le_bytes(*chunk)).context("无效的 UTF-32"))
            .collect()
    };
    let title = read(12)?;
    ensure!(
        read(4)? == "GameName" && title.contains("流亡黯道"),
        "繁中 ClientStrings 未通过校验"
    );
    Ok((count, title))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn table(zh: (&str, &str), ja: (&str, &str)) -> Vec<u8> {
        let mut data = 13u32.to_le_bytes().to_vec();
        for i in 0u32..13 {
            data.extend(i.to_le_bytes());
            let ((name, label), code, alias) = match i {
                1 => (("French", "Français"), "fr", ""),
                6 => (zh, "zh-TW", ""),
                9 => (("Korean", "한국어"), "ko-KR", ""),
                10 => (ja, "ja-JP", "jp"),
                _ => (("Not touched", "Other"), "xx", ""),
            };
            for s in [name, label, code, alias] {
                data.extend(s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
            }
            for k in [i, 1, 0] {
                data.extend(k.to_le_bytes());
            }
        }
        data
    }

    #[test]
    fn japanese_only_changes_names_not_ids_codes_aliases_or_flags() -> Result<()> {
        let original = table(ZH, JA);
        let patched = table(JA, ZH);
        assert_eq!(
            toggle(LANGUAGES, &original)?,
            (State::Original, patched.clone())
        );
        assert_eq!(toggle(LANGUAGES, &patched)?, (State::Patched, original));
        Ok(())
    }

    #[test]
    fn rejects_truncated_tables_and_unrelated_patches() {
        let b = table(ZH, JA);
        for n in 0..b.len() {
            assert!(toggle(LANGUAGES, &b[..n]).is_err());
        }
        for unexpected in [JA, ("French", "Français"), ("Korean", "한국어")] {
            assert!(toggle(LANGUAGES, &table(unexpected, JA)).is_err());
        }
        assert!(toggle(LANGUAGES, &table(ZH, ZH)).is_err());
    }

    #[test]
    fn rejects_unavailable_or_changed_japanese_slot() {
        let original = table(ZH, JA);
        let code = b"j\0a\0-\0J\0P\0\0\0j\0p\0\0\0";
        let pos = original
            .windows(code.len())
            .position(|s| s == code)
            .unwrap();
        // Corrupt the locale, jp alias, enabled flag and hidden flag in turn.
        for (off, byte) in [
            (0, b'x'),
            (12, b'x'),
            (code.len() + 4, 0),
            (code.len() + 8, 1),
        ] {
            let mut data = original.clone();
            data[pos + off] = byte;
            assert!(toggle(LANGUAGES, &data).is_err());
        }
    }

    fn icons_table(normal: [&str; 2], four_k: [&str; 2]) -> Vec<u8> {
        let line = |prefix: &str, tag: &str, texture: &str| {
            format!(
                "\"Art/2DArt/UIImages/Common/FlagIcons/{prefix}{tag}\" \"Art/Textures/Interface/2D/2DArt/UIImages/Common/FlagIcons/{prefix}{texture}.dds\" 0 0 47 31\r\n"
            )
        };
        let text = format!(
            "\u{feff}{}{}{}{}{}{}{}{}",
            line("", "fr", "fr"),
            line("4K/", "zhTW", four_k[1]),
            line("", "jaJP", normal[0]),
            line("4K/", "jaJP", four_k[0]),
            line("", "zhTW", normal[1]),
            line("4K/", "koKR", "koKR"),
            line("Mobile/", "jaJP", "jaJP"),
            line("Mobile/", "zhTW", "zhTW"),
        );
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn only_desktop_texture_paths_change() -> Result<()> {
        let original = ["jaJP", "zhTW"];
        let swapped = ["zhTW", "jaJP"];
        let src = icons_table(original, original);
        let patched = icons_table(swapped, swapped);
        assert_eq!(toggle(ICONS, &src)?, (State::Original, patched.clone()));
        assert_eq!(toggle(ICONS, &patched)?, (State::Patched, src));
        assert!(toggle(ICONS, &icons_table(original, swapped)).is_err());
        assert!(toggle(ICONS, &icons_table(["jaJP", "fr"], original)).is_err());
        Ok(())
    }

    pub(crate) fn fixtures() -> [Vec<u8>; 2] {
        let tags = ["jaJP", "zhTW"];
        [table(ZH, JA), icons_table(tags, tags)]
    }

    #[test]
    fn japanese_install_and_restore() -> Result<()> {
        let tags = ["jaJP", "zhTW"];
        crate::roundtrip::synthetic([(LANGUAGES, table(ZH, JA)), (ICONS, icons_table(tags, tags))])
    }

    #[test]
    fn shared_bundle_uses_one_backup() -> Result<()> {
        let tags = ["jaJP", "zhTW"];
        crate::roundtrip::synthetic_shared([
            (LANGUAGES, table(ZH, JA)),
            (ICONS, icons_table(tags, tags)),
        ])
    }
}
