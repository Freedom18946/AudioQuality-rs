mod analyzer;

use crate::analyzer::{
    cache::{self, AnalysisCache, FileFingerprint, ToolIdentity},
    ffmpeg,
    metrics::FileMetrics,
    report::ReportGenerator,
    safe_io,
    scoring::{QualityScorer, ScoringProfile},
};
use anyhow::{anyhow, Context, Result};
use chrono::Local;
use clap::Parser;
use indicatif::{ProgressBar, ProgressStyle};
use rayon::prelude::*;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Duration, Instant};
use walkdir::WalkDir;
use which::which;

const SUPPORTED_EXTENSIONS: [&str; 10] = [
    "wav", "mp3", "m4a", "flac", "aac", "ogg", "opus", "wma", "aiff", "alac",
];

#[derive(Parser, Debug, Clone)]
#[command(
    author,
    version,
    about = "一个基于 FFmpeg 的纯 Rust 音频质量分析工具",
    long_about = "递归扫描目录中的音频文件，提取技术指标并发布 CSV/JSON 报告。批次报告和增量缓存保存在目标目录的 .audio-quality 工作区中。"
)]
struct Cli {
    #[arg(value_name = "PATH", help = "要递归扫描和处理的音频文件夹路径")]
    path: Option<PathBuf>,

    #[arg(
        long,
        default_value_t = 90,
        help = "每个 FFmpeg/FFprobe 子进程超时（秒）"
    )]
    ffmpeg_timeout_seconds: u64,

    #[arg(
        long,
        help = "允许同时运行的 FFmpeg/FFprobe 子进程数（默认: CPU 核心数）"
    )]
    max_ffmpeg_processes: Option<usize>,

    #[arg(long, help = "放宽单文件报告输出路径检查（不推荐）")]
    unsafe_mode: bool,

    #[arg(long, value_name = "EXECUTABLE", help = "显式指定 FFmpeg 可执行文件")]
    ffmpeg: Option<PathBuf>,

    #[arg(long, value_name = "EXECUTABLE", help = "显式指定 FFprobe 可执行文件")]
    ffprobe: Option<PathBuf>,

    #[arg(long, help = "禁用增量缓存（默认开启）")]
    no_cache: bool,

    #[arg(long, help = "额外生成 JSONL 报告")]
    jsonl: bool,

    #[arg(long, help = "额外生成 SARIF 报告")]
    sarif: bool,

    #[arg(
        long,
        default_value = "pop",
        help = "评分档案: pop(默认, 适合A-pop/J-pop/K-pop), broadcast, archive"
    )]
    profile: String,
}

#[derive(Debug, Clone)]
struct AppConfig {
    command_timeout: Duration,
    max_ffmpeg_processes: usize,
    safe_mode: bool,
    cache_enabled: bool,
    emit_jsonl: bool,
    emit_sarif: bool,
    scoring_profile: ScoringProfile,
    ffmpeg: Option<PathBuf>,
    ffprobe: Option<PathBuf>,
}

#[derive(Debug)]
struct ProcessedRecord {
    metrics: FileMetrics,
    fingerprint: Option<FileFingerprint>,
}

fn show_menu() -> Result<()> {
    println!("\n--- 音频质量分析器交互模式 ---");
    println!("1. 分析音频文件");
    println!("2. 退出程序");
    print!("请选择一个操作 (1-2): ");
    io::stdout().flush()?;
    Ok(())
}

