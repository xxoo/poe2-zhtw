//! GGPK v3 (UTF-16) and v4 (UTF-32). Walk the live tree and FREE chain,
//! reading only metadata until a selected resource is requested.
use crate::{bundle::LIMIT, storage::digest};
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

type Writes = BTreeMap<u64, Vec<u8>>;

pub(super) struct WritePlan {
    pub records: Writes,
    // Only the payloads of these original FREE records are dispensable.
    // Released files are still needed to recover an interrupted transaction.
    pub previous_free: BTreeMap<u64, u32>,
}

pub fn read_at(mut f: &File, at: u64, len: usize) -> Result<Vec<u8>> {
    f.seek(SeekFrom::Start(at))?;
    let mut b = vec![0; len];
    f.read_exact(&mut b)?;
    Ok(b)
}
fn word(b: &[u8]) -> u32 {
    u32::from_le_bytes(b[..4].try_into().unwrap())
}
fn long(b: &[u8]) -> u64 {
    u64::from_le_bytes(b[..8].try_into().unwrap())
}

pub(super) fn key(name: &str) -> u32 {
    // MurmurHash2, seed 0, over the lower-case UTF-16 name on both platforms.
    const M: u32 = 0x5bd1e995;
    let s: Vec<_> = name
        .to_lowercase()
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let mut h = s.len() as u32;
    let (parts, tail) = s.as_chunks::<4>();
    for p in parts {
        let k = u32::from_le_bytes(*p).wrapping_mul(M);
        h = h.wrapping_mul(M) ^ (k ^ (k >> 24)).wrapping_mul(M);
    }
    if !tail.is_empty() {
        h = (h ^ u16::from_le_bytes(tail.try_into().unwrap()) as u32).wrapping_mul(M);
    }
    h = (h ^ (h >> 13)).wrapping_mul(M);
    h ^ (h >> 15)
}

#[derive(Default)]
pub(super) struct Space {
    pub end: u64,
    pub free: BTreeMap<u64, u32>,
}

impl Space {
    // Merge only adjoining records. A FREE record includes its own 16-byte header.
    pub fn release(&mut self, mut at: u64, mut len: u32) -> Result<()> {
        ensure!(
            len >= 16 && at >= 28 && at.checked_add(len as u64).is_some_and(|p| p <= self.end),
            "释放区域越界"
        );
        if let Some((&p, &n)) = self.free.range(..=at).next_back() {
            let end = p + n as u64;
            ensure!(end <= at, "释放区域重叠");
            if end == at && u64::from(n) + u64::from(len) < i32::MAX as u64 {
                self.free.remove(&p);
                at = p;
                len += n;
            }
        }
        if let Some((&p, &n)) = self.free.range(at..).next() {
            let end = at + len as u64;
            ensure!(end <= p, "释放区域重叠");
            if end == p && u64::from(n) + u64::from(len) < i32::MAX as u64 {
                self.free.remove(&p);
                len += n;
            }
        }
        self.free.insert(at, len);
        Ok(())
    }

    // Follow physical offsets, not the order of the on-disk linked list.
    // Even adjacent records can remain separate when a merged length would
    // exceed the GGPK record size limit.
    pub fn trim_tail(&mut self) {
        while let Some((&at, &len)) = self.free.last_key_value() {
            if at.checked_add(u64::from(len)) != Some(self.end) {
                break;
            }
            self.free.pop_last();
            self.end = at;
        }
    }

    pub fn allocate(&mut self, len: u32) -> Result<u64> {
        ensure!(len >= 16, "记录太小");
        let best = self
            .free
            .iter()
            .filter_map(|(&at, &size)| {
                size.checked_sub(len)
                    .filter(|&n| n == 0 || n >= 16)
                    .map(|n| (n, at))
            })
            .min();
        if let Some((left, at)) = best {
            self.free.remove(&at);
            if left > 0 {
                self.free.insert(at + len as u64, left);
            }
            return Ok(at);
        }
        let at = self.end;
        self.end = at.checked_add(len as u64).context("归档长度溢出")?;
        Ok(at)
    }

