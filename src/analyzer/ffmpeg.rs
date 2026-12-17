use anyhow::{anyhow, Context, Result};
use lazy_static::lazy_static;
use regex::Regex;
use serde_json::Value;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{ChildStdout, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::metrics::{FileMetrics, StageStatus, EXTRACTION_VERSION};
use super::spectrum;

#[derive(Debug, Clone)]
pub struct ProcessingConfig {
    pub ffmpeg_path: PathBuf,
    pub ffprobe_path: Option<PathBuf>,
    pub command_timeout: Duration,
    pub process_limiter: ProcessLimiter,
}

#[derive(Debug, Clone)]
pub struct ProcessLimiter {
    max_parallel: usize,
    state: Arc<(Mutex<usize>, Condvar)>,
}

impl ProcessLimiter {
    pub fn new(max_parallel: usize) -> Self {
        Self {
            max_parallel: max_parallel.max(1),
            state: Arc::new((Mutex::new(0), Condvar::new())),
        }
    }

    fn acquire(&self) -> ProcessPermit {
        let (lock, cv) = &*self.state;
        let mut running = lock.lock().expect("process limiter mutex poisoned");
        while *running >= self.max_parallel {
            running = cv
                .wait(running)
                .expect("process limiter condvar wait failed");
        }
        *running += 1;
        ProcessPermit {
            state: Arc::clone(&self.state),
        }
    }
}

#[derive(Debug)]
struct ProcessPermit {
    state: Arc<(Mutex<usize>, Condvar)>,
}

impl Drop for ProcessPermit {
    fn drop(&mut self) {
        let (lock, cv) = &*self.state;
        if let Ok(mut running) = lock.lock() {
            *running = running.saturating_sub(1);
            cv.notify_one();
        }
    }
}

const STDERR_LIMIT: usize = 64 * 1024;
const PROBE_LIMIT: u64 = 1024 * 1024;
const SILENCE_DB: f64 = -200.0;

struct CommandOutput<T> {
    stdout: io::Result<T>,
    stderr: String,
}

lazy_static! {
    static ref EBUR128_LRA: Regex = Regex::new(r"(?m)^\s*LRA:\s*([\d.+-]+)\s*LU\s*$").unwrap();
    static ref EBUR128_I: Regex = Regex::new(r"(?m)^\s*I:\s*([\d.+-]+)\s*LUFS\s*$").unwrap();
    static ref EBUR128_TP: Regex =
        Regex::new(r"(?m)^\s*Peak:\s*([\d.+-]+|-inf)\s*dBFS\s*$").unwrap();
    static ref ERROR_CODE: Regex = Regex::new(r"\[(E_[A-Z0-9_]+)\]").unwrap();
}

fn read_stderr(mut reader: impl Read) -> io::Result<String> {
    let mut tail = Vec::new();
    let mut chunk = [0; 8192];
    loop {
        let n = reader.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        let excess = (tail.len() + n).saturating_sub(STDERR_LIMIT);
        tail.drain(..excess);
        tail.extend_from_slice(&chunk[..n]);
    }
    Ok(String::from_utf8_lossy(&tail).into_owned())
}

fn run_command<T: Send + 'static>(
    mut command: Command,
    config: &ProcessingConfig,
    read_stdout: impl FnOnce(ChildStdout) -> io::Result<T> + Send + 'static,
) -> Result<CommandOutput<T>> {
    let _permit = config.process_limiter.acquire();
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = command.spawn().context("[E_EXEC_SPAWN] 启动外部命令失败")?;
    let stdout = child.stdout.take().expect("stdout configured as pipe");
    let stderr = child.stderr.take().expect("stderr configured as pipe");
    let stdout_thread = thread::spawn(move || read_stdout(stdout));
    let stderr_thread = thread::spawn(move || read_stderr(stderr));

    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if start.elapsed() < config.command_timeout => {
                thread::sleep(Duration::from_millis(5));
            }
            result => {
                let _ = child.kill();
                let _ = child.wait();
                break match result {
                    Err(err) => Err(err).context("[E_EXEC_WAIT] 等待子进程失败"),
                    _ => Err(anyhow!(
                        "[E_TIMEOUT] 外部命令执行超时 (>{}s)",
                        config.command_timeout.as_secs()
                    )),
                };
            }
        }
    };

    let stdout = stdout_thread
        .join()
        .map_err(|_| anyhow!("[E_EXEC_STDOUT] 读取 stdout 线程崩溃"))?;
    let stderr = stderr_thread
        .join()
        .map_err(|_| anyhow!("[E_EXEC_STDERR] 读取 stderr 线程崩溃"))?
        .context("[E_EXEC_STDERR] 读取 stderr 失败")?;

    let status = status?;
    if !status.success() {
        let preview: String = stderr
            .chars()
            .rev()
            .take(500)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        return Err(anyhow!(
            "[E_EXEC_FAILED] 命令执行失败 ({status}): {preview}"
        ));
    }

    Ok(CommandOutput { stdout, stderr })
}

