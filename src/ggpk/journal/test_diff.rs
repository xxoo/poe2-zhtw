//! Only the test executable can export or undo a byte-exact archive diff.
//! Production recovery may discard unused FREE payload beyond EOF.
use super::*;

const TEST_MAGIC: &[u8; 8] = b"POE2DIF1";

impl Journal {
    pub(in crate::ggpk) fn record_test_diff(&self, file: &File, path: &Path) -> Result<()> {
        let mut full = self.clone();
        if full.to.len < full.from.len {
            let n = usize::try_from(full.from.len - full.to.len)?;
            ensure!(n <= crate::bundle::LIMIT, "测试差分尾部过大");
            full.spans.retain(|s| s.at < full.to.len);
            full.spans.push(Span {
                at: full.to.len,
                old: read_at(file, full.to.len, n)?,
                new: vec![],
            });
        }
        full.validate()?;
        save_new(path, &full.encode_with_magic(TEST_MAGIC)?)
    }

    pub(in crate::ggpk) fn test_undo_plan(file: &File, dir: &Path, path: &Path) -> Result<Self> {
        ensure!(!dir.join(PENDING).try_exists()?, "存在未完成的 GGPK 写入");
        let mut inverse = Self::decode_with_magic(&storage::read(path)?, TEST_MAGIC)?;
        inverse.reverse();
        inverse.validate()?;
        ensure!(
            Archive::scan(file)?.signature() == inverse.from.layout,
            "GGPK 已变化或差分顺序不正确"
        );
        inverse.check(file, dir, false)?;
        inverse.preview(file)?;
        Ok(inverse)
    }

    pub(in crate::ggpk) fn pending_bytes(&self) -> Result<Vec<u8>> {
        self.encode()
    }
}