fn interactive_mode(config: &AppConfig) -> Result<()> {
    loop {
        show_menu()?;

        let mut choice = String::new();
        if io::stdin().read_line(&mut choice)? == 0 {
            break;
        }

        match choice.trim() {
            "1" => {
                println!("\n准备开始音频质量分析...");
                match get_path_from_user_interaction() {
                    Ok(Some(path)) => {
                        if let Err(e) = run_analysis(&path, config) {
                            eprintln!("\n分析过程中发生错误: {e}");
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        eprintln!("\n无法获取有效路径: {e}");
                    }
                }
            }
            "2" => {
                println!("\n感谢使用，再见。");
                break;
            }
            _ => eprintln!("\n无效选择，请输入 1 或 2"),
        }
    }
    Ok(())
}

fn get_path_from_user_interaction() -> Result<Option<PathBuf>> {
    println!("\n请输入音频文件夹路径（支持相对路径或绝对路径）");

    loop {
        print!("\n路径: ");
        io::stdout().flush()?;

        let mut input = String::new();
        if io::stdin().read_line(&mut input)? == 0 {
            return Ok(None);
        }
        let path_str = input.trim_end_matches(['\r', '\n']);

        if path_str.is_empty() {
            eprintln!("路径不能为空，请重试。");
            continue;
        }

        let path = PathBuf::from(path_str);
        if path.is_dir() {
            return path
                .canonicalize()
                .map(Some)
                .context("路径规范化失败，请检查权限");
        }

        if path.exists() {
            eprintln!("输入路径不是文件夹: {}", path.display());
        } else {
            eprintln!("路径不存在: {}", path.display());
        }
    }
}

fn find_ffmpeg_path(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return explicit_tool(path);
    }
    which("ffmpeg").context("未找到 ffmpeg。请安装 FFmpeg，或使用 --ffmpeg 指定路径。")
}

fn explicit_tool(path: &Path) -> Result<PathBuf> {
    let path = path
        .canonicalize()
        .with_context(|| format!("无法定位可执行文件: {:?}", path))?;
    which(&path).with_context(|| format!("文件不可执行: {:?}", path))
}

fn find_ffprobe_path(explicit: Option<&Path>, ffmpeg_path: &Path) -> Result<Option<PathBuf>> {
    if let Some(path) = explicit {
        return explicit_tool(path).map(Some);
    }

    let sibling_name = format!("ffprobe{}", std::env::consts::EXE_SUFFIX);
    Ok(which(ffmpeg_path.with_file_name(sibling_name))
        .ok()
        .or_else(|| which("ffprobe").ok()))
}

