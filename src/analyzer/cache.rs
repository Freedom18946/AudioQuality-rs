use crate::analyzer::metrics::{FileMetrics, StageStatus, EXTRACTION_VERSION};
use crate::analyzer::safe_io;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{File, Metadata};
use std::io::{self, BufReader, Read, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const CACHE_VERSION: u32 = 3;
const CACHE_READ_LIMIT: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolIdentity {
    pub ffmpeg: String,
    pub ffprobe: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileFingerprint {
    pub mtime_unix_secs: u64,
    pub file_size_bytes: u64,
    pub content_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheEntry {
    fingerprint: FileFingerprint,
    tools: ToolIdentity,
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
        let file = match safe_io::open_regular(path, false) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => {
                return Err(error).with_context(|| format!("无法打开缓存: {}", path.display()))
            }
        };
        ensure!(file.metadata()?.len() <= CACHE_READ_LIMIT, "缓存文件过大");
        let mut bytes = Vec::new();
        file.take(CACHE_READ_LIMIT + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= CACHE_READ_LIMIT, "缓存文件过大");
        let cache: AnalysisCache = serde_json::from_slice(&bytes)
            .with_context(|| format!("解析缓存文件失败: {}", path.display()))?;

        if cache.version != CACHE_VERSION {
            return Ok(Self::default());
        }

        Ok(cache)
    }

    pub fn save(&self, path: &Path, safe_mode: bool) -> Result<()> {
        safe_io::atomic_write(path, safe_mode, |writer| {
            serde_json::to_writer(&mut *writer, self).context("序列化缓存失败")?;
            writer.flush()?;
            ensure!(
                writer.get_ref().metadata()?.len() <= CACHE_READ_LIMIT,
                "缓存文件过大"
            );
            Ok(())
        })
    }

    pub fn lookup(
        &self,
        file_path: &Path,
        fingerprint: &FileFingerprint,
        tools: &ToolIdentity,
    ) -> Option<FileMetrics> {
        let entry = self.entries.get(&normalize_cache_key(file_path))?;
        if entry.fingerprint != *fingerprint
            || entry.metrics.extraction_version != EXTRACTION_VERSION
            || entry.tools.ffmpeg != tools.ffmpeg
            || (entry.metrics.extraction_stages.probe == StageStatus::Complete
                && entry.tools.ffprobe != tools.ffprobe)
            || !entry.metrics.stages_match_measurements()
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
        tools: &ToolIdentity,
        metrics: &FileMetrics,
    ) -> bool {
        if metrics.cache_hit
            || !metrics.extraction_stages.has_progress()
            || !metrics.stages_match_measurements()
        {
            return false;
        }
        let key = normalize_cache_key(file_path);
        if self.entries.get(&key).is_some_and(|entry| {
            entry.fingerprint == fingerprint
                && &entry.tools == tools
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
                tools: tools.clone(),
                metrics: metrics.clone(),
            },
        );
        true
    }

    pub fn prune_deleted(&mut self) -> bool {
        let before = self.entries.len();
        self.entries.retain(|path, _| {
            path.starts_with('\0') || !matches!(Path::new(path).symlink_metadata(), Err(error) if error.kind() == io::ErrorKind::NotFound)
        });
        self.entries.len() != before
    }
}

pub fn fingerprint_file(file: &File, path: &Path, metadata: &Metadata) -> Result<FileFingerprint> {
    let mtime_unix_secs = metadata
        .modified()
        .ok()
        .and_then(system_time_to_unix_secs)
        .unwrap_or(0);

    let content_sha256 = sha256_file(file)?;
    ensure_unchanged(path, metadata)?;
    Ok(FileFingerprint {
        mtime_unix_secs,
        file_size_bytes: metadata.len(),
        content_sha256,
    })
}

pub fn ensure_unchanged(path: &Path, before: &Metadata) -> Result<()> {
    let after = path
        .symlink_metadata()
        .with_context(|| format!("[E_FILE_CHANGED] 无法重新检查文件: {}", path.display()))?;
    let unchanged =
        after.is_file() && before.len() == after.len() && before.modified()? == after.modified()?;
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

pub fn sha256_file(file: &File) -> Result<String> {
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
    if let Some(path) = path.to_str() {
        return path.to_owned();
    }
    let hex: String = path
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
        let tools = ToolIdentity {
            ffmpeg: "first".to_owned(),
            ffprobe: Some("probe".to_owned()),
        };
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
            true_peak_dbtp: Some(-1.0),
            peak_amplitude_db: Some(-1.0),
            overall_rms_db: Some(-15.0),
            spectrum: Some(Default::default()),
            ..FileMetrics::default()
        };
        assert!(cache.upsert(path, fp.clone(), &tools, &metrics));
        assert!(!cache.lookup(path, &fp, &tools).unwrap().cache_hit);
        assert!(!cache.upsert(path, fp.clone(), &tools, &metrics));

        metrics.extraction_stages.probe = Complete;
        metrics.sample_rate_hz = Some(32000);
        metrics.channels = Some(2);
        metrics.codec_name = Some("flac".to_owned());
        metrics.positive_full_scale = Some(1.0);
        metrics.error_codes.clear();
        assert!(cache.upsert(path, fp.clone(), &tools, &metrics));
        let hit = cache.lookup(path, &fp, &tools).unwrap();
        assert!(hit.cache_hit);
        assert!(!cache.upsert(path, fp.clone(), &tools, &hit));
        assert!(cache
            .lookup(
                path,
                &fp,
                &ToolIdentity {
                    ffmpeg: "upgraded".to_owned(),
                    ..tools.clone()
                }
            )
            .is_none());
        assert!(cache
            .lookup(
                path,
                &FileFingerprint {
                    content_sha256: "changed".to_owned(),
                    ..fp.clone()
                },
                &tools,
            )
            .is_none());

        metrics.extraction_version -= 1;
        assert!(cache.upsert(path, fp.clone(), &tools, &metrics));
        assert!(cache.lookup(path, &fp, &tools).is_none());
    }
}
