//! Read only the Bundles2 index records needed by this patch.
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeMap,
    ops::Range,
    path::{Path, PathBuf},
};

use crate::bundle::u32_at;

pub const LANGUAGES: &str = "data/balance/languages.dat";
pub const ICONS: &str = "art/uiimages1.txt";
pub const UI: &str = "metadata/ui/uisettings.traditional chinese.xml";
pub const FONT: &str = "art/2dart/fonts/notosanscjktc-regular.ttf";
pub const CLIENT: &str = if cfg!(target_os = "macos") {
    "data/balance/traditional chinese/clientstrings.datcl64"
} else {
    "data/balance/traditional chinese/clientstrings.datc64"
};
const FILES: [&str; 5] = [LANGUAGES, ICONS, UI, FONT, CLIENT];

#[derive(Debug, Clone)]
pub struct Resource {
    pub bundle: PathBuf,
    pub range: Range<usize>,
    pub decoded_len: usize,
}

pub type Index = BTreeMap<&'static str, Resource>;

// MurmurHash64A, as used for lower-case UTF-8 paths by the Steam client.
pub(crate) fn hash(name: &str) -> u64 {
    const M: u64 = 0xc6a4_a793_5bd1_e995;
    let mut h = 0x1337_b33f ^ (name.len() as u64).wrapping_mul(M);
    let (parts, tail) = name.as_bytes().as_chunks::<8>();
    for &part in parts {
        let k = u64::from_le_bytes(part).wrapping_mul(M);
        h = (h ^ (k ^ (k >> 47)).wrapping_mul(M)).wrapping_mul(M);
    }
    if !tail.is_empty() {
        let mut last = [0; 8];
        last[..tail.len()].copy_from_slice(tail);
        h = (h ^ u64::from_le_bytes(last)).wrapping_mul(M);
    }
    h = (h ^ (h >> 47)).wrapping_mul(M);
    h ^ (h >> 47)
}

fn path(s: &str) -> Result<PathBuf> {
    ensure!(
        !s.contains(['\\', ':', '\0']) && s.split('/').all(|p| !matches!(p, "" | "." | "..")),
        "资源包路径不安全"
    );
    Ok(PathBuf::from(format!("{s}.bundle.bin")))
}

pub fn read(data: &[u8]) -> Result<Index> {
    let n = u32_at(data, 0)? as usize;
    ensure!(n > 0 && n <= 500_000, "资源包数量异常");
    let mut bundles = Vec::with_capacity(n);
    let mut pos = 4;
    for _ in 0..n {
        let len = u32_at(data, pos)? as usize;
        pos += 4;
        let name = data.get(pos..pos + len).context("资源包名越界")?;
        pos += len;
        bundles.push((name, u32_at(data, pos)? as usize));
        pos += 4;
    }
    let count = u32_at(data, pos)? as usize;
    pos += 4;
    let end = pos + 20 * count;
    let files = data.get(pos..end).context("文件记录越界")?;
    let directories = u32_at(data, end)? as usize;
    let root = data.get(end + 4..end + 12).context("缺少目录哈希")?;
    ensure!(
        directories > 0
            && end + 4 + 20 * directories <= data.len()
            && root == 0xf42a94e69cff42fe_u64.to_le_bytes(),
        "不支持的资源索引格式"
    );
    let hashes = FILES.map(hash);
    let mut index = Index::new();
    for rec in files.as_chunks::<20>().0 {
        let key = u64::from_le_bytes(rec[..8].try_into().unwrap());
        let Some(i) = hashes.iter().position(|&h| h == key) else {
            continue;
        };
        let (name, size) = *bundles
            .get(u32_at(rec, 8)? as usize)
            .context("资源包编号越界")?;
        let bundle = path(std::str::from_utf8(name)?)?;
        let start = u32_at(rec, 12)? as usize;
        let len = u32_at(rec, 16)? as usize;
        ensure!(len > 0 && start + len <= size, "{} 记录越界", FILES[i]);
        let r = Resource {
            bundle,
            range: start..start + len,
            decoded_len: size,
        };
        ensure!(index.insert(FILES[i], r).is_none(), "索引含有重复记录");
    }
    for name in FILES {
        ensure!(
            index.contains_key(name),
            "找不到 {name}，请确认这是含繁中资源的 POE2 国际版"
        );
    }
    Ok(index)
}

// Do not follow a bundle symlink into another installation.
pub fn checked_file(root: &Path, relative: &Path) -> Result<PathBuf> {
    let dest = root.join(relative);
    let canonical = dest
        .canonicalize()
        .with_context(|| format!("无法找到 {}", dest.display()))?;
    ensure!(
        dest == canonical && canonical.is_file(),
        "资源包路径含链接或不是文件 {}",
        dest.display()
    );
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn real_steam_keys() {
        assert_eq!(hash(LANGUAGES), 0xf236_d1d1_0faa_b52f);
        assert_eq!(hash(UI), 0x107d_34b7_bee8_08b9);
        assert_eq!(hash(FONT), 0x9586_e431_d88e_6b4b);
    }
    #[test]
    fn malformed_input_and_paths() {
        for s in ["/tmp/foo", "..", "a/../b", "C:\\dir", "a//b", "a\0b"] {
            assert!(path(s).is_err());
        }
        assert!(read(&[]).is_err());
        assert!(read(&[1, 0, 0, 0, 255, 255, 255, 255]).is_err());
    }
}
