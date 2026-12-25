use anyhow::{Context, Result};
use csv::WriterBuilder;
use serde::{ser::SerializeSeq, Serialize};
use serde_json::json;
use std::io::Write;
use std::path::Path;

use super::safe_io;
use super::scoring::{QualityAnalysis, QualityStatus};

const CSV_HEADERS: &[&str] = &[
    "质量分",
    "状态",
    "评分档案",
    "置信度",
    "文件路径",
    "备注",
    "响度范围(LRA)",
    "峰值电平(dB)",
    "整体RMS(dB)",
    "16kHz以上RMS(dB)",
    "18kHz以上RMS(dB)",
    "20kHz以上RMS(dB)",
    "综合响度(LUFS)",
    "真峰值(dBTP)",
    "采样率(Hz)",
    "码率(kbps)",
    "声道数",
    "编码器",
    "容器格式",
    "时长(秒)",
    "缓存命中",
    "超交付真峰值阈值",
    "真峰值风险",
    "满幅平顶次数",
    "频谱断崖风险(Hz)",
    "16kHz以上相对能量(dB)",
    "18kHz以上相对能量(dB)",
    "20kHz以上相对能量(dB)",
    "错误码",
    "扫描错误",
    "文件大小(字节)",
    "处理时间(毫秒)",
];

pub struct ReportGenerator {
    safe_mode: bool,
}

impl ReportGenerator {
    pub fn new(safe_mode: bool) -> Self {
        Self { safe_mode }
    }

    pub fn generate_csv_report<P: AsRef<Path>>(
        &self,
        analyses: &[QualityAnalysis],
        output_path: P,
    ) -> Result<()> {
        let sorted = sorted_analyses(analyses);
        safe_io::atomic_write(output_path.as_ref(), self.safe_mode, |output| {
            let mut writer = WriterBuilder::new().has_headers(false).from_writer(output);
            writer
                .write_record(CSV_HEADERS)
                .context("写入 CSV 表头失败")?;
            for analysis in sorted {
                writer
                    .serialize(CsvRecord::from_analysis(analysis))
                    .context("写入CSV记录失败")?;
            }
            writer.flush().context("刷新CSV缓冲失败")
        })?;
        Ok(())
    }

    pub fn generate_jsonl_report<P: AsRef<Path>>(
        &self,
        analyses: &[QualityAnalysis],
        output_path: P,
    ) -> Result<()> {
        safe_io::atomic_write(output_path.as_ref(), self.safe_mode, |writer| {
            for analysis in analyses {
                serde_json::to_writer(&mut *writer, analysis).context("序列化JSONL记录失败")?;
                writer.write_all(b"\n")?;
            }
            Ok(())
        })?;
        Ok(())
    }

    pub fn generate_sarif_report<P: AsRef<Path>>(
        &self,
        analyses: &[QualityAnalysis],
        output_path: P,
    ) -> Result<()> {
        #[derive(Serialize)]
        struct Log<'a> {
            #[serde(rename = "$schema")]
            schema: &'static str,
            version: &'static str,
            runs: [Run<'a>; 1],
        }

        #[derive(Serialize)]
        struct Run<'a> {
            tool: serde_json::Value,
            results: SarifResults<'a>,
        }

