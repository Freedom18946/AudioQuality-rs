use anyhow::{anyhow, Context, Result};
use lazy_static::lazy_static;
use regex::Regex;
use serde_json::Value;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::metrics::{FileMetrics, StageFailure, StageStatus, EXTRACTION_VERSION};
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
    stderr: FilterLog,
}

struct CommandPipe<R> {
    pipe: R,
    #[cfg(unix)]
    start: Instant,
    #[cfg(unix)]
    timeout: Duration,
}

impl<R> CommandPipe<R> {
    fn new(pipe: R, start: Instant, timeout: Duration) -> Self {
        #[cfg(not(unix))]
        let _ = (start, timeout);
        Self {
            pipe,
            #[cfg(unix)]
            start,
            #[cfg(unix)]
            timeout,
        }
    }
}

#[cfg(unix)]
impl<R: Read + std::os::fd::AsRawFd> Read for CommandPipe<R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let mut descriptor = libc::pollfd {
            fd: self.pipe.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            let remaining = self.timeout.saturating_sub(self.start.elapsed());
            if remaining.is_zero() {
                return Err(io::Error::from(io::ErrorKind::TimedOut));
            }
            let milliseconds = remaining.as_millis().clamp(1, i32::MAX as u128) as i32;
            // Poll one owned pipe descriptor, with this thread as its only reader.
            match unsafe { libc::poll(&mut descriptor, 1, milliseconds) } {
                ready if ready > 0 => return self.pipe.read(bytes),
                0 => {}
                _ => {
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::Interrupted {
                        return Err(error);
                    }
                }
            }
        }
    }
}

#[cfg(not(unix))]
impl<R: Read> Read for CommandPipe<R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.pipe.read(bytes)
    }
}

lazy_static! {
    static ref ERROR_CODE: Regex = Regex::new(r"\[(E_[A-Z0-9_]+)\]").unwrap();
}

#[derive(Default)]
struct FilterLog {
    tail: String,
    format: Option<String>,
    sample_rate: u32,
    channels: u32,
    frames: u64,
    format_changed: bool,
    momentary_blocks: u64,
    short_term_blocks: u64,
    integrated: Option<f64>,
    range: Option<f64>,
}

impl FilterLog {
    fn observe(&mut self, line: &str) {
        if let Some(fields) = filter_message(line, "[ashowinfo@input") {
            if let Some((_, rest)) = fields.split_once(" fmt:") {
                if let Some((format, counts)) = rest.split_once(" nb_samples:") {
                    if self.format.as_deref().is_some_and(|value| value != format) {
                        self.format_changed = true;
                    }
                    if self.format.is_none() {
                        self.format = Some(format.to_owned());
                        self.sample_rate = number_after(format, " rate:").unwrap_or_default();
                        self.channels = number_after(format, " channels:").unwrap_or_default();
                    }
                    self.frames += counts
                        .split_whitespace()
                        .next()
                        .and_then(|count| count.parse::<u64>().ok())
                        .unwrap_or(0);
                }
            }
        }
        if let Some((key, value)) =
            filter_message(line, "[ametadata@r128").and_then(|message| message.split_once('='))
        {
            let value = parse_db(value);
            match key {
                "lavfi.r128.M" => {
                    self.momentary_blocks += u64::from(value.is_some_and(|db| db >= -70.0))
                }
                "lavfi.r128.S" => {
                    self.short_term_blocks += u64::from(value.is_some_and(|db| db >= -70.0))
                }
                "lavfi.r128.I" => self.integrated = value,
                "lavfi.r128.LRA" => self.range = value,
                _ => {}
            }
        }
    }
}

