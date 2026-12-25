// ----------------------------------------------------------------
// 项目: 音频质量分析器 (Audio Quality Analyzer)
// 模块: analyzer/metrics.rs
// 描述: 此模块定义了项目中用于数据交换和存储的核心数据结构。
//      这些结构体被设计为可序列化和反序列化，以便与 JSON 格式兼容。
// ----------------------------------------------------------------

use serde::{Deserialize, Serialize};

pub const EXTRACTION_VERSION: u32 = 3;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StageStatus {
    #[default]
    Pending,
    Complete,
    Failed,
    NotApplicable,
}

impl StageStatus {
    pub fn needs_run(self) -> bool {
        matches!(self, Self::Pending | Self::Failed)
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractionStages {
    pub probe: StageStatus,
    pub loudness: StageStatus,
    pub sample_stats: StageStatus,
    pub highpass_16k: StageStatus,
    pub highpass_18k: StageStatus,
    pub highpass_20k: StageStatus,
    pub spectrum: StageStatus,
}

impl ExtractionStages {
    fn statuses(&self) -> [StageStatus; 7] {
        [
            self.probe,
            self.loudness,
            self.sample_stats,
            self.highpass_16k,
            self.highpass_18k,
            self.highpass_20k,
            self.spectrum,
        ]
    }

    pub fn complete(&self) -> bool {
        [self.probe, self.loudness, self.sample_stats, self.spectrum]
            .iter()
            .all(|status| *status == StageStatus::Complete)
            && [self.highpass_16k, self.highpass_18k, self.highpass_20k]
                .iter()
                .all(|status| !status.needs_run())
    }

    pub fn has_progress(&self) -> bool {
        self.statuses().contains(&StageStatus::Complete)
    }

    pub fn incomplete_count(&self) -> usize {
        self.statuses()
            .iter()
            .filter(|status| status.needs_run())
            .count()
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpectrumMetrics {
    /// FFT 带内能量与总能量之比，单位 dB。-200 表示低于报告下限。
    pub relative_energy_above_16k_db: Option<f64>,
    pub relative_energy_above_18k_db: Option<f64>,
    pub relative_energy_above_20k_db: Option<f64>,
    /// 在足量分析窗口中重复出现的频谱断崖中心频率。
    pub cutoff_risk_hz: Option<u32>,
    pub analyzed_windows: u64,
    #[serde(default)]
    pub sampled_windows: u64,
    #[serde(default)]
    pub sampled_fraction: f64,
    /// 每声道连续至少三个相同满幅样本计一次。
    pub full_scale_plateau_runs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StageFailure {
    pub stage: String,
    pub code: String,
    pub detail: String,
}

/// `FileMetrics` 结构体是核心数据模型，用于存储从单个音频文件中提取的所有最终技术指标。
///
/// 这个结构体的字段和命名通过 `#[serde(rename = "...")]` 属性与最终的 `analysis_data.json`
/// 文件格式严格对应，确保可以被 `serde_json` 库正确地序列化。
///
/// `#[derive(...)]` 宏:
/// - `Debug`: 方便调试。
/// - `Serialize`, `Deserialize`: `serde` 的核心功能，使其能够与 JSON 等格式进行转换。
/// - `Default`: 方便创建空的或默认的实例。
/// - `Clone`: 允许复制实例。
#[derive(Debug, Serialize, Deserialize, Default, Clone)]
pub struct FileMetrics {
    /// 文件的完整路径。
    /// `#[serde(rename = "filePath")]` 指定在 JSON 中此字段的名称应为 "filePath"。
    #[serde(rename = "filePath")]
    pub file_path: String,

    #[serde(rename = "fileUri", default, skip_serializing_if = "Option::is_none")]
    pub file_uri: Option<String>,

    /// 文件的大小，单位是字节 (bytes)。
    #[serde(rename = "fileSizeBytes")]
    pub file_size_bytes: u64,

    // --- 核心音频指标 ---
    // 所有指标都定义为 `Option<f64>`，因为 FFmpeg 在分析过程中可能因各种原因
    // (如文件损坏、格式不支持等) 而无法提取某个特定指标。这种设计增强了程序的健壮性。
    /// 响度范围 (Loudness Range, LRA)，单位是 LU (Loudness Units)。
    /// 它衡量了音频宏观动态范围的大小。
    #[serde(rename = "lra")]
    pub lra: Option<f64>,

    /// 峰值幅度 (Peak Amplitude)，单位是分贝 (dB)。
    /// 这是音频样本达到的最大绝对值。
    #[serde(rename = "peakAmplitudeDb")]
    pub peak_amplitude_db: Option<f64>,

    /// 整体均方根 (Overall RMS) 电平，单位是分贝 (dB)。
    /// 反映了整个文件的平均响度。
    #[serde(rename = "overallRmsDb")]
    pub overall_rms_db: Option<f64>,

    /// 16kHz 高通滤波后的 RMS 电平，单位是分贝 (dB)。
    /// 用于辅助判断高频信息的丰富程度。
    #[serde(rename = "rmsDbAbove16k")]
    pub rms_db_above_16k: Option<f64>,

    /// 18kHz 高通滤波后的 RMS 电平，单位是分贝 (dB)。
    #[serde(rename = "rmsDbAbove18k")]
    pub rms_db_above_18k: Option<f64>,

    /// 20kHz 高通滤波后的 RMS 电平，单位是分贝 (dB)。
    /// 由高通滤波器估算，包含过渡带贡献。
    #[serde(rename = "rmsDbAbove20k")]
    pub rms_db_above_20k: Option<f64>,

    /// 综合响度，单位 LUFS（ITU-R BS.1770 / EBU R128）。
    #[serde(rename = "integratedLoudnessLufs")]
    pub integrated_loudness_lufs: Option<f64>,

    /// 真峰值，单位 dBTP/dBFS（由 ebur128 true-peak 输出）。
    #[serde(rename = "truePeakDbtp")]
    pub true_peak_dbtp: Option<f64>,

    /// 处理单个文件所花费的时间，单位是毫秒 (ms)。
    /// 用于性能评估。
    #[serde(rename = "processingTimeMs")]
    pub processing_time_ms: u64,

    /// 采样率（Hz），来自 ffprobe 元数据。
    #[serde(rename = "sampleRateHz")]
    pub sample_rate_hz: Option<u32>,

    /// 码率（kbps），来自 ffprobe 元数据。
    #[serde(rename = "bitrateKbps")]
    pub bitrate_kbps: Option<u32>,

    /// 声道数，来自 ffprobe 元数据。
    #[serde(rename = "channels")]
    pub channels: Option<u32>,

    /// 音频编码器名称。
    #[serde(rename = "codecName")]
    pub codec_name: Option<String>,

    /// 容器格式名称。
    #[serde(rename = "containerFormat")]
    pub container_format: Option<String>,

    /// 音频时长（秒）。
    #[serde(rename = "durationSeconds")]
    pub duration_seconds: Option<f64>,

    /// 该条目是否来自增量缓存命中。
    #[serde(rename = "cacheHit", default)]
    pub cache_hit: bool,

    /// 文件内容 SHA-256（用于缓存一致性验证）。
    #[serde(rename = "contentSha256")]
    pub content_sha256: Option<String>,

    /// 风险/失败原因码（例如 E_TIMEOUT, E_PARSE_LRA）。
    #[serde(rename = "errorCodes", default)]
    pub error_codes: Vec<String>,

    #[serde(
        rename = "stageFailures",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub stage_failures: Vec<StageFailure>,

    #[serde(rename = "extractionVersion", default)]
    pub extraction_version: u32,

    #[serde(rename = "extractionStages", default)]
    pub extraction_stages: ExtractionStages,

    #[serde(default)]
    pub spectrum: Option<SpectrumMetrics>,

    #[serde(rename = "scanError", default, skip_serializing_if = "Option::is_none")]
    pub scan_error: Option<String>,

    /// 正满幅样本值，供恢复分析时使用。
    #[serde(
        rename = "positiveFullScale",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub positive_full_scale: Option<f64>,
}

impl FileMetrics {
    pub fn extraction_complete(&self) -> bool {
        self.extraction_version == EXTRACTION_VERSION
            && self.extraction_stages.complete()
            && self.error_codes.is_empty()
    }

    pub fn stages_match_measurements(&self) -> bool {
        let stages = &self.extraction_stages;
        let done = StageStatus::Complete;
        (stages.probe != done
            || (self.sample_rate_hz.is_some_and(|rate| rate > 0)
                && self
                    .channels
                    .is_some_and(|channels| (1..=64).contains(&channels))
                && self.codec_name.is_some()
                && self.positive_full_scale.is_some()))
            && (stages.loudness == done) == self.true_peak_dbtp.is_some()
            && (stages.sample_stats == done)
                == (self.peak_amplitude_db.is_some() && self.overall_rms_db.is_some())
            && (stages.highpass_16k == done) == self.rms_db_above_16k.is_some()
            && (stages.highpass_18k == done) == self.rms_db_above_18k.is_some()
            && (stages.highpass_20k == done) == self.rms_db_above_20k.is_some()
            && (stages.spectrum == done) == self.spectrum.is_some()
    }
}