        let log = Log {
            schema: "https://json.schemastore.org/sarif-2.1.0.json",
            version: "2.1.0",
            runs: [Run {
                tool: json!({ "driver": {
                    "name": "AudioQuality-rs",
                    "informationUri": "https://github.com/Freedom18946/AudioQuality-rs",
                }}),
                results: SarifResults(analyses),
            }],
        };
        safe_io::atomic_json(output_path.as_ref(), self.safe_mode, &log)
    }

    pub fn display_summary(&self, analyses: &[QualityAnalysis]) {
        if analyses.is_empty() {
            println!("没有可显示的分析结果。");
            return;
        }

        println!("\n--- 📊 质量分析摘要 ---");
        self.display_status_distribution(analyses);
        self.display_top_rankings(analyses, 10);
        self.display_statistics(analyses);
    }

    fn display_status_distribution(&self, analyses: &[QualityAnalysis]) {
        use std::collections::BTreeMap;

        let mut status_counts: BTreeMap<String, usize> = BTreeMap::new();
        for analysis in analyses {
            let status_str = analysis.status.to_string();
            *status_counts.entry(status_str).or_insert(0) += 1;
        }

        println!("\n📈 质量状态分布:");
        for (status, count) in &status_counts {
            let percentage = (*count as f64 / analyses.len() as f64) * 100.0;
            println!(" - {status}: {count} 个文件 ({percentage:.1}%)");
        }
    }

    fn display_top_rankings(&self, analyses: &[QualityAnalysis], top_n: usize) {
        let ranked: Vec<_> = sorted_analyses(analyses)
            .into_iter()
            .filter_map(|analysis| analysis.quality_score.map(|score| (analysis, score)))
            .take(top_n)
            .collect();
        let display_count = ranked.len();
        if display_count == 0 {
            return;
        }
        println!("\n🏆 质量排名前 {display_count} 的文件:");

        for (i, (analysis, score)) in ranked.into_iter().enumerate() {
            let filename = Path::new(&analysis.metrics.file_path)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("Unknown");
            let filename = sanitize_for_terminal(filename);

            println!(
                " {}. [分数: {}] [状态: {}] {}",
                i + 1,
                score,
                analysis.status,
                filename
            );
        }
    }

    fn display_statistics(&self, analyses: &[QualityAnalysis]) {
        let (count, total, minimum, maximum) =
            analyses.iter().filter_map(|a| a.quality_score).fold(
                (0_u64, 0_u64, i32::MAX, i32::MIN),
                |(count, total, min, max), score| {
                    (
                        count + 1,
                        total + score as u64,
                        min.min(score),
                        max.max(score),
                    )
                },
            );
        if count != 0 {
            println!("\n📊 评分统计（有效评分 {count} / {}）", analyses.len());
            println!(" - 平均分数: {:.1}", total as f64 / count as f64);
            println!(" - 最高分数: {maximum}");
            println!(" - 最低分数: {minimum}");
        }
    }
}

impl Default for ReportGenerator {
    fn default() -> Self {
        Self::new(true)
    }
}

#[derive(Debug, Serialize)]
struct CsvRecord {
    quality_score: Option<i32>,
    status: String,
    profile: String,
    confidence: f64,
    file_path: String,
    notes: String,
    lra: Option<f64>,
    peak_amplitude_db: Option<f64>,
    overall_rms_db: Option<f64>,
    rms_db_above_16k: Option<f64>,
    rms_db_above_18k: Option<f64>,
    rms_db_above_20k: Option<f64>,
    integrated_loudness_lufs: Option<f64>,
    true_peak_dbtp: Option<f64>,
    sample_rate_hz: Option<u32>,
    bitrate_kbps: Option<u32>,
    channels: Option<u32>,
    codec_name: Option<String>,
    container_format: Option<String>,
    duration_seconds: Option<f64>,
    cache_hit: bool,
    peak_delivery_exceeded: bool,
    true_peak_risk: bool,
    full_scale_plateau_runs: Option<u64>,
    cutoff_risk_hz: Option<u32>,
    relative_energy_above_16k_db: Option<f64>,
    relative_energy_above_18k_db: Option<f64>,
    relative_energy_above_20k_db: Option<f64>,
    error_codes: String,
    scan_error: Option<String>,
    file_size_bytes: u64,
    processing_time_ms: u64,
}