fn number_after(line: &str, label: &str) -> Option<u32> {
    line.split_once(label)?
        .1
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

fn read_stderr(reader: impl Read) -> io::Result<FilterLog> {
    let mut reader = BufReader::new(reader);
    let mut log = FilterLog::default();
    let mut tail = VecDeque::with_capacity(STDERR_LIMIT);
    let mut line = Vec::new();
    let mut continued = false;
    loop {
        line.clear();
        let n = (&mut reader)
            .take(STDERR_LIMIT as u64)
            .read_until(b'\n', &mut line)?;
        if n == 0 {
            break;
        }
        if !continued && (n < STDERR_LIMIT || line.ends_with(b"\n")) {
            log.observe(&String::from_utf8_lossy(&line));
        }
        continued = n == STDERR_LIMIT && !line.ends_with(b"\n");
        let excess = (tail.len() + n).saturating_sub(STDERR_LIMIT);
        tail.drain(..excess);
        tail.extend(&line);
    }
    log.tail = String::from_utf8_lossy(tail.make_contiguous()).into_owned();
    Ok(log)
}

fn run_command<T: Send + 'static>(
    mut command: Command,
    config: &ProcessingConfig,
    read_stdout: impl FnOnce(CommandPipe<ChildStdout>) -> io::Result<T> + Send + 'static,
) -> Result<CommandOutput<T>> {
    let _permit = config.process_limiter.acquire();
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }

    let start = Instant::now();
    let timeout = config.command_timeout;
    let mut child = command.spawn().context("[E_EXEC_SPAWN] 启动外部命令失败")?;
    let stdout = CommandPipe::new(
        child.stdout.take().expect("stdout configured as pipe"),
        start,
        timeout,
    );
    let stderr = CommandPipe::new(
        child.stderr.take().expect("stderr configured as pipe"),
        start,
        timeout,
    );
    let result = (|| {
        let stdout_thread = thread::Builder::new().spawn(move || read_stdout(stdout))?;
        let stderr_thread = thread::Builder::new().spawn(move || read_stderr(stderr))?;
        while start.elapsed() < timeout {
            // Reap the leader after its pipes close. Until then its PID still names our group.
            if stdout_thread.is_finished() && stderr_thread.is_finished() {
                if let Some(status) = child.try_wait().context("[E_EXEC_WAIT] 等待子进程失败")?
                {
                    return Ok((status, stdout_thread.join(), stderr_thread.join()));
                }
            }
            thread::sleep(Duration::from_millis(5));
        }
        Err(anyhow!(
            "[E_TIMEOUT] 外部命令或管道超时 ({}s)",
            timeout.as_secs()
        ))
    })();
    let (status, stdout, stderr) = match result {
        Ok(output) => output,
        Err(error) => {
            terminate_command(child);
            return Err(error);
        }
    };
    let stdout = stdout.map_err(|_| anyhow!("[E_EXEC_STDOUT] 读取 stdout 线程崩溃"))?;
    let stderr = stderr
        .map_err(|_| anyhow!("[E_EXEC_STDERR] 读取 stderr 线程崩溃"))?
        .context("[E_EXEC_STDERR] 读取 stderr 失败")?;
    if !status.success() {
        let line = stderr.tail.trim_end();
        let start = line
            .char_indices()
            .rev()
            .nth(499)
            .map_or(0, |(index, _)| index);
        return Err(anyhow!(
            "[E_EXEC_FAILED] 命令执行失败 ({status}): {}",
            &line[start..]
        ));
    }
    Ok(CommandOutput { stdout, stderr })
}

fn terminate_command(mut child: Child) {
    #[cfg(unix)]
    // The child was launched in its own process group, whose ID is the child PID.
    unsafe {
        libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
    }
    let _ = child.kill();
    if !matches!(child.try_wait(), Ok(Some(_))) {
        let _ = thread::Builder::new().spawn(move || child.wait());
    }
}

fn parse_db(text: &str) -> Option<f64> {
    match text.trim() {
        "-inf" => Some(SILENCE_DB),
        value => value.parse::<f64>().ok().filter(|value| value.is_finite()),
    }
}

fn filter_message<'a>(line: &'a str, filter: &str) -> Option<&'a str> {
    Some(
        line.strip_prefix(filter)?
            .strip_prefix(" @ ")?
            .split_once("] ")?
            .1,
    )
}

fn astats_value<'a>(stderr: &'a str, filter: &str, label: &str) -> Option<&'a str> {
    stderr
        .lines()
        .rev()
        .find_map(|line| filter_message(line, filter)?.strip_prefix(label))
}

fn file_input(program: &Path, file: &File) -> Result<Command> {
    let mut input = file.try_clone()?;
    input.rewind().context("[E_READ_FILE] 无法重置输入游标")?;
    let mut command = Command::new(program);
    command
        .stdin(Stdio::from(input))
        .env_remove("FFREPORT")
        .env("AV_LOG_FORCE_NOCOLOR", "1");
    Ok(command)
}