fn tool_checksum(path: &Path) -> Result<String> {
    let executable = path.canonicalize()?;
    let file = safe_io::open_regular(&executable, false)?;
    cache::sha256_file(&file).with_context(|| format!("无法获取工具标识: {:?}", executable))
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

fn run_analysis(base_folder_path: &Path, config: &AppConfig) -> Result<()> {
    println!("\n--- 开始执行分析流程 ---");
    println!("分析开始时间: {}", Local::now().format("%Y-%m-%d %H:%M:%S"));
    println!(
        "安全模式: {} | 缓存: {} | 命令超时: {}s | 最大并发进程: {} | 评分档案: {}",
        if config.safe_mode { "开启" } else { "关闭" },
        if config.cache_enabled {
            "开启"
        } else {
            "关闭"
        },
        config.command_timeout.as_secs(),
        config.max_ffmpeg_processes,
        config.scoring_profile.as_str()
    );

    println!("正在扫描文件夹: {:?}", base_folder_path);
    let workspace = safe_io::ScanWorkspace::open(base_folder_path)?;
    let reports_dir = base_folder_path.join(safe_io::WORKSPACE_NAME);

    let mut audio_files = Vec::new();
    let mut walk_failures = Vec::new();
    for entry in WalkDir::new(base_folder_path)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|entry| entry.path() != reports_dir)
    {
        match entry {
            Ok(entry) if entry.file_type().is_file() => {
                let path = entry.into_path();
                if path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| {
                        SUPPORTED_EXTENSIONS
                            .iter()
                            .any(|supported| ext.eq_ignore_ascii_case(supported))
                    })
                {
                    audio_files.push(path);
                }
            }
            Ok(_) => {}
            Err(error) => walk_failures.push(failed_metrics(
                error.path().unwrap_or(base_folder_path),
                "E_WALK",
                error.to_string(),
            )),
        }
    }

    let total_files = audio_files.len();
    let walk_failure_count = walk_failures.len();
    println!("扫描完成，找到 {total_files} 个音频文件。开始分析...");

    let cache_path = workspace.cache_path();
    let mut cache_data = if config.cache_enabled {
        AnalysisCache::load(&cache_path).unwrap_or_else(|error| {
            eprintln!("加载增量缓存失败，将重新提取: {error:#}");
            AnalysisCache::default()
        })
    } else {
        AnalysisCache::default()
    };

    let bar = ProgressBar::new(total_files as u64);
    let style = ProgressStyle::with_template(
        "{spinner:.green} [{elapsed_precise}] [{bar:40.cyan/blue}] {pos}/{len} ({percent}%) - {msg}",
    )
    .unwrap_or_else(|_| ProgressStyle::default_bar());
    bar.set_style(style.progress_chars("#>- "));

    let mut results = Vec::with_capacity(total_files + walk_failure_count);
    let mut cache_hits = 0;
    let mut succeeded = 0;
    let mut cache_changed = config.cache_enabled && cache_data.prune_deleted();
    if !audio_files.is_empty() {
        let ffmpeg_path = find_ffmpeg_path(config.ffmpeg.as_deref())?;
        let ffprobe_path = find_ffprobe_path(config.ffprobe.as_deref(), &ffmpeg_path)?;
        let tool_identity = if config.cache_enabled {
            Some(ToolIdentity {
                ffmpeg: tool_checksum(&ffmpeg_path)?,
                ffprobe: ffprobe_path.as_deref().map(tool_checksum).transpose()?,
            })
        } else {
            None
        };
        let processing_config = ffmpeg::ProcessingConfig {
            ffmpeg_path,
            ffprobe_path,
            command_timeout: config.command_timeout,
            process_limiter: ffmpeg::ProcessLimiter::new(config.max_ffmpeg_processes),
        };
        let input_directory = safe_io::InputDirectory::open(base_folder_path)?;
        let processed_records: Vec<_> = audio_files
            .into_par_iter()
            .map(|path| {
                let filename = path.file_name().unwrap_or_default().to_string_lossy();
                bar.set_message(sanitize_for_terminal(&filename));

                let record = process_one_file(
                    &input_directory,
                    &path,
                    &processing_config,
                    &cache_data,
                    tool_identity.as_ref(),
                )
                .unwrap_or_else(|error| {
                    let detail = format!("{error:#}");
                    let code = if detail.contains("[E_FILE_CHANGED]") {
                        "E_FILE_CHANGED"
                    } else {
                        "E_READ_FILE"
                    };
                    ProcessedRecord {
                        metrics: failed_metrics(&path, code, detail),
                        fingerprint: None,
                    }
                });
                bar.inc(1);
                (path, record)
            })
            .collect();

        for (path, record) in processed_records {
            cache_hits += usize::from(record.metrics.cache_hit);
            succeeded += usize::from(record.metrics.extraction_complete());
            if let Some((fingerprint, tools)) = record.fingerprint.zip(tool_identity.as_ref()) {
                cache_changed |= cache_data.upsert(&path, fingerprint, tools, &record.metrics);
            }
            results.push(record.metrics);
        }
    }
    bar.finish_with_message("数据提取完成。");
    results.extend(walk_failures);
    let failed = total_files - succeeded;
    println!("缓存命中: {cache_hits}/{total_files}");
    println!(
        "发现: {total_files} | 成功: {succeeded} | 失败: {failed} | 遍历失败: {walk_failure_count}"
    );

    let cache_save = if cache_changed {
        cache_data
            .save(&cache_path, config.safe_mode)
            .with_context(|| format!("保存缓存失败: {}", cache_path.display()))
    } else {
        Ok(())
    };
    drop(cache_data);

    let report = workspace.begin_report()?;
    let report_path = report.path();
    safe_io::atomic_json(
        &report_path.join("analysis_data.json"),
        config.safe_mode,
        &results,
    )?;

    println!("正在进行质量评分分析...");
    let scorer = QualityScorer::with_profile(config.scoring_profile);
    let quality_analyses = scorer.analyze_files(results);
    let report_generator = ReportGenerator::new(config.safe_mode);

    let csv_output_path = report_path.join("audio_quality_report.csv");
    report_generator.generate_csv_report(&quality_analyses, &csv_output_path)?;
    report_generator.display_summary(&quality_analyses);

    if config.emit_jsonl {
        let jsonl_path = report_path.join("audio_quality_report.jsonl");
        report_generator.generate_jsonl_report(&quality_analyses, &jsonl_path)?;
    }

    if config.emit_sarif {
        let sarif_path = report_path.join("audio_quality_report.sarif.json");
        report_generator.generate_sarif_report(&quality_analyses, &sarif_path)?;
    }

    let published = workspace.publish(report, |directory| {
        serde_json::json!({
            "directory": directory,
            "profile": config.scoring_profile.as_str(),
            "discovered": total_files,
            "succeeded": succeeded,
            "failed": failed,
            "walkFailures": walk_failure_count,
            "jsonl": config.emit_jsonl,
            "sarif": config.emit_sarif,
        })
    })?;
    println!("报告已发布到: {:?}", published);
    println!(
        "\n分析结束时间: {}",
        Local::now().format("%Y-%m-%d %H:%M:%S")
    );
    cache_save?;
    if failed > 0 || walk_failure_count > 0 {
        return Err(anyhow!(
            "扫描有失败记录。音频分析失败 {failed} 个，遍历失败 {walk_failure_count} 处。"
        ));
    }
    println!("--- 分析流程完成 ---");
    Ok(())
}