impl CsvRecord {
    fn from_analysis(analysis: &QualityAnalysis) -> Self {
        let spectrum = analysis.metrics.spectrum.as_ref();
        Self {
            quality_score: analysis.quality_score,
            status: analysis.status.to_string(),
            profile: analysis.profile.clone(),
            confidence: analysis.confidence,
            file_path: analysis.metrics.file_path.clone(),
            notes: analysis.notes.clone(),
            lra: analysis.metrics.lra,
            peak_amplitude_db: analysis.metrics.peak_amplitude_db,
            overall_rms_db: analysis.metrics.overall_rms_db,
            rms_db_above_16k: analysis.metrics.rms_db_above_16k,
            rms_db_above_18k: analysis.metrics.rms_db_above_18k,
            rms_db_above_20k: analysis.metrics.rms_db_above_20k,
            integrated_loudness_lufs: analysis.metrics.integrated_loudness_lufs,
            true_peak_dbtp: analysis.metrics.true_peak_dbtp,
            sample_rate_hz: analysis.metrics.sample_rate_hz,
            bitrate_kbps: analysis.metrics.bitrate_kbps,
            channels: analysis.metrics.channels,
            codec_name: analysis.metrics.codec_name.clone(),
            container_format: analysis.metrics.container_format.clone(),
            duration_seconds: analysis.metrics.duration_seconds,
            cache_hit: analysis.metrics.cache_hit,
            peak_delivery_exceeded: analysis.peak_findings.peak_delivery_exceeded,
            true_peak_risk: analysis.peak_findings.true_peak_risk,
            full_scale_plateau_runs: spectrum.map(|s| s.full_scale_plateau_runs),
            cutoff_risk_hz: spectrum.and_then(|s| s.cutoff_risk_hz),
            relative_energy_above_16k_db: spectrum.and_then(|s| s.relative_energy_above_16k_db),
            relative_energy_above_18k_db: spectrum.and_then(|s| s.relative_energy_above_18k_db),
            relative_energy_above_20k_db: spectrum.and_then(|s| s.relative_energy_above_20k_db),
            error_codes: analysis.metrics.error_codes.join("|"),
            scan_error: analysis.metrics.scan_error.clone(),
            file_size_bytes: analysis.metrics.file_size_bytes,
            processing_time_ms: analysis.metrics.processing_time_ms,
        }
    }
}

fn sorted_analyses(analyses: &[QualityAnalysis]) -> Vec<&QualityAnalysis> {
    let mut sorted: Vec<_> = analyses.iter().collect();
    sorted.sort_by_key(|analysis| {
        (
            std::cmp::Reverse(analysis.quality_score),
            &analysis.metrics.file_path,
        )
    });
    sorted
}

struct SarifResults<'a>(&'a [QualityAnalysis]);

impl Serialize for SarifResults<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut results = serializer.serialize_seq(Some(self.0.len()))?;
        for analysis in self.0 {
            let (rule, kind, level) = match analysis.status {
                QualityStatus::Good => ("quality", "pass", "none"),
                QualityStatus::Incomplete => ("extraction", "fail", "error"),
                QualityStatus::InsufficientAudio => ("loudness-coverage", "notApplicable", "none"),
                QualityStatus::Clipped => ("waveform-clipping", "fail", "warning"),
                QualityStatus::PeakDeliveryExceeded => ("peak-delivery", "fail", "warning"),
                QualityStatus::TruePeakRisk => ("true-peak", "fail", "warning"),
                QualityStatus::LoudnessOffTarget => ("loudness-target", "fail", "warning"),
                QualityStatus::SeverelyCompressed | QualityStatus::LowDynamic => {
                    ("loudness-range", "review", "none")
                }
                QualityStatus::LowBitrate => ("bitrate", "review", "none"),
                QualityStatus::LowSampleRate => ("sample-rate", "review", "none"),
                QualityStatus::Mono => ("channel-count", "review", "none"),
            };
            let mut value = json!({
                "ruleId": format!("audioquality/{rule}"),
                "kind": kind,
                "level": level,
                "message": { "text": format!("{} | {}", analysis.status, analysis.notes) },
                "properties": {
                    "qualityScore": analysis.quality_score,
                    "errorCodes": analysis.metrics.error_codes,
                    "stageFailures": analysis.metrics.stage_failures,
                    "scanError": analysis.metrics.scan_error,
                    "peakDeliveryExceeded": analysis.peak_findings.peak_delivery_exceeded,
                    "truePeakRisk": analysis.peak_findings.true_peak_risk,
                    "waveformClippingEvidence": analysis.peak_findings.waveform_clipping_evidence,
                },
            });
            if let Some(uri) = &analysis.metrics.file_uri {
                value["locations"] =
                    json!([{ "physicalLocation": { "artifactLocation": { "uri": uri } } }]);
            }
            results.serialize_element(&value)?;
        }
        results.end()
    }
}