    fn headers(&self, writes: &mut Writes) {
        let mut next = 0u64;
        for (&at, &len) in self.free.iter().rev() {
            let mut b = len.to_le_bytes().to_vec();
            b.extend(b"FREE");
            b.extend(next.to_le_bytes());
            writes.insert(at, b);
            next = at;
        }
        writes.insert(20, next.to_le_bytes().to_vec());
    }
}

struct Node {
    at: u64,
    len: u32,
    name: String,
    hash: [u8; 32],
    children: Option<BTreeMap<u32, Node>>,
}

impl Node {
    fn header(&self, v: u32) -> Vec<u8> {
        let mut b = self.len.to_le_bytes().to_vec();
        let dir = self.children.as_ref();
        b.extend(if dir.is_some() { b"PDIR" } else { b"FILE" });
        let units = if v == 4 {
            self.name.chars().count()
        } else {
            self.name.encode_utf16().count()
        };
        b.extend((units as u32 + 1).to_le_bytes());
        if let Some(entries) = dir {
            b.extend((entries.len() as u32).to_le_bytes());
        }
        b.extend(self.hash);
        if v == 4 {
            for c in self.name.chars().chain(['\0']) {
                b.extend((c as u32).to_le_bytes());
            }
        } else {
            for c in self.name.encode_utf16().chain([0]) {
                b.extend(c.to_le_bytes());
            }
        }
        if let Some(entries) = dir {
            for (k, child) in entries {
                b.extend(k.to_le_bytes());
                b.extend(child.at.to_le_bytes());
            }
        }
        b
    }

    fn fingerprint(&self, h: &mut Sha256, v: u32) {
        h.update(self.at.to_le_bytes());
        h.update(self.header(v));
        if let Some(children) = &self.children {
            for c in children.values() {
                c.fingerprint(h, v);
            }
        }
    }
}

struct Scanner<'a> {
    read: &'a dyn Fn(u64, usize) -> Result<Vec<u8>>,
    size: u64,
    version: u32,
    used: BTreeMap<u64, u64>,
}

impl Scanner<'_> {
    fn reserve(&mut self, at: u64, len: u32, minimum: u32) -> Result<()> {
        let end = at.checked_add(len.into()).context("记录范围溢出")?;
        ensure!(
            len >= minimum && at >= 28 && end <= self.size,
            "GGPK 记录越界 {at}"
        );
        ensure!(
            self.used.len() < 1_000_000
                && self
                    .used
                    .range(..end)
                    .next_back()
                    .is_none_or(|(_, p)| *p <= at),
            "GGPK 存在循环、重复引用或区域重叠 {at}"
        );
        self.used.insert(at, end);
        Ok(())
    }

    fn node(&mut self, at: u64, depth: usize) -> Result<Node> {
        ensure!(depth <= 64, "GGPK 目录层级异常");
        let head = (self.read)(at, 48)?;
        let len = word(&head);
        let dir = match &head[4..8] {
            b"PDIR" => true,
            b"FILE" => false,
            _ => bail!("不是 GGPK 目录或文件 {at}"),
        };
        let base = if dir { 48 } else { 44 };
        let width = if self.version == 4 { 4 } else { 2 };
        let units = word(&head[8..]) as usize;
        ensure!((1..=4096).contains(&units), "GGPK 名字长度异常");
        let end = base + units * width;
        self.reserve(at, len, end as u32)?;
        let count = if dir { word(&head[12..]) as usize } else { 0 };
        ensure!(
            !dir || (count <= 500_000 && len as usize == end + 12 * count),
            "GGPK 目录长度异常 {at}"
        );
        let bytes = (self.read)(at + base as u64, units * width + 12 * count)?;
        let (chars, entries) = bytes.split_at(units * width);
        ensure!(
            chars[chars.len() - width..].iter().all(|&b| b == 0),
            "GGPK 名字没有终止符"
        );
        let chars = &chars[..chars.len() - width];
        let name = if width == 2 {
            String::from_utf16(
                &chars
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|p| u16::from_le_bytes(*p))
                    .collect::<Vec<_>>(),
            )?
        } else {
            chars
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| char::from_u32(word(p)).context("无效的 GGPK 文件名"))
                .collect::<Result<String>>()?
        };
        ensure!(!name.contains(['\0', '/', '\\']), "GGPK 文件名异常");
        let children = if dir {
            let mut kids = BTreeMap::new();
            for ent in entries.as_chunks::<12>().0 {
                let k = word(ent);
                ensure!(
                    kids.last_key_value().is_none_or(|(&old, _)| k > old),
                    "GGPK 目录项乱序或重复"
                );
                let child = self.node(long(&ent[4..]), depth + 1)?;
                kids.insert(k, child);
            }
            Some(kids)
        } else {
            None
        };
        Ok(Node {
            at,
            len,
            name,
            hash: head[base - 32..base].try_into()?,
            children,
        })
    }
}