fn parse_db(text: &str) -> Option<f64> {
    match text.trim() {
        "-inf" => Some(SILENCE_DB),
        value => value.parse::<f64>().ok().filter(|value| value.is_finite()),
    }
}

fn summary_value(stderr: &str, regex: &Regex) -> Option<f64> {
    parse_db(regex.captures_iter(stderr).last()?.get(1)?.as_str())
}

fn astats_value<'a>(stderr: &'a str, filter: &str, label: &str) -> Option<&'a str> {
    stderr.lines().rev().find_map(|line| {
        let detail = line.strip_prefix(filter)?.strip_prefix(" @ ")?;
        detail.split_once("] ")?.1.strip_prefix(label)
    })
}

fn run_probe(path: &Path, config: &ProcessingConfig, metrics: &mut FileMetrics) -> Result<()> {
    let ffprobe = config
        .ffprobe_path
        .as_ref()
        .ok_or_else(|| anyhow!("[E_FFPROBE_UNAVAILABLE] 未找到 ffprobe"))?;
    let mut command = Command::new(ffprobe);
    command
        .args(["-v", "error", "-show_entries"])
        .arg("stream=codec_type,codec_name,sample_rate,channels,bit_rate,duration,bits_per_sample,bits_per_raw_sample:stream_tags=DURATION:format=format_name,bit_rate,duration")
        .args(["-of", "json"])
        .arg(path);

    let output = run_command(command, config, |stdout| {
        let mut bytes = Vec::new();
        stdout.take(PROBE_LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > PROBE_LIMIT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ffprobe 输出过长",
            ));
        }
        Ok(bytes)
    })?;
    let bytes = output
        .stdout
        .context("[E_FFPROBE_READ] 读取 ffprobe 输出失败")?;
    let value: Value =
        serde_json::from_slice(&bytes).context("[E_PARSE_FFPROBE] ffprobe JSON 解析失败")?;
    let streams = value["streams"]
        .as_array()
        .ok_or_else(|| anyhow!("[E_PARSE_FFPROBE] ffprobe 输出缺少音轨列表"))?;
    let stream = streams
        .iter()
        .find(|stream| stream["codec_type"].as_str() == Some("audio"))
        .ok_or_else(|| anyhow!("[E_NO_AUDIO_STREAM] 文件没有音轨"))?;
    let format = &value["format"];
    let sample_rate = parse_u32(&stream["sample_rate"])
        .filter(|rate| *rate > 0)
        .ok_or_else(|| anyhow!("[E_PARSE_FFPROBE] 首轨缺少有效采样率"))?;
    let channels = parse_u32(&stream["channels"])
        .filter(|channels| *channels > 0)
        .ok_or_else(|| anyhow!("[E_PARSE_FFPROBE] 首轨缺少有效声道数"))?;
    let codec = stream["codec_name"]
        .as_str()
        .filter(|codec| !codec.is_empty() && *codec != "unknown")
        .ok_or_else(|| anyhow!("[E_PARSE_FFPROBE] 首轨缺少编码名称"))?;
    let bits = parse_u32(&stream["bits_per_raw_sample"])
        .filter(|bits| *bits > 0)
        .or_else(|| parse_u32(&stream["bits_per_sample"]));
    let integer_pcm = codec.starts_with("pcm_s") || codec.starts_with("pcm_u");
    let lossless_integer = matches!(codec, "flac" | "alac" | "ape" | "wavpack");
    let rail = bits
        .filter(|bits| (2..=32).contains(bits) && (integer_pcm || lossless_integer))
        .map_or(1.0, |bits| 1.0 - 2.0_f32.powi(1 - bits as i32));

    metrics.sample_rate_hz = Some(sample_rate);
    metrics.channels = Some(channels);
    metrics.codec_name = Some(codec.to_owned());
    metrics.positive_full_scale = Some(rail);
    metrics.container_format = format["format_name"].as_str().map(str::to_owned);
    metrics.bitrate_kbps = parse_u32(&stream["bit_rate"])
        .or_else(|| {
            (streams.len() == 1)
                .then(|| parse_u32(&format["bit_rate"]))
                .flatten()
        })
        .map(|bps| (bps as f64 / 1000.0).round() as u32);
    metrics.duration_seconds = parse_duration(&stream["duration"])
        .or_else(|| {
            let mut parts = stream["tags"]["DURATION"].as_str()?.split(':');
            let hours = parts.next()?.parse::<u32>().ok()?;
            let minutes = parts.next()?.parse::<u32>().ok()?;
            let seconds = parse_duration(&Value::String(parts.next()?.to_owned()))?;
            Some(f64::from(hours) * 3600.0 + f64::from(minutes) * 60.0 + seconds)
        })
        .or_else(|| {
            (streams.len() == 1)
                .then(|| parse_duration(&format["duration"]))
                .flatten()
        });
    Ok(())
}