fn sanitize_for_terminal(input: &str) -> String {
    input
        .chars()
        .filter(|ch| {
            let c = *ch as u32;
            c == 0x09 || c == 0x20 || (0x21..=0x7e).contains(&c) || c >= 0xa0
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyzer::metrics::FileMetrics;
    use crate::analyzer::scoring::{PeakFindings, QualityStatus};
    use tempfile::NamedTempFile;

    fn create_test_analysis() -> QualityAnalysis {
        let metrics = FileMetrics {
            file_path: "test.flac".to_string(),
            file_size_bytes: 1_000_000,
            lra: Some(8.5),
            peak_amplitude_db: Some(-3.0),
            overall_rms_db: Some(-18.0),
            rms_db_above_16k: Some(-60.0),
            rms_db_above_18k: Some(-75.0),
            rms_db_above_20k: Some(-85.0),
            integrated_loudness_lufs: Some(-14.2),
            true_peak_dbtp: Some(-1.2),
            processing_time_ms: 1000,
            sample_rate_hz: Some(44_100),
            bitrate_kbps: Some(320),
            channels: Some(2),
            codec_name: Some("flac".to_string()),
            container_format: Some("flac".to_string()),
            duration_seconds: Some(123.0),
            cache_hit: false,
            content_sha256: Some("abc".to_string()),
            ..FileMetrics::default()
        };

        QualityAnalysis {
            quality_score: Some(85),
            status: QualityStatus::Good,
            notes: "未发现明显的硬性技术问题。".to_string(),
            profile: "pop".to_string(),
            confidence: 1.0,
            peak_findings: PeakFindings::default(),
            metrics,
        }
    }

    #[test]
    fn test_report_generator_creation() {
        let generator = ReportGenerator::new(true);
        assert_eq!(
            std::mem::size_of_val(&generator),
            std::mem::size_of::<ReportGenerator>()
        );
    }

    #[test]
    fn test_csv_record_from_analysis() {
        let analysis = create_test_analysis();
        let csv_record = CsvRecord::from_analysis(&analysis);

        assert_eq!(csv_record.quality_score, Some(85));
        assert_eq!(csv_record.status, "质量良好");
        assert_eq!(csv_record.file_path, "test.flac");
        assert_eq!(csv_record.lra, Some(8.5));
        assert_eq!(csv_record.peak_amplitude_db, Some(-3.0));
        assert_eq!(csv_record.sample_rate_hz, Some(44_100));
    }

    #[test]
    fn test_generate_csv_report() {
        let generator = ReportGenerator::new(true);
        let analyses = vec![create_test_analysis()];

        let temp_file = NamedTempFile::new().expect("failed to create temp file");
        let result = generator.generate_csv_report(&analyses, temp_file.path());

        assert!(result.is_ok());

        let content =
            std::fs::read_to_string(temp_file.path()).expect("failed to read generated csv");
        assert!(content.contains("质量分"));
        assert!(content.contains("状态"));
        assert!(content.contains("test.flac"));
        assert!(content.contains("采样率(Hz)"));
    }

    #[test]
    fn test_generate_jsonl_report() {
        let generator = ReportGenerator::new(true);
        let analyses = vec![create_test_analysis()];
        let temp_file = NamedTempFile::new().expect("failed to create temp file");

        let result = generator.generate_jsonl_report(&analyses, temp_file.path());
        assert!(result.is_ok());

        let content =
            std::fs::read_to_string(temp_file.path()).expect("failed to read generated jsonl");
        assert!(content.contains("\"质量分\":85"));
        assert_eq!(content.matches("\"filePath\"").count(), 1);
        let parsed: QualityAnalysis = serde_json::from_str(content.trim_end()).unwrap();
        assert_eq!(parsed.metrics.file_path, "test.flac");
    }

    #[test]
    fn test_generate_sarif_report() {
        let generator = ReportGenerator::new(true);
        let analyses = vec![create_test_analysis()];
        let temp_file = NamedTempFile::new().expect("failed to create temp file");

        let result = generator.generate_sarif_report(&analyses, temp_file.path());
        assert!(result.is_ok());

        let content =
            std::fs::read_to_string(temp_file.path()).expect("failed to read generated sarif");
        assert!(content.contains("\"version\": \"2.1.0\""));
        assert!(content.contains("AudioQuality-rs"));
    }

    #[test]
    fn test_display_summary() {
        let generator = ReportGenerator::new(true);
        let analyses = vec![create_test_analysis()];
        generator.display_summary(&analyses);
    }

    #[test]
    fn test_display_summary_empty() {
        let generator = ReportGenerator::new(true);
        let analyses = vec![];
        generator.display_summary(&analyses);
    }
}