pub struct Archive {
    version: u32,
    root: Node,
    pub space: Space,
}

impl Archive {
    pub fn scan(file: &File) -> Result<Self> {
        Self::scan_view(file.metadata()?.len(), &|at, n| read_at(file, at, n))
    }

    pub fn scan_view(size: u64, read: &dyn Fn(u64, usize) -> Result<Vec<u8>>) -> Result<Self> {
        let head = read(0, 28)?;
        let version = word(&head[8..]);
        ensure!(
            word(&head) == 28 && &head[4..8] == b"GGPK" && matches!(version, 3 | 4),
            "不支持的 GGPK 文件头或版本 {version}"
        );
        let mut reader = Scanner {
            read,
            size,
            version,
            used: BTreeMap::new(),
        };
        let mut space = Space {
            end: size,
            ..Default::default()
        };
        let mut next = long(&head[20..]);
        while next != 0 {
            let h = read(next, 16)?;
            ensure!(&h[4..8] == b"FREE", "空闲链表无效 {next}");
            let len = word(&h);
            reader.reserve(next, len, 16)?;
            space.free.insert(next, len);
            next = long(&h[8..]);
        }
        let root = reader.node(long(&head[12..]), 0)?;
        ensure!(root.children.is_some(), "GGPK 根目录无效");
        Ok(Self {
            version,
            root,
            space,
        })
    }