fn parse_u32(value: &Value) -> Option<u32> {
    value
        .as_u64()
        .and_then(|value| u32::try_from(value).ok())
        .or_else(|| value.as_str()?.parse::<u32>().ok())
}

fn parse_duration(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value >= 0.0)
}

fn record_stage<T>(
    result: Result<T>,
    stage: &mut StageStatus,
    errors: &mut Vec<String>,
    fallback: &str,
) -> Option<T> {
    match result {
        Ok(value) => {
            *stage = StageStatus::Complete;
            Some(value)
        }
        Err(error) => {
            *stage = StageStatus::Failed;
            errors.push(error_code(&error, fallback));
            None
        }
    }
}

fn error_code(error: &anyhow::Error, fallback: &str) -> String {
    ERROR_CODE
        .captures(&error.to_string())
        .and_then(|captures| captures.get(1))
        .map_or_else(|| fallback.to_owned(), |code| code.as_str().to_owned())
}

pub fn process_file(path: &Path, config: &ProcessingConfig, metrics: &mut FileMetrics) {
    let start = Instant::now();
    metrics.extraction_version = EXTRACTION_VERSION;
    metrics.error_codes.clear();
    if metrics.extraction_stages.probe.needs_run() {
        let result = run_probe(path, config, metrics);
        record_stage(
            result,
            &mut metrics.extraction_stages.probe,
            &mut metrics.error_codes,
            "E_FFPROBE",
        );
    }
    run_filters(path, config, metrics);
    metrics.error_codes.sort_unstable();
    metrics.error_codes.dedup();
    metrics.processing_time_ms = start.elapsed().as_millis() as u64;
}

