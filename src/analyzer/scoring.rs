use super::metrics::{FileMetrics, EXTRACTION_VERSION};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScoringProfile {
    #[serde(rename = "pop")]
    Pop,
    #[serde(rename = "broadcast")]
    Broadcast,
    #[serde(rename = "archive")]
    Archive,
}

impl ScoringProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            ScoringProfile::Pop => "pop",
            ScoringProfile::Broadcast => "broadcast",
            ScoringProfile::Archive => "archive",
        }
    }
}

impl FromStr for ScoringProfile {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "pop" | "kpop" | "jpop" | "apop" => Ok(ScoringProfile::Pop),
            "broadcast" => Ok(ScoringProfile::Broadcast),
            "archive" => Ok(ScoringProfile::Archive),
            _ => Err(format!(
                "不支持的 profile: {s}，可选: pop/broadcast/archive"
            )),
        }
    }
}

#[derive(Debug, Clone)]
struct ProfileConfig {
    target_lufs: f64,
    loudness_soft_range_low: f64,
    loudness_soft_range_high: f64,
    true_peak_limit: f64,
    true_peak_score_zero: f64,
    lra_poor_max: f64,
    lra_low_max: f64,
    lra_excellent_min: f64,
    lra_excellent_max: f64,
    lra_acceptable_max: f64,
    lra_too_high: f64,
    bitrate_low_kbps: u32,
    bitrate_high_kbps: u32,
}