    pub fn signature(&self) -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(self.version.to_le_bytes());
        h.update(self.space.end.to_le_bytes());
        self.root.fingerprint(&mut h, self.version);
        for (at, len) in &self.space.free {
            h.update(at.to_le_bytes());
            h.update(len.to_le_bytes());
        }
        h.finalize().into()
    }

    fn find(&self, path: &Path) -> Result<Option<&Node>> {
        let mut node = &self.root;
        for part in path.iter() {
            let name = part.to_str().context("GGPK 路径无效")?;
            let children = node.children.as_ref().context("GGPK 路径经过非目录记录")?;
            let Some(next) = children.get(&key(name)) else {
                ensure!(
                    !children.values().any(|c| c.name.eq_ignore_ascii_case(name)),
                    "GGPK 名称哈希不符 {name}"
                );
                return Ok(None);
            };
            ensure!(
                next.name.eq_ignore_ascii_case(name),
                "GGPK 名称哈希冲突 {name}"
            );
            node = next;
        }
        Ok(Some(node))
    }

    fn get_mut(&mut self, path: &Path) -> Result<&mut Node> {
        let mut n = &mut self.root;
        for part in path.iter() {
            let name = part.to_str().context("路径无效")?;
            n = n
                .children
                .as_mut()
                .and_then(|c| c.get_mut(&key(name)))
                .filter(|c| c.name.eq_ignore_ascii_case(name))
                .context("缺少 GGPK 目录或记录")?;
        }
        Ok(n)
    }

    pub fn read(&self, f: &File, path: &Path) -> Result<Option<Vec<u8>>> {
        let Some(node) = self.find(path)? else {
            return Ok(None);
        };
        ensure!(node.children.is_none(), "需要文件 {}", path.display());
        let prefix = node.header(self.version).len();
        let len = node.len as usize - prefix;
        ensure!(len <= LIMIT, "目标资源超出大小限制");
        let data = read_at(f, node.at + prefix as u64, len)?;
        ensure!(
            digest(&data) == node.hash,
            "GGPK 资源哈希不符 {}",
            path.display()
        );
        Ok(Some(data))
    }
    pub fn required(&self, f: &File, path: &Path) -> Result<Vec<u8>> {
        self.read(f, path)?
            .with_context(|| format!("GGPK 中找不到 {}", path.display()))
    }

    /// Both installation and restoration use the same allocator. Until this
    /// entire plan is valid (including directory relocations) nothing is written.
    pub fn plan(&mut self, changes: &[crate::Change]) -> Result<WritePlan> {
        let v = self.version;
        // Old packs can already contain several contiguous FREE records.
        let previous_free = std::mem::take(&mut self.space.free);
        for (&at, &len) in &previous_free {
            self.space.release(at, len)?;
        }
        let mut parents = BTreeSet::new();
        let mut allocate = Vec::new();
        let mut seen = BTreeSet::new();
        for change in changes {
            let path = &change.path;
            let parent = path.parent().context("没有父目录")?;
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .context("无效名称")?;
            let hash = key(name);
            ensure!(seen.insert((parent, hash)), "重复修改同一文件");
            let children = self
                .get_mut(parent)?
                .children
                .as_mut()
                .context("缺少目标目录")?;
            let old = children.remove(&hash);
            ensure!(old.is_some() == change.before.is_some(), "目标存在状态变化");
            if let Some(node) = &old {
                ensure!(
                    node.children.is_none() && node.name.eq_ignore_ascii_case(name),
                    "GGPK 文件名冲突"
                );
                self.space.release(node.at, node.len)?;
            }
            if let Some(data) = &change.after {
                let mut n = Node {
                    at: 0,
                    len: 0,
                    name: old.map_or_else(|| name.to_owned(), |n| n.name),
                    hash: digest(data),
                    children: None,
                };
                n.len = u32::try_from(n.header(v).len() + data.len())?;
                allocate.push((n.len, path.clone()));
                self.get_mut(parent)?
                    .children
                    .as_mut()
                    .unwrap()
                    .insert(hash, n);
            }
            for p in parent.ancestors().filter(|p| !p.as_os_str().is_empty()) {
                parents.insert((p.components().count(), p));
            }
        }
        // Adding or removing an SRT changes the size of the Videos directory.
        for &(_, p) in &parents {
            let n = self.get_mut(p)?;
            let new_len = u32::try_from(n.header(v).len())?;
            if new_len != n.len {
                let old = (n.at, n.len);
                n.len = new_len;
                self.space.release(old.0, old.1)?;
                allocate.push((new_len, p.to_owned()));
            }
        }
        // Release every old FILE and resized PDIR before allocating. The
        // physical truncate happens only after the journal is durable.
        self.space.trim_tail();
        allocate.sort_unstable_by(|a, b| b.cmp(a));
        for (len, path) in allocate {
            let at = self.space.allocate(len)?;
            self.get_mut(&path)?.at = at;
        }
        let mut writes = Writes::new();
        for c in changes {
            if let Some(bytes) = &c.after {
                let n = self.get_mut(&c.path)?;
                let mut data = n.header(v);
                data.extend(bytes);
                writes.insert(n.at, data);
            }
        }
        for (depth, p) in parents.into_iter().rev() {
            let n = self.get_mut(p)?;
            // Match LibGGPK3's normal RenewHashes policy: preserve the launcher
            // hashes for the root and its immediate children.
            if depth > 1 {
                let mut h = Sha256::new();
                for c in n.children.as_ref().unwrap().values() {
                    h.update(c.hash);
                }
                n.hash = h.finalize().into();
            }
            writes.insert(n.at, n.header(v));
        }
        self.space.headers(&mut writes);
        Ok(WritePlan {
            records: writes,
            previous_free,
        })
    }
}