fn run_filters(path: &Path, config: &ProcessingConfig, metrics: &mut FileMetrics) {
    let stages = &mut metrics.extraction_stages;
    let errors = &mut metrics.error_codes;
    let mut branches = Vec::new();
    if stages.loudness.needs_run() {
        branches.push("ebur128=peak=true:framelog=verbose".to_owned());
    }
    if stages.sample_stats.needs_run() {
        branches.push("astats@overall=measure_perchannel=none:measure_overall=Peak_level+RMS_level+Number_of_samples".to_owned());
    }

    let mut highpasses = [
        (16, &mut stages.highpass_16k, &mut metrics.rms_db_above_16k),
        (18, &mut stages.highpass_18k, &mut metrics.rms_db_above_18k),
        (20, &mut stages.highpass_20k, &mut metrics.rms_db_above_20k),
    ];
    if let Some(rate) = metrics.sample_rate_hz {
        for (khz, stage, _) in &mut highpasses {
            if !stage.needs_run() {
                continue;
            }
            if rate <= *khz * 2000 {
                **stage = StageStatus::NotApplicable;
            } else {
                branches.push(format!(
                    "highpass=f={},astats@high{khz}=measure_perchannel=none:measure_overall=RMS_level",
                    *khz * 1000
                ));
            }
        }
    }

    let pcm = metrics
        .sample_rate_hz
        .zip(metrics.channels)
        .filter(|_| stages.spectrum.needs_run());
    if pcm.is_some() {
        branches.push("anull".to_owned());
    }
    if branches.is_empty() {
        return;
    }

    let mut graph = "[0:a:0]".to_owned();
    if branches.len() == 1 {
        graph.push_str(&branches[0]);
        graph.push_str("[out]");
    } else {
        graph.push_str(&format!("asplit={}", branches.len()));
        for index in 0..branches.len() {
            graph.push_str(&format!("[a{index}]"));
        }
        for (index, branch) in branches.iter().enumerate() {
            graph.push_str(&format!(";[a{index}]{branch}"));
            graph.push_str(if index == branches.len() - 1 {
                "[out]"
            } else {
                ",anullsink"
            });
        }
    }

    let mut command = Command::new(&config.ffmpeg_path);
    command
        .args([
            "-hide_banner",
            "-nostdin",
            "-nostats",
            "-loglevel",
            "info",
            "-xerror",
            "-i",
        ])
        .arg(path)
        .arg("-filter_complex")
        .arg(graph)
        .args(["-map", "[out]"]);
    if pcm.is_some() {
        command.args(["-c:a", "pcm_f32le", "-f", "f32le", "pipe:1"]);
    } else {
        command.args(["-f", "null", "-"]);
    }

    let rail = metrics.positive_full_scale.unwrap_or(1.0);
    let output = run_command(command, config, move |mut stdout| {
        if let Some((rate, channels)) = pcm {
            spectrum::analyze_pcm(stdout, rate, channels, rail).map(Some)
        } else {
            io::copy(&mut stdout, &mut io::sink()).map(|_| None)
        }
    });
    let output = match output {
        Ok(output) => output,
        Err(error) => {
            let affected = [&mut stages.loudness, &mut stages.sample_stats];
            for stage in affected {
                if stage.needs_run() {
                    *stage = StageStatus::Failed;
                }
            }
            if metrics.sample_rate_hz.is_some() {
                for (_, stage, _) in &mut highpasses {
                    if stage.needs_run() {
                        **stage = StageStatus::Failed;
                    }
                }
            }
            if pcm.is_some() {
                stages.spectrum = StageStatus::Failed;
            }
            errors.push(error_code(&error, "E_FFMPEG"));
            return;
        }
    };
    let stderr = &output.stderr;

    if stages.loudness.needs_run() {
        let result = summary_value(stderr, &EBUR128_LRA)
            .zip(summary_value(stderr, &EBUR128_I))
            .zip(summary_value(stderr, &EBUR128_TP))
            .ok_or_else(|| anyhow!("无法完整解析 ebur128 输出"));
        if let Some(((lra, lufs), peak)) =
            record_stage(result, &mut stages.loudness, errors, "E_PARSE_EBUR128")
        {
            metrics.lra = Some(lra);
            metrics.integrated_loudness_lufs = Some(lufs);
            metrics.true_peak_dbtp = Some(peak);
        }
    }

    if stages.sample_stats.needs_run() {
        let result = astats_value(stderr, "[astats@overall", "Number of samples: ")
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|count| *count > 0)
            .and_then(|_| {
                let peak = parse_db(astats_value(stderr, "[astats@overall", "Peak level dB: ")?)?;
                let rms = parse_db(astats_value(stderr, "[astats@overall", "RMS level dB: ")?)?;
                Some((peak, rms))
            })
            .ok_or_else(|| anyhow!("无法解析有效峰值/RMS"));
        if let Some((peak, rms)) =
            record_stage(result, &mut stages.sample_stats, errors, "E_PARSE_STATS")
        {
            metrics.peak_amplitude_db = Some(peak);
            metrics.overall_rms_db = Some(rms);
        }
    }

    if metrics.sample_rate_hz.is_some() {
        for (khz, stage, metric) in highpasses {
            if stage.needs_run() {
                let filter = format!("[astats@high{khz}");
                let result = astats_value(stderr, &filter, "RMS level dB: ")
                    .and_then(parse_db)
                    .ok_or_else(|| anyhow!("无法解析 {khz} kHz 高通 RMS"));
                *metric = record_stage(result, stage, errors, &format!("E_PARSE_RMS{khz}K"));
            }
        }
    }
    if pcm.is_some() {
        let result = output.stdout.context("无法分析 PCM 频谱或波形");
        if let Some(spectrum) = record_stage(result, &mut stages.spectrum, errors, "E_SPECTRUM") {
            metrics.spectrum = spectrum;
        }
    }
}