fn run_probe(file: &File, config: &ProcessingConfig, metrics: &mut FileMetrics) -> Result<()> {
    let ffprobe = config
        .ffprobe_path
        .as_ref()
        .ok_or_else(|| anyhow!("[E_FFPROBE_UNAVAILABLE] 未找到 ffprobe"))?;
    let mut command = file_input(ffprobe, file)?;
    command
        .args(["-v", "error", "-show_entries"])
        .arg("stream=codec_type,codec_name,sample_rate,channels,bit_rate,duration,bits_per_sample,bits_per_raw_sample:format=format_name,bit_rate,duration")
        .args(["-of", "json", "-protocol_whitelist", "fd", "-i", "fd:"]);

    let output = run_command(command, config, |mut stdout| {
        let mut bytes = Vec::new();
        (&mut stdout)
            .take(PROBE_LIMIT + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > PROBE_LIMIT {
            io::copy(&mut stdout, &mut io::sink())?;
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
        .filter(|channels| (1..=64).contains(channels))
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
        .map_or(1.0, |bits| 1.0 - 2.0_f64.powi(1 - bits as i32));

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
    metrics.duration_seconds = parse_duration(&stream["duration"]).or_else(|| {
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
    failures: &mut Vec<StageFailure>,
    name: &str,
    fallback: &str,
) -> Option<T> {
    match result {
        Ok(value) => {
            *stage = StageStatus::Complete;
            Some(value)
        }
        Err(error) => {
            *stage = StageStatus::Failed;
            let detail = format!("{error:#}");
            let code = ERROR_CODE
                .captures(&error.to_string())
                .and_then(|captures| captures.get(1))
                .map_or_else(|| fallback.to_owned(), |code| code.as_str().to_owned());
            failures.push(StageFailure {
                stage: name.to_owned(),
                code,
                detail,
            });
            None
        }
    }
}

pub fn process_file(file: &File, config: &ProcessingConfig, metrics: &mut FileMetrics) {
    metrics.extraction_version = EXTRACTION_VERSION;
    metrics.stage_failures.clear();
    if metrics.extraction_stages.probe.needs_run() {
        let result = run_probe(file, config, metrics);
        if result.is_ok()
            && metrics.sample_rate_hz.is_some_and(|rate| rate > 48_000)
            && metrics.extraction_stages.loudness == StageStatus::Complete
        {
            // A resumed high-rate input needs a peak measured at the higher oversampling rate.
            metrics.extraction_stages.loudness = StageStatus::Pending;
            metrics.lra = None;
            metrics.integrated_loudness_lufs = None;
            metrics.true_peak_dbtp = None;
        }
        record_stage(
            result,
            &mut metrics.extraction_stages.probe,
            &mut metrics.stage_failures,
            "probe",
            "E_FFPROBE",
        );
    }
    if let Err(error) = run_filters(file, config, metrics) {
        if error.to_string().starts_with("[E_AUDIO_FORMAT_CHANGED]") {
            invalidate_decode(metrics);
        }
        let stages = &mut metrics.extraction_stages;
        let failures = &mut metrics.stage_failures;
        let mut affected = vec![
            ("loudness", &mut stages.loudness),
            ("sampleStats", &mut stages.sample_stats),
        ];
        if metrics.sample_rate_hz.is_some() {
            affected.extend([
                ("highpass16k", &mut stages.highpass_16k),
                ("highpass18k", &mut stages.highpass_18k),
                ("highpass20k", &mut stages.highpass_20k),
                ("spectrum", &mut stages.spectrum),
            ]);
        }
        for (name, stage) in affected {
            if stage.needs_run() {
                record_stage::<()>(Err(anyhow!("{error:#}")), stage, failures, name, "E_FFMPEG");
            }
        }
    }
    metrics.error_codes = metrics
        .stage_failures
        .iter()
        .map(|failure| failure.code.clone())
        .collect();
    metrics.error_codes.sort_unstable();
    metrics.error_codes.dedup();
}

fn invalidate_decode(metrics: &mut FileMetrics) {
    let probe = metrics.extraction_stages.probe;
    metrics.extraction_stages = super::metrics::ExtractionStages {
        probe,
        ..Default::default()
    };
    metrics.lra = None;
    metrics.integrated_loudness_lufs = None;
    metrics.true_peak_dbtp = None;
    metrics.peak_amplitude_db = None;
    metrics.overall_rms_db = None;
    metrics.rms_db_above_16k = None;
    metrics.rms_db_above_18k = None;
    metrics.rms_db_above_20k = None;
    metrics.spectrum = None;
    metrics.duration_seconds = None;
}

fn run_filters(file: &File, config: &ProcessingConfig, metrics: &mut FileMetrics) -> Result<()> {
    let stages = &mut metrics.extraction_stages;
    let failures = &mut metrics.stage_failures;
    let mut branches = Vec::new();
    if stages.loudness.needs_run() {
        branches.push("ebur128=metadata=1:framelog=quiet,ametadata@r128=mode=print".to_owned());
        let peak_rate = metrics
            .sample_rate_hz
            .map_or(192_000, |rate| rate.saturating_mul(4).max(192_000));
        branches.push(format!("aformat=sample_fmts=dbl,aresample={peak_rate},astats@truepeak=measure_perchannel=none:measure_overall=Peak_level"));
    }
    if stages.sample_stats.needs_run() {
        branches.push("aformat=sample_fmts=dbl,astats@overall=measure_perchannel=none:measure_overall=Peak_level+RMS_level+Number_of_samples".to_owned());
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
                    "highpass=f={}:precision=f64,astats@high{khz}=measure_perchannel=none:measure_overall=RMS_level",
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
        return Ok(());
    }

    let mut graph = "[0:a:0]ashowinfo@input,".to_owned();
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

    let mut command = file_input(&config.ffmpeg_path, file)?;
    command
        .args([
            "-hide_banner",
            "-nostdin",
            "-nostats",
            "-loglevel",
            "info",
            "-xerror",
            "-filter_complex_threads",
            "1",
            "-threads",
            "1",
            "-protocol_whitelist",
            "fd",
            "-i",
            "fd:",
        ])
        .arg("-filter_complex")
        .arg(graph)
        .args(["-map", "[out]", "-threads", "1"]);
    if pcm.is_some() {
        command.args(["-c:a", "pcm_f64le", "-f", "f64le", "pipe:1"]);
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
    })?;
    let log = output.stderr;
    anyhow::ensure!(
        !log.format_changed
            && !metrics
                .sample_rate_hz
                .is_some_and(|rate| log.sample_rate != 0 && log.sample_rate != rate)
            && !metrics
                .channels
                .is_some_and(|channels| log.channels != 0 && log.channels != channels),
        "[E_AUDIO_FORMAT_CHANGED] 首轨解码格式与探测结果不一致，或在解码期间发生变化"
    );
    anyhow::ensure!(
        log.frames > 0 && log.sample_rate > 0,
        "[E_NO_AUDIO_SAMPLES] 首轨无可测量样本"
    );
    let duration = log.frames as f64 / f64::from(log.sample_rate);
    metrics.duration_seconds = Some(duration);

    if stages.loudness.needs_run() {
        let result = (|| {
            let peak = astats_value(&log.tail, "[astats@truepeak", "Peak level dB: ")
                .and_then(parse_db)
                .context("无法解析超采样真峰值")?;
            anyhow::ensure!(
                duration < 0.4 || log.integrated.is_some(),
                "缺少 ebur128 响度元数据"
            );
            let integrated = log
                .integrated
                .filter(|_| duration >= 0.4 && log.momentary_blocks > 0);
            let range = log
                .range
                .filter(|_| duration >= 3.1 && log.short_term_blocks >= 2);
            Ok((peak, integrated, range))
        })();
        if let Some((peak, integrated, range)) = record_stage(
            result,
            &mut stages.loudness,
            failures,
            "loudness",
            "E_PARSE_EBUR128",
        ) {
            metrics.lra = range;
            metrics.integrated_loudness_lufs = integrated;
            metrics.true_peak_dbtp = Some(peak);
        }
    }

    if stages.sample_stats.needs_run() {
        let result = astats_value(&log.tail, "[astats@overall", "Number of samples: ")
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|count| *count > 0)
            .and_then(|_| {
                let peak = parse_db(astats_value(
                    &log.tail,
                    "[astats@overall",
                    "Peak level dB: ",
                )?)?;
                let rms = parse_db(astats_value(
                    &log.tail,
                    "[astats@overall",
                    "RMS level dB: ",
                )?)?;
                Some((peak, rms))
            })
            .ok_or_else(|| anyhow!("无法解析有效峰值/RMS"));
        if let Some((peak, rms)) = record_stage(
            result,
            &mut stages.sample_stats,
            failures,
            "sampleStats",
            "E_PARSE_STATS",
        ) {
            metrics.peak_amplitude_db = Some(peak);
            metrics.overall_rms_db = Some(rms);
        }
    }

    if let Some((peak, sample_peak)) = metrics.true_peak_dbtp.zip(metrics.peak_amplitude_db) {
        metrics.true_peak_dbtp = Some(peak.max(sample_peak));
    }

    if metrics.sample_rate_hz.is_some() {
        for (khz, stage, metric) in highpasses {
            if stage.needs_run() {
                let filter = format!("[astats@high{khz}");
                let result = astats_value(&log.tail, &filter, "RMS level dB: ")
                    .and_then(parse_db)
                    .ok_or_else(|| anyhow!("无法解析 {khz} kHz 高通 RMS"));
                *metric = record_stage(
                    result,
                    stage,
                    failures,
                    &format!("highpass{khz}k"),
                    &format!("E_PARSE_RMS{khz}K"),
                );
            }
        }
    }
    if pcm.is_some() {
        let result = output.stdout.context("无法分析 PCM 频谱或波形");
        if let Some(spectrum) = record_stage(
            result,
            &mut stages.spectrum,
            failures,
            "spectrum",
            "E_SPECTRUM",
        ) {
            metrics.spectrum = spectrum;
        }
    }
    Ok(())
}