fn failed_metrics(path: &Path, code: &str, detail: String) -> FileMetrics {
    FileMetrics {
        file_path: path.to_string_lossy().into_owned(),
        file_uri: Some(safe_io::file_uri(path)),
        extraction_version: crate::analyzer::metrics::EXTRACTION_VERSION,
        error_codes: vec![code.to_owned()],
        scan_error: Some(detail),
        ..FileMetrics::default()
    }
}

fn process_one_file(
    input_directory: &safe_io::InputDirectory,
    path: &Path,
    processing_config: &ffmpeg::ProcessingConfig,
    cache: &AnalysisCache,
    tools: Option<&ToolIdentity>,
) -> Result<ProcessedRecord> {
    let start = Instant::now();
    let file = input_directory
        .open_file(path)
        .with_context(|| format!("无法打开音频: {:?}", path))?;
    let metadata = file.metadata()?;
    let fingerprint = tools
        .map(|_| cache::fingerprint_file(&file, path, &metadata))
        .transpose()?;
    let mut metrics = fingerprint
        .as_ref()
        .zip(tools)
        .and_then(|(fingerprint, tools)| cache.lookup(path, fingerprint, tools))
        .unwrap_or_default();
    metrics.file_path = path.to_string_lossy().into_owned();
    metrics.file_uri = Some(safe_io::file_uri(path));
    metrics.file_size_bytes = metadata.len();
    metrics.content_sha256 = fingerprint
        .as_ref()
        .map(|fingerprint| fingerprint.content_sha256.clone());
    if !metrics.cache_hit {
        ffmpeg::process_file(&file, processing_config, &mut metrics);
    }
    cache::ensure_unchanged(path, &metadata)?;
    metrics.processing_time_ms = start.elapsed().as_millis() as u64;

    Ok(ProcessedRecord {
        metrics,
        fingerprint,
    })
}

fn build_app_config(cli: &Cli) -> Result<AppConfig> {
    let default_parallel = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let scoring_profile =
        ScoringProfile::from_str(&cli.profile).map_err(|e| anyhow!("profile 参数错误: {e}"))?;

    Ok(AppConfig {
        command_timeout: Duration::from_secs(cli.ffmpeg_timeout_seconds.max(1)),
        max_ffmpeg_processes: cli.max_ffmpeg_processes.unwrap_or(default_parallel).max(1),
        safe_mode: !cli.unsafe_mode,
        cache_enabled: !cli.no_cache,
        emit_jsonl: cli.jsonl,
        emit_sarif: cli.sarif,
        scoring_profile,
        ffmpeg: cli.ffmpeg.clone(),
        ffprobe: cli.ffprobe.clone(),
    })
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let config = build_app_config(&cli)?;

    println!("欢迎使用音频质量分析器 (Rust 版)");

    match cli.path {
        Some(path) => {
            if path.is_dir() {
                let absolute_path = path.canonicalize()?;
                run_analysis(&absolute_path, &config)
            } else {
                Err(anyhow!(
                    "命令行提供的路径不是有效文件夹: {}",
                    path.display()
                ))
            }
        }
        None => interactive_mode(&config),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_supported_extensions_are_lowercase() {
        for &ext in &SUPPORTED_EXTENSIONS {
            assert_eq!(ext, ext.to_lowercase());
        }
    }

    #[test]
    fn test_build_app_config_defaults() {
        let cli = Cli::parse_from(["AudioQuality-rs"]);
        let config = build_app_config(&cli).expect("build config");
        assert!(config.safe_mode);
        assert!(config.cache_enabled);
        assert!(config.command_timeout.as_secs() >= 1);
        assert_eq!(config.scoring_profile, ScoringProfile::Pop);
    }
}
