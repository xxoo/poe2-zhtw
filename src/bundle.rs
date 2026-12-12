//! Steam Bundles2 containers. Offsets in the index refer to decoded bytes.
//! Keep the original compressed bytes for every block we did not edit.
use anyhow::{Context, Result, ensure};
use oozextract::Extractor;
use std::ops::Range;

const HEADER: usize = 60;
const BLOCK: usize = 256 * 1024;
pub const LIMIT: usize = 512 * 1024 * 1024;

pub fn u32_at(data: &[u8], pos: usize) -> Result<u32> {
    let bytes = data
        .get(pos..)
        .and_then(|s| s.first_chunk::<4>())
        .context("数据截断")?;
    Ok(u32::from_le_bytes(*bytes))
}

fn set(data: &mut [u8], pos: usize, n: usize) {
    data[pos..pos + 4].copy_from_slice(&(n as u32).to_le_bytes());
}

pub struct Bundle<'a> {
    file: &'a [u8],
    pub size: usize,
    blocks: Vec<Range<usize>>,
}

impl<'a> Bundle<'a> {
    pub fn parse(file: &'a [u8]) -> Result<Self> {
        let val = |pos| u32_at(file, pos).map(|n| n as usize);
        let (size, packed, count) = (val(0)?, val(4)?, val(36)?);
        ensure!(
            (1..=LIMIT).contains(&size) && packed <= LIMIT,
            "资源包大小异常"
        );
        ensure!(
            val(40)? == BLOCK && count == size.div_ceil(BLOCK),
            "不支持的资源分块格式"
        );
        let header = HEADER + count * 4;
        ensure!(
            val(8)? + 12 == header && val(16)? == 1 && header + packed == file.len(),
            "资源包头或长度异常"
        );
        ensure!(
            val(20)? == size && val(24)? == 0 && val(28)? == packed && val(32)? == 0,
            "资源包长度字段不一致"
        );
        let mut blocks = Vec::with_capacity(count);
        let mut pos = header;
        for i in 0..count {
            let n = val(HEADER + i * 4)?;
            ensure!(n >= 2 && pos + n <= file.len(), "第 {i} 块越界");
            blocks.push(pos..pos + n);
            pos += n;
        }
        ensure!(pos == file.len(), "分块长度与文件不符");
        Ok(Self { file, size, blocks })
    }

    pub fn decode(&self) -> Result<Vec<u8>> {
        let mut out = vec![0; self.size];
        let mut codec = Extractor::new();
        for (i, dst) in out.chunks_mut(BLOCK).enumerate() {
            let src = &self.file[self.blocks[i].clone()];
            let written = codec
                .read_from_slice(src, dst)
                .with_context(|| format!("第 {i} 块解压失败"))?;
            ensure!(written == dst.len(), "第 {i} 块解压长度错误");
        }
        Ok(out)
    }

    pub fn rewrite(&self, before: &[u8], after: &[u8]) -> Result<Vec<u8>> {
        ensure!(
            before.len() == self.size && after.len() == self.size,
            "禁止改变逻辑长度"
        );
        let header = self.blocks[0].start;
        let mut out = self.file[..header].to_vec();
        for (i, (old, new)) in before.chunks(BLOCK).zip(after.chunks(BLOCK)).enumerate() {
            let start = out.len();
            if old == new {
                out.extend_from_slice(&self.file[self.blocks[i].clone()]);
            } else {
                // Oodle independent, uncompressed large block. The same CC 06
                // framing is present in the unmodified Steam _.index.bin.
                out.extend_from_slice(&[0xcc, 0x06]);
                out.extend_from_slice(new);
            }
            let length = out.len() - start;
            set(&mut out, HEADER + 4 * i, length);
        }
        let packed = out.len() - header;
        set(&mut out, 4, packed);
        set(&mut out, 28, packed);
        ensure!(
            Bundle::parse(&out)?.decode()? == after,
            "写回前逐字节复核失败"
        );
        Ok(out)
    }
}

#[cfg(test)]
pub fn fixture(raw: &[u8]) -> Vec<u8> {
    let count = raw.len().div_ceil(BLOCK);
    let mut data = vec![0; HEADER + count * 4];
    for (i, v) in [
        raw.len(),
        raw.len() + count * 2,
        48 + 4 * count,
        9,
        1,
        raw.len(),
        0,
        raw.len() + count * 2,
        0,
        count,
        BLOCK,
    ]
    .into_iter()
    .enumerate()
    {
        set(&mut data, 4 * i, v);
    }
    for (i, chunk) in raw.chunks(BLOCK).enumerate() {
        set(&mut data, HEADER + i * 4, chunk.len() + 2);
        data.extend_from_slice(&[0xcc, 0x0a]);
        data.extend_from_slice(chunk);
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repack_crossing_boundary_preserves_other_blocks() -> Result<()> {
        let plain = vec![7; BLOCK * 2 + 11];
        let src = fixture(&plain);
        let b = Bundle::parse(&src)?;
        assert_eq!(b.decode()?, plain);
        let mut changed = plain.clone();
        changed[BLOCK - 3..BLOCK + 6].fill(21);
        let output = b.rewrite(&plain, &changed)?;
        assert_eq!(Bundle::parse(&output)?.decode()?, changed);
        assert_eq!(&src[src.len() - 13..], &output[output.len() - 13..]);
        assert!(b.rewrite(&plain, &changed[1..]).is_err());
        Ok(())
    }

    #[test]
    fn reject_bad_headers() {
        let src = fixture(b"hello");
        for p in [0, 4, 8, 16, 20, 24, 28, 32, 36, 40, 60] {
            let mut data = src.clone();
            set(&mut data, p, u32::MAX as usize);
            assert!(Bundle::parse(&data).is_err());
        }
        for n in 0..src.len() {
            assert!(Bundle::parse(&src[..n]).is_err());
        }
    }
}
