use crate::analyzer::metrics::{FileMetrics, EXTRACTION_VERSION};
use crate::analyzer::safe_io;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{File, Metadata};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const CACHE_VERSION: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileFingerprint {
    pub mtime_unix_secs: u64,
    pub file_size_bytes: u64,
    pub content_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheEntry {
    fingerprint: FileFingerprint,
    metrics: FileMetrics,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalysisCache {
    version: u32,
    entries: HashMap<String, CacheEntry>,
}

impl Default for AnalysisCache {
    fn default() -> Self {
        Self {
            version: CACHE_VERSION,
            entries: HashMap::new(),
        }
    }
}

impl AnalysisCache {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }

        let content = std::fs::read_to_string(path)
            .with_context(|| format!("读取缓存文件失败: {}", path.display()))?;
        let cache: AnalysisCache = serde_json::from_str(&content)
            .with_context(|| format!("解析缓存文件失败: {}", path.display()))?;

        if cache.version != CACHE_VERSION {
            return Ok(Self::default());
        }

        Ok(cache)
    }

    pub fn save(&self, path: &Path, safe_mode: bool) -> Result<()> {
        safe_io::atomic_write(path, safe_mode, |writer| {
            serde_json::to_writer_pretty(writer, self).context("序列化缓存失败")
        })
    }

    pub fn lookup(&self, file_path: &Path, fingerprint: &FileFingerprint) -> Option<FileMetrics> {
        let entry = self.entries.get(&normalize_cache_key(file_path))?;
        if entry.fingerprint != *fingerprint
            || entry.metrics.extraction_version != EXTRACTION_VERSION
        {
            return None;
        }

        let mut metrics = entry.metrics.clone();
        metrics.cache_hit = metrics.extraction_complete();
        Some(metrics)
    }

    pub fn upsert(
        &mut self,
        file_path: &Path,
        fingerprint: FileFingerprint,
        metrics: &FileMetrics,
    ) -> bool {
        if metrics.cache_hit || !metrics.extraction_stages.has_progress() {
            return false;
        }
        let key = normalize_cache_key(file_path);
        if self.entries.get(&key).is_some_and(|entry| {
            entry.fingerprint == fingerprint
                && entry.metrics.extraction_version == metrics.extraction_version
                && entry.metrics.extraction_stages == metrics.extraction_stages
                && entry.metrics.error_codes == metrics.error_codes
        }) {
            return false;
        }
        self.entries.insert(
            key,
            CacheEntry {
                fingerprint,
                metrics: metrics.clone(),
            },
        );
        true
    }
}

pub fn fingerprint_file(path: &Path) -> Result<(FileFingerprint, Metadata)> {
    let file =
        File::open(path).with_context(|| format!("无法打开文件用于哈希: {}", path.display()))?;
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "路径不是普通文件: {}", path.display());
    let mtime_unix_secs = metadata
        .modified()
        .ok()
        .and_then(system_time_to_unix_secs)
        .unwrap_or(0);

    let content_sha256 = sha256_file(file)?;
    ensure_unchanged(path, &metadata)?;
    Ok((
        FileFingerprint {
            mtime_unix_secs,
            file_size_bytes: metadata.len(),
            content_sha256,
        },
        metadata,
    ))
}

pub fn ensure_unchanged(path: &Path, before: &Metadata) -> Result<()> {
    let after = path.metadata()?;
    let unchanged = before.len() == after.len() && before.modified()? == after.modified()?;
    #[cfg(unix)]
    let unchanged = {
        use std::os::unix::fs::MetadataExt;
        unchanged
            && before.dev() == after.dev()
            && before.ino() == after.ino()
            && (before.ctime(), before.ctime_nsec()) == (after.ctime(), after.ctime_nsec())
    };
    ensure!(
        unchanged,
        "[E_FILE_CHANGED] 分析期间文件发生变化: {}",
        path.display()
    );
    Ok(())
}

fn sha256_file(file: File) -> Result<String> {
    let mut reader = BufReader::new(file);
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];

    loop {
        let n = reader.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }

    Ok(format!("{:x}", hasher.finalize()))
}

fn normalize_cache_key(path: &Path) -> String {
    let canonical: PathBuf = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if let Some(path) = canonical.to_str() {
        return path.to_owned();
    }
    let hex: String = canonical
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("\0{hex}")
}

fn system_time_to_unix_secs(time: SystemTime) -> Option<u64> {
    time.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyzer::metrics::{ExtractionStages, StageStatus::*};

    #[test]
    fn cache_only_hits_completed_current_extraction() {
        let mut cache = AnalysisCache::default();
        let path = Path::new("/tmp/a.flac");
        let fp = FileFingerprint {
            mtime_unix_secs: 1,
            file_size_bytes: 1,
            content_sha256: "abc".to_owned(),
        };
        let mut metrics = FileMetrics {
            extraction_version: EXTRACTION_VERSION,
            extraction_stages: ExtractionStages {
                probe: Failed,
                loudness: Complete,
                sample_stats: Complete,
                highpass_16k: NotApplicable,
                highpass_18k: NotApplicable,
                highpass_20k: NotApplicable,
                spectrum: Complete,
            },
            error_codes: vec!["E_TIMEOUT".to_owned()],
            ..FileMetrics::default()
        };
        assert!(cache.upsert(path, fp.clone(), &metrics));
        assert!(!cache.lookup(path, &fp).unwrap().cache_hit);
        assert!(!cache.upsert(path, fp.clone(), &metrics));

        metrics.extraction_stages.probe = Complete;
        metrics.error_codes.clear();
        assert!(cache.upsert(path, fp.clone(), &metrics));
        let hit = cache.lookup(path, &fp).unwrap();
        assert!(hit.cache_hit);
        assert!(!cache.upsert(path, fp.clone(), &hit));
        assert!(cache
            .lookup(
                path,
                &FileFingerprint {
                    content_sha256: "changed".to_owned(),
                    ..fp.clone()
                }
            )
            .is_none());

        metrics.extraction_version -= 1;
        assert!(cache.upsert(path, fp.clone(), &metrics));
        assert!(cache.lookup(path, &fp).is_none());
    }
}