impl ProfileConfig {
    fn from_profile(profile: ScoringProfile) -> Self {
        match profile {
            ScoringProfile::Pop => Self {
                target_lufs: -9.0,
                loudness_soft_range_low: -13.0,
                loudness_soft_range_high: -6.0,
                true_peak_limit: 0.1,
                true_peak_score_zero: 1.0,
                lra_poor_max: 3.0,
                lra_low_max: 5.0,
                lra_excellent_min: 5.5,
                lra_excellent_max: 10.0,
                lra_acceptable_max: 14.0,
                lra_too_high: 18.0,
                bitrate_low_kbps: 192,
                bitrate_high_kbps: 256,
            },
            ScoringProfile::Broadcast => Self {
                target_lufs: -23.0,
                loudness_soft_range_low: -25.0,
                loudness_soft_range_high: -22.0,
                true_peak_limit: -1.0,
                true_peak_score_zero: 0.0,
                lra_poor_max: 4.0,
                lra_low_max: 6.0,
                lra_excellent_min: 6.0,
                lra_excellent_max: 15.0,
                lra_acceptable_max: 20.0,
                lra_too_high: 24.0,
                bitrate_low_kbps: 192,
                bitrate_high_kbps: 256,
            },
            ScoringProfile::Archive => Self {
                target_lufs: -18.0,
                loudness_soft_range_low: -24.0,
                loudness_soft_range_high: -10.0,
                true_peak_limit: -0.1,
                true_peak_score_zero: 0.5,
                lra_poor_max: 2.5,
                lra_low_max: 4.0,
                lra_excellent_min: 5.0,
                lra_excellent_max: 14.0,
                lra_acceptable_max: 20.0,
                lra_too_high: 24.0,
                bitrate_low_kbps: 160,
                bitrate_high_kbps: 256,
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum QualityStatus {
    #[serde(rename = "质量良好")]
    Good,
    #[serde(rename = "数据不完整")]
    Incomplete,
    #[serde(rename = "有效响度数据不足")]
    InsufficientAudio,
    #[serde(rename = "波形削波迹象")]
    Clipped,
    #[serde(rename = "超交付真峰值阈值")]
    PeakDeliveryExceeded,
    #[serde(rename = "真峰值风险")]
    TruePeakRisk,
    #[serde(rename = "响度偏离目标")]
    LoudnessOffTarget,
    #[serde(rename = "极低宏观动态", alias = "严重压缩")]
    SeverelyCompressed,
    #[serde(rename = "低动态")]
    LowDynamic,
    #[serde(rename = "低码率")]
    LowBitrate,
    #[serde(rename = "低采样率")]
    LowSampleRate,
    #[serde(rename = "单声道")]
    Mono,
}

impl std::fmt::Display for QualityStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let status_str = match self {
            QualityStatus::Good => "质量良好",
            QualityStatus::Incomplete => "数据不完整",
            QualityStatus::InsufficientAudio => "有效响度数据不足",
            QualityStatus::Clipped => "波形削波迹象",
            QualityStatus::PeakDeliveryExceeded => "超交付真峰值阈值",
            QualityStatus::TruePeakRisk => "真峰值风险",
            QualityStatus::LoudnessOffTarget => "响度偏离目标",
            QualityStatus::SeverelyCompressed => "极低宏观动态",
            QualityStatus::LowDynamic => "低动态",
            QualityStatus::LowBitrate => "低码率",
            QualityStatus::LowSampleRate => "低采样率",
            QualityStatus::Mono => "单声道",
        };
        write!(f, "{status_str}")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QualityAnalysis {
    #[serde(rename = "质量分")]
    pub quality_score: Option<i32>,
    #[serde(rename = "状态")]
    pub status: QualityStatus,
    #[serde(rename = "备注")]
    pub notes: String,
    #[serde(rename = "profile")]
    pub profile: String,
    #[serde(rename = "confidence")]
    pub confidence: f64,
    #[serde(flatten)]
    pub peak_findings: PeakFindings,
    #[serde(flatten)]
    pub metrics: FileMetrics,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeakFindings {
    pub peak_delivery_exceeded: bool,
    pub true_peak_risk: bool,
    pub waveform_clipping_evidence: bool,
}

pub struct QualityScorer {
    profile: ScoringProfile,
    config: ProfileConfig,
}

impl QualityScorer {
    pub fn new() -> Self {
        Self::with_profile(ScoringProfile::Pop)
    }

    pub fn with_profile(profile: ScoringProfile) -> Self {
        Self {
            profile,
            config: ProfileConfig::from_profile(profile),
        }
    }

    pub fn analyze_file(&self, metrics: FileMetrics) -> QualityAnalysis {
        let peak_findings = self.peak_findings(&metrics);
        let status = self.determine_status(&metrics, &peak_findings);
        let notes = self.generate_notes(&metrics, &status, &peak_findings);
        let quality_score = (status != QualityStatus::Incomplete
            && status != QualityStatus::InsufficientAudio
            && (metrics.extraction_version != EXTRACTION_VERSION
                || (metrics.integrated_loudness_lufs.is_some() && metrics.lra.is_some())))
        .then(|| self.calculate_quality_score(&metrics, &peak_findings));
        let confidence = self.estimate_confidence(&metrics);

        QualityAnalysis {
            quality_score,
            status,
            notes,
            profile: self.profile.as_str().to_string(),
            confidence,
            peak_findings,
            metrics,
        }
    }

    pub fn analyze_files(&self, metrics_list: Vec<FileMetrics>) -> Vec<QualityAnalysis> {
        use rayon::prelude::*;

        if metrics_list.len() < 10 {
            metrics_list
                .into_iter()
                .map(|m| self.analyze_file(m))
                .collect()
        } else {
            metrics_list
                .into_par_iter()
                .map(|m| self.analyze_file(m))
                .collect()
        }
    }
}

impl Default for QualityScorer {
    fn default() -> Self {
        Self::new()
    }
}

impl QualityScorer {
    fn peak_findings(&self, metrics: &FileMetrics) -> PeakFindings {
        PeakFindings {
            peak_delivery_exceeded: metrics
                .true_peak_dbtp
                .is_some_and(|tp| tp > self.config.true_peak_limit),
            true_peak_risk: metrics.true_peak_dbtp.is_some_and(|tp| tp > 0.0),
            waveform_clipping_evidence: metrics
                .spectrum
                .as_ref()
                .is_some_and(|spectrum| spectrum.full_scale_plateau_runs > 0),
        }
    }

    fn determine_status(&self, metrics: &FileMetrics, peaks: &PeakFindings) -> QualityStatus {
        let extracted = metrics.extraction_version == EXTRACTION_VERSION;
        if (extracted && !metrics.extraction_complete())
            || (!extracted && self.count_missing_critical_fields(metrics) >= 2)
        {
            return QualityStatus::Incomplete;
        }
        if peaks.waveform_clipping_evidence {
            return QualityStatus::Clipped;
        }
        if peaks.true_peak_risk {
            return QualityStatus::TruePeakRisk;
        }
        if peaks.peak_delivery_exceeded {
            return QualityStatus::PeakDeliveryExceeded;
        }
        if extracted && (metrics.integrated_loudness_lufs.is_none() || metrics.lra.is_none()) {
            return QualityStatus::InsufficientAudio;
        }

        if let Some(i_lufs) = metrics.integrated_loudness_lufs {
            if i_lufs < self.config.loudness_soft_range_low
                || i_lufs > self.config.loudness_soft_range_high
            {
                return QualityStatus::LoudnessOffTarget;
            }
        }

        if self.is_lossy(metrics)
            && matches!(metrics.bitrate_kbps, Some(bitrate) if bitrate < self.config.bitrate_low_kbps)
        {
            return QualityStatus::LowBitrate;
        }

        if matches!(metrics.sample_rate_hz, Some(sr) if sr < 44_100) {
            return QualityStatus::LowSampleRate;
        }

        if matches!(metrics.channels, Some(ch) if ch < 2) {
            return QualityStatus::Mono;
        }

        if let Some(lra) = metrics.lra {
            if lra < self.config.lra_poor_max {
                return QualityStatus::SeverelyCompressed;
            }
            if lra < self.config.lra_low_max {
                return QualityStatus::LowDynamic;
            }
        }

        QualityStatus::Good
    }

    fn count_missing_critical_fields(&self, metrics: &FileMetrics) -> i32 {
        let mut missing_count = 0;

        if metrics.overall_rms_db.is_none() {
            missing_count += 1;
        }
        if metrics.lra.is_none() {
            missing_count += 1;
        }
        if metrics.integrated_loudness_lufs.is_none() {
            missing_count += 1;
        }
        if metrics.true_peak_dbtp.is_none() && metrics.peak_amplitude_db.is_none() {
            missing_count += 1;
        }

        missing_count
    }

    fn generate_notes(
        &self,
        metrics: &FileMetrics,
        status: &QualityStatus,
        peaks: &PeakFindings,
    ) -> String {
        let mut notes = Vec::new();
        notes.push(format!("评分档案: {}", self.profile.as_str()));

        match status {
            QualityStatus::Incomplete => {
                notes.push("关键数据缺失，分析置信度较低。".to_string());
            }
            QualityStatus::InsufficientAudio => {}
            QualityStatus::Clipped
            | QualityStatus::TruePeakRisk
            | QualityStatus::PeakDeliveryExceeded => {}
            QualityStatus::LoudnessOffTarget => {
                if let Some(i) = metrics.integrated_loudness_lufs {
                    notes.push(format!(
                        "综合响度偏离目标 (I: {i:.1} LUFS, target: {:.1} LUFS)。",
                        self.config.target_lufs
                    ));
                }
            }
            QualityStatus::SeverelyCompressed => {
                if let Some(lra) = metrics.lra {
                    notes.push(format!("动态范围极低 (LRA: {lra:.1} LU)。"));
                }
            }
            QualityStatus::LowDynamic => {
                if let Some(lra) = metrics.lra {
                    notes.push(format!("动态范围偏低 (LRA: {lra:.1} LU)。"));
                }
            }
            QualityStatus::LowBitrate => {
                if let Some(bitrate) = metrics.bitrate_kbps {
                    notes.push(format!("有损码率偏低 ({bitrate} kbps)。"));
                }
            }
            QualityStatus::LowSampleRate => {
                if let Some(sr) = metrics.sample_rate_hz {
                    notes.push(format!("采样率偏低 ({sr} Hz)。"));
                }
            }
            QualityStatus::Mono => {
                notes.push("当前文件为单声道。".to_string());
            }
            QualityStatus::Good => {
                notes.push("关键技术指标在目标范围内。".to_string());
            }
        }
        if metrics.extraction_complete()
            && (metrics.integrated_loudness_lufs.is_none() || metrics.lra.is_none())
        {
            notes.push("响度或响度范围缺少足够的有效分析窗口，综合分留空。".to_string());
        }

        if let Some(tp) = metrics.true_peak_dbtp {
            if peaks.peak_delivery_exceeded {
                notes.push(format!(
                    "真峰值 {tp:.2} dBTP 超过交付阈值 {:.2} dBTP。",
                    self.config.true_peak_limit
                ));
            }
            if peaks.true_peak_risk {
                notes.push(format!(
                    "真峰值 {tp:.2} dBTP 超过 0 dBTP，存在重建过载风险。"
                ));
            }
        }
        if let Some(spectrum) = &metrics.spectrum {
            if peaks.waveform_clipping_evidence {
                notes.push(format!(
                    "检测到 {} 处连续满幅平顶。",
                    spectrum.full_scale_plateau_runs
                ));
            }
            if let Some(hz) = spectrum.cutoff_risk_hz {
                notes.push(format!(
                    "约 {hz} Hz 处多次出现频谱陡降，可复核频谱与母带来源。"
                ));
            }
        }

        notes.join(" | ")
    }

    fn calculate_quality_score(&self, metrics: &FileMetrics, peaks: &PeakFindings) -> i32 {
        let mut total_score = (self.calculate_compliance_score(metrics)
            + self.calculate_dynamics_score(metrics)
            + self.calculate_integrity_score(metrics))
            * (100.0 / 65.0);

        if self.is_lossy(metrics)
            && matches!(metrics.bitrate_kbps, Some(bitrate) if bitrate < self.config.bitrate_low_kbps)
        {
            total_score -= 12.0;
        }
        if matches!(metrics.sample_rate_hz, Some(sr) if sr < 44_100) {
            total_score -= 10.0;
        }
        if matches!(metrics.channels, Some(ch) if ch < 2) {
            total_score -= 3.0;
        }

        if metrics.lra.is_some_and(|lra| lra < self.config.lra_low_max) {
            total_score = total_score.min(89.0);
        }
        if peaks.waveform_clipping_evidence {
            total_score = total_score.min(85.0);
        }
        if peaks.true_peak_risk {
            total_score = total_score.min(92.0);
        }
        if peaks.peak_delivery_exceeded {
            total_score = total_score.min(89.0);
        }

        self.apply_continuous_scaling(total_score, metrics)
            .clamp(0.0, 99.0)
            .round() as i32
    }

    fn apply_continuous_scaling(&self, raw_score: f64, metrics: &FileMetrics) -> f64 {
        const THRESHOLD: f64 = 82.0;
        if raw_score <= THRESHOLD {
            return raw_score;
        }
        let readiness = self.estimate_elite_readiness(metrics);
        let keep_ratio = 0.15 + readiness.powf(0.7) * 0.85;
        let excess = raw_score - THRESHOLD;
        THRESHOLD + excess * keep_ratio
    }

    fn estimate_elite_readiness(&self, metrics: &FileMetrics) -> f64 {
        let (elite_loudness_min, elite_loudness_max) = self.elite_loudness_range();
        let loudness_score = metrics
            .integrated_loudness_lufs
            .map(|value| {
                self.soft_band_score(
                    value,
                    elite_loudness_min,
                    elite_loudness_max,
                    self.config.loudness_soft_range_low,
                    self.config.loudness_soft_range_high,
                )
            })
            .unwrap_or(0.0);

        let tp_score = metrics
            .true_peak_dbtp
            .map(|tp| {
                let elite_tp_max = self.elite_true_peak_max();
                let soft_tp_max = self.config.true_peak_score_zero.max(elite_tp_max + 0.6);
                if tp <= elite_tp_max {
                    1.0
                } else if tp <= soft_tp_max {
                    self.map_to_score(tp, elite_tp_max, soft_tp_max, 1.0, 0.0)
                } else {
                    0.0
                }
            })
            .unwrap_or_else(|| {
                metrics
                    .peak_amplitude_db
                    .map(|peak| {
                        if peak <= -1.0 {
                            0.9
                        } else if peak <= 0.0 {
                            self.map_to_score(peak, -1.0, 0.0, 0.9, 0.0)
                        } else {
                            0.0
                        }
                    })
                    .unwrap_or(0.0)
            });

        let (elite_lra_min, elite_lra_max) = self.elite_lra_range();
        let lra_score = metrics
            .lra
            .map(|value| {
                self.soft_band_score(
                    value,
                    elite_lra_min,
                    elite_lra_max,
                    self.config.lra_poor_max,
                    self.config.lra_acceptable_max,
                )
            })
            .unwrap_or(0.0);

        let bitrate_score = if self.is_lossy(metrics) {
            metrics
                .bitrate_kbps
                .map(|bitrate| {
                    let bitrate = bitrate as f64;
                    if bitrate >= self.config.bitrate_high_kbps as f64 {
                        1.0
                    } else if bitrate >= self.config.bitrate_low_kbps as f64 {
                        self.map_to_score(
                            bitrate,
                            self.config.bitrate_low_kbps as f64,
                            self.config.bitrate_high_kbps as f64,
                            0.35,
                            1.0,
                        )
                    } else {
                        0.0
                    }
                })
                .unwrap_or(0.0)
        } else if metrics.codec_name.as_deref().is_some_and(is_lossless) {
            1.0
        } else {
            0.5
        };

        ((loudness_score * 0.26 + tp_score * 0.20 + lra_score * 0.22 + bitrate_score * 0.12) / 0.80)
            .clamp(0.0, 1.0)
    }

    fn elite_loudness_range(&self) -> (f64, f64) {
        match self.profile {
            ScoringProfile::Pop => (-10.5, -7.5),
            ScoringProfile::Broadcast => (-24.0, -22.5),
            ScoringProfile::Archive => (-20.0, -12.0),
        }
    }

    fn elite_true_peak_max(&self) -> f64 {
        match self.profile {
            ScoringProfile::Pop => -0.2,
            ScoringProfile::Broadcast => -1.0,
            ScoringProfile::Archive => -0.3,
        }
    }

    fn elite_lra_range(&self) -> (f64, f64) {
        match self.profile {
            ScoringProfile::Pop => (4.5, 11.0),
            ScoringProfile::Broadcast => (6.0, 15.0),
            ScoringProfile::Archive => (4.0, 16.0),
        }
    }

    fn soft_band_score(
        &self,
        value: f64,
        preferred_min: f64,
        preferred_max: f64,
        soft_min: f64,
        soft_max: f64,
    ) -> f64 {
        if value >= preferred_min && value <= preferred_max {
            return 1.0;
        }

        if value < preferred_min {
            if preferred_min <= soft_min {
                return 0.0;
            }
            if value >= soft_min {
                return self.map_to_score(value, soft_min, preferred_min, 0.0, 1.0);
            }
            return 0.0;
        }

        if preferred_max >= soft_max {
            return 0.0;
        }
        if value <= soft_max {
            return self.map_to_score(value, preferred_max, soft_max, 1.0, 0.0);
        }

        0.0
    }

    fn calculate_compliance_score(&self, metrics: &FileMetrics) -> f64 {
        let loudness_score = if let Some(i_lufs) = metrics.integrated_loudness_lufs {
            let delta = (i_lufs - self.config.target_lufs).abs();
            if delta <= 1.0 {
                20.0
            } else if delta <= 3.0 {
                self.map_to_score(delta, 1.0, 3.0, 20.0, 12.0)
            } else if delta <= 6.0 {
                self.map_to_score(delta, 3.0, 6.0, 12.0, 2.0)
            } else {
                self.map_to_score(delta, 6.0, 7.0, 2.0, 0.0)
            }
        } else {
            0.0
        };

        let peak_score = if let Some(tp) = metrics.true_peak_dbtp {
            self.map_to_score(
                tp,
                self.config.true_peak_limit,
                self.config.true_peak_score_zero,
                15.0,
                0.0,
            )
        } else if let Some(peak) = metrics.peak_amplitude_db {
            if peak <= -1.0 {
                8.0
            } else if peak <= 0.0 {
                self.map_to_score(peak, -1.0, 0.0, 8.0, 2.0)
            } else {
                0.0
            }
        } else {
            0.0
        };

        loudness_score + peak_score
    }

    fn calculate_dynamics_score(&self, metrics: &FileMetrics) -> f64 {
        let Some(lra) = metrics.lra.filter(|lra| lra.is_finite()) else {
            return 0.0;
        };
        let config = &self.config;

        if lra < config.lra_poor_max {
            self.map_to_score(lra, 0.0, config.lra_poor_max, 0.0, 5.0)
        } else if lra < config.lra_low_max {
            let at_low_max = if config.lra_low_max == config.lra_excellent_min {
                20.0
            } else {
                12.0
            };
            self.map_to_score(
                lra,
                config.lra_poor_max,
                config.lra_low_max,
                5.0,
                at_low_max,
            )
        } else if lra < config.lra_excellent_min {
            self.map_to_score(
                lra,
                config.lra_low_max,
                config.lra_excellent_min,
                12.0,
                20.0,
            )
        } else if lra <= config.lra_excellent_max {
            20.0
        } else if lra <= config.lra_acceptable_max {
            self.map_to_score(
                lra,
                config.lra_excellent_max,
                config.lra_acceptable_max,
                20.0,
                13.0,
            )
        } else {
            self.map_to_score(
                lra,
                config.lra_acceptable_max,
                config.lra_too_high,
                13.0,
                10.0,
            )
        }
    }

    fn calculate_integrity_score(&self, metrics: &FileMetrics) -> f64 {
        let missing = self.count_missing_critical_fields(metrics) as f64;
        let mut score = (10.0 - missing * 3.0).max(0.0);
        if !metrics.error_codes.is_empty() {
            score = (score - 2.0_f64.min(metrics.error_codes.len() as f64)).max(0.0);
        }
        score
    }

    fn estimate_confidence(&self, metrics: &FileMetrics) -> f64 {
        let missing = self.count_missing_critical_fields(metrics) as f64;
        let mut confidence = 1.0 - missing * 0.18;
        if metrics.extraction_version == EXTRACTION_VERSION {
            confidence -= 0.10 * metrics.extraction_stages.incomplete_count() as f64;
            if metrics
                .spectrum
                .as_ref()
                .is_some_and(|spectrum| spectrum.analyzed_windows == 0)
            {
                confidence -= 0.05;
            }
        } else {
            confidence -= 0.08 * metrics.error_codes.len() as f64;
        }
        confidence.clamp(0.1, 1.0)
    }

    fn map_to_score(
        &self,
        value: f64,
        in_min: f64,
        in_max: f64,
        out_min: f64,
        out_max: f64,
    ) -> f64 {
        if (in_max - in_min).abs() < f64::EPSILON {
            return out_min;
        }

        let clamped_value = value.clamp(in_min, in_max);
        out_min + (clamped_value - in_min) * (out_max - out_min) / (in_max - in_min)
    }

    fn is_lossy(&self, metrics: &FileMetrics) -> bool {
        if let Some(codec) = metrics.codec_name.as_deref() {
            return codec.starts_with("adpcm_")
                || matches!(
                    codec,
                    "mp3"
                        | "aac"
                        | "vorbis"
                        | "opus"
                        | "wmav1"
                        | "wmav2"
                        | "wmapro"
                        | "wmavoice"
                        | "mp2"
                        | "ac3"
                        | "eac3"
                        | "aac_latm"
                        | "speex"
                        | "pcm_alaw"
                        | "pcm_mulaw"
                );
        }
        let extension = Path::new(&metrics.file_path)
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        matches!(
            extension.as_str(),
            "mp3" | "aac" | "m4a" | "ogg" | "opus" | "wma"
        )
    }
}

fn is_lossless(codec: &str) -> bool {
    (codec.starts_with("pcm_") && !matches!(codec, "pcm_alaw" | "pcm_mulaw" | "pcm_vidc"))
        || matches!(
            codec,
            "flac" | "alac" | "ape" | "wavpack" | "wmalossless" | "tta" | "shorten"
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_test_metrics() -> FileMetrics {
        FileMetrics {
            file_path: "test.flac".to_string(),
            file_size_bytes: 1_000_000,
            lra: Some(8.5),
            peak_amplitude_db: Some(-1.5),
            overall_rms_db: Some(-18.0),
            rms_db_above_16k: Some(-60.0),
            rms_db_above_18k: Some(-75.0),
            rms_db_above_20k: Some(-85.0),
            integrated_loudness_lufs: Some(-9.5),
            true_peak_dbtp: Some(-1.2),
            processing_time_ms: 1000,
            sample_rate_hz: Some(44_100),
            bitrate_kbps: Some(900),
            channels: Some(2),
            codec_name: Some("flac".to_string()),
            container_format: Some("flac".to_string()),
            duration_seconds: Some(60.0),
            cache_hit: false,
            content_sha256: Some("abc".to_string()),
            ..FileMetrics::default()
        }
    }

    #[test]
    fn test_profile_parse() {
        assert_eq!(
            ScoringProfile::from_str("pop").ok(),
            Some(ScoringProfile::Pop)
        );
        assert_eq!(
            ScoringProfile::from_str("kpop").ok(),
            Some(ScoringProfile::Pop)
        );
        assert!(ScoringProfile::from_str("unknown").is_err());
    }

    #[test]
    fn test_default_profile_is_pop() {
        let scorer = QualityScorer::new();
        assert_eq!(scorer.profile, ScoringProfile::Pop);
    }

    #[test]
    fn test_determine_status_good_quality() {
        let scorer = QualityScorer::new();
        let metrics = create_test_metrics();
        let status = scorer.analyze_file(metrics.clone()).status;
        assert_eq!(status, QualityStatus::Good);
    }

    #[test]
    fn test_determine_status_loudness_off_target() {
        let scorer = QualityScorer::new();
        let mut metrics = create_test_metrics();
        metrics.integrated_loudness_lufs = Some(-4.0);
        let status = scorer.analyze_file(metrics.clone()).status;
        assert_eq!(status, QualityStatus::LoudnessOffTarget);
    }

    #[test]
    fn test_determine_status_true_peak_risk() {
        let scorer = QualityScorer::new();
        let mut metrics = create_test_metrics();
        metrics.true_peak_dbtp = Some(0.3);
        let status = scorer.analyze_file(metrics.clone()).status;
        assert_eq!(status, QualityStatus::TruePeakRisk);
    }

    #[test]
    fn peak_findings_distinguish_delivery_risk_and_waveform() {
        let scorer = QualityScorer::with_profile(ScoringProfile::Broadcast);
        let mut metrics = create_test_metrics();
        metrics.integrated_loudness_lufs = Some(-23.0);
        metrics.true_peak_dbtp = Some(-1.0);
        let at_limit = scorer.analyze_file(metrics.clone());
        assert_eq!(at_limit.status, QualityStatus::Good);
        assert!(at_limit.quality_score.unwrap() >= 90);

        metrics.true_peak_dbtp = Some(-0.9);
        let exceeded = scorer.analyze_file(metrics.clone());
        assert_eq!(exceeded.status, QualityStatus::PeakDeliveryExceeded);
        assert!(exceeded.peak_findings.peak_delivery_exceeded);
        assert!(!exceeded.peak_findings.true_peak_risk);
        assert!(!exceeded.peak_findings.waveform_clipping_evidence);

        metrics.true_peak_dbtp = Some(1.2);
        let risk = scorer.analyze_file(metrics.clone());
        assert_eq!(risk.status, QualityStatus::TruePeakRisk);
        assert!(!risk.peak_findings.waveform_clipping_evidence);

        metrics.spectrum = Some(super::super::metrics::SpectrumMetrics {
            relative_energy_above_16k_db: None,
            relative_energy_above_18k_db: None,
            relative_energy_above_20k_db: None,
            cutoff_risk_hz: None,
            analyzed_windows: 0,
            full_scale_plateau_runs: 1,
            ..Default::default()
        });
        let clipped = scorer.analyze_file(metrics);
        assert_eq!(clipped.status, QualityStatus::Clipped);
        assert!(clipped.peak_findings.waveform_clipping_evidence);
    }

    #[test]
    fn dynamics_are_continuous_at_every_profile_boundary() {
        for profile in [
            ScoringProfile::Pop,
            ScoringProfile::Broadcast,
            ScoringProfile::Archive,
        ] {
            let scorer = QualityScorer::with_profile(profile);
            let c = &scorer.config;
            let score = |lra| {
                scorer.calculate_dynamics_score(&FileMetrics {
                    lra: Some(lra),
                    ..FileMetrics::default()
                })
            };
            for boundary in [
                c.lra_poor_max,
                c.lra_low_max,
                c.lra_excellent_min,
                c.lra_excellent_max,
                c.lra_acceptable_max,
                c.lra_too_high,
            ] {
                for delta in [-0.1, -1e-6, 1e-6, 0.1] {
                    assert!(
                        (score(boundary + delta) - score(boundary)).abs() <= 16.01 * delta.abs(),
                        "{profile:?} {boundary} {delta}"
                    );
                }
            }
            assert_eq!(score(c.lra_acceptable_max), 13.0);
            assert_eq!(score(c.lra_too_high), 10.0);
            assert!(score(c.lra_acceptable_max + 0.1) > score(c.lra_too_high - 0.1));
        }
    }

    #[test]
    fn high_frequency_level_and_cutoff_do_not_change_score() {
        let scorer = QualityScorer::new();
        let mut metrics = create_test_metrics();
        metrics.rms_db_above_18k = Some(-84.0);
        let score = scorer.analyze_file(metrics.clone()).quality_score;
        metrics.rms_db_above_18k = Some(-86.0);
        metrics.spectrum = Some(super::super::metrics::SpectrumMetrics {
            relative_energy_above_16k_db: None,
            relative_energy_above_18k_db: None,
            relative_energy_above_20k_db: None,
            cutoff_risk_hz: Some(18_000),
            analyzed_windows: 10,
            full_scale_plateau_runs: 0,
            ..Default::default()
        });
        let analysis = scorer.analyze_file(metrics);
        assert_eq!(analysis.quality_score, score);
        assert_eq!(analysis.status, QualityStatus::Good);
        assert!(analysis.notes.contains("18000 Hz"));
    }

    #[test]
    fn test_determine_status_low_bitrate() {
        let scorer = QualityScorer::new();
        let mut metrics = create_test_metrics();
        metrics.file_path = "test.mp3".to_string();
        metrics.codec_name = Some("mp3".to_string());
        metrics.container_format = Some("mp3".to_string());
        metrics.bitrate_kbps = Some(128);
        metrics.integrated_loudness_lufs = Some(-9.5);
        metrics.true_peak_dbtp = Some(-2.0);
        let status = scorer.analyze_file(metrics.clone()).status;
        assert_eq!(status, QualityStatus::LowBitrate);
    }

    #[test]
    fn test_determine_status_incomplete() {
        let scorer = QualityScorer::new();
        let mut metrics = create_test_metrics();
        metrics.lra = None;
        metrics.integrated_loudness_lufs = None;
        let status = scorer.analyze_file(metrics.clone()).status;
        assert_eq!(status, QualityStatus::Incomplete);
    }

    #[test]
    fn test_calculate_quality_score() {
        let scorer = QualityScorer::new();
        let metrics = create_test_metrics();
        let score = scorer.analyze_file(metrics.clone()).quality_score;
        assert!((70..=99).contains(&score.unwrap()));
    }

    #[test]
    fn test_non_elite_high_scores_are_continuously_scaled() {
        let scorer = QualityScorer::new();
        let mut metrics = create_test_metrics();
        metrics.true_peak_dbtp = Some(0.3);
        let status = scorer.analyze_file(metrics.clone()).status;
        assert_eq!(status, QualityStatus::TruePeakRisk);

        let score = scorer.analyze_file(metrics.clone()).quality_score;
        // With continuous scaling, score depends on elite_readiness.
        // TruePeakRisk caps raw at 92, then scaling compresses from 82.
        assert!((80..=92).contains(&score.unwrap()));
    }

    #[test]
    fn test_elite_track_can_stay_in_90_plus() {
        let scorer = QualityScorer::new();
        let metrics = create_test_metrics();
        let status = scorer.analyze_file(metrics.clone()).status;
        assert_eq!(status, QualityStatus::Good);

        let score = scorer.analyze_file(metrics.clone()).quality_score;
        assert!(score.unwrap() >= 90);
    }

    #[test]
    fn test_analyze_file() {
        let scorer = QualityScorer::new();
        let metrics = create_test_metrics();
        let analysis = scorer.analyze_file(metrics);

        assert_eq!(analysis.metrics.file_path, "test.flac");
        assert!(analysis.quality_score.unwrap() > 0);
        assert_eq!(analysis.status, QualityStatus::Good);
        assert_eq!(analysis.profile, "pop");
        assert!(analysis.confidence > 0.8);
    }

    #[test]
    fn test_analyze_files_batch() {
        let scorer = QualityScorer::new();
        let metrics_list = vec![create_test_metrics(), create_test_metrics()];
        let analyses = scorer.analyze_files(metrics_list);

        assert_eq!(analyses.len(), 2);
        for analysis in &analyses {
            assert!(analysis.quality_score.unwrap() > 0);
        }
    }

    #[test]
    fn test_continuous_scaling_spread() {
        let scorer = QualityScorer::new();
        let mut low_ready = create_test_metrics();
        low_ready.true_peak_dbtp = Some(-0.05);
        low_ready.lra = Some(4.99);
        let low = scorer.analyze_file(low_ready);
        assert_eq!(low.status, QualityStatus::LowDynamic);
        assert!(low.quality_score.unwrap() < 90);
        let high = scorer.analyze_file(create_test_metrics());
        assert!(high.quality_score.unwrap() - low.quality_score.unwrap() >= 3);
    }
}
