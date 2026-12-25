#![cfg(unix)]

use serde_json::Value;
use std::fs;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn tools() -> (PathBuf, PathBuf) {
    (
        which::which("ffmpeg").expect("CLI audio fixtures require ffmpeg in PATH"),
        which::which("ffprobe").expect("CLI audio fixtures require ffprobe in PATH"),
    )
}

fn render(ffmpeg: &Path, args: &[&str], output_path: &Path) {
    let output = Command::new(ffmpeg)
        .args(["-v", "error", "-nostdin"])
        .args(args)
        .arg(output_path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn scan(directory: &Path, tool_path: Option<&Path>, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_AudioQuality-rs"));
    if let Some(tool_path) = tool_path {
        command.env("PATH", tool_path);
    }
    command.arg(directory).args(args).output().unwrap()
}

fn report_dir(directory: &Path) -> PathBuf {
    let workspace = directory.join(".audio-quality");
    let manifest: Value =
        serde_json::from_slice(&fs::read(workspace.join("latest.json")).unwrap()).unwrap();
    workspace.join(manifest["directory"].as_str().unwrap())
}

fn metrics(directory: &Path) -> Vec<Value> {
    serde_json::from_slice(&fs::read(report_dir(directory).join("analysis_data.json")).unwrap())
        .unwrap()
}

fn tone(ffmpeg: &Path, path: &Path) {
    render(
        ffmpeg,
        &[
            "-f", "lavfi", "-i",
            "aevalsrc=0.05*sin(2*PI*997*t)+0.015*sin(2*PI*19000*t)|0.04*sin(2*PI*997*t):s=48000:d=4:c=stereo",
            "-c:a", "pcm_s16le",
        ],
        path,
    );
}

#[test]
fn all_metrics_use_the_first_track_even_with_louder_default_surround() {
    let (ffmpeg, _) = tools();
    let root = TempDir::new().unwrap();
    let stereo = root.path().join("first.wav");
    let multi = root.path().join("multi.m4a");
    tone(&ffmpeg, &stereo);

    render(
        &ffmpeg,
        &[
            "-itsoffset",
            "5",
            "-i",
            stereo.to_str().unwrap(),
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.75*sin(2*PI*670*t):s=44100:d=6,pan=5.1|c0=c0|c1=c0|c2=c0|c3=c0|c4=c0|c5=c0",
            "-map",
            "0:a:0",
            "-map",
            "1:a:0",
            "-disposition:a:0",
            "0",
            "-disposition:a:1",
            "default",
            "-c:a",
            "pcm_s16le",
            "-f",
            "matroska",
        ],
        &multi,
    );

    let scan = scan(root.path(), None, &["--jsonl", "--no-cache"]);
    assert!(scan.status.success(), "{scan:?}");
    let records = metrics(root.path());
    assert_eq!(records.len(), 2);
    assert_eq!(records[1]["channels"], 2);
    assert_eq!(records[1]["sampleRateHz"], 48000);
    assert_eq!(records[1]["durationSeconds"], 4.0);
    assert_eq!(records[1]["bitrateKbps"], 1536);
    for key in [
        "lra",
        "integratedLoudnessLufs",
        "truePeakDbtp",
        "peakAmplitudeDb",
        "overallRmsDb",
        "rmsDbAbove16k",
        "rmsDbAbove18k",
        "rmsDbAbove20k",
    ] {
        let first = records[0][key].as_f64().unwrap();
        let multi = records[1][key].as_f64().unwrap();
        assert!((first - multi).abs() <= 0.001, "{key}: {first} vs {multi}");
    }
    assert_eq!(records[0]["spectrum"], records[1]["spectrum"]);
}

#[test]
fn probe_timeout_is_reported_and_next_scan_fills_missing_metrics() {
    let (ffmpeg, ffprobe) = tools();
    let root = TempDir::new().unwrap();
    let audio = root.path().join("first.wav");
    tone(&ffmpeg, &audio);
    let wrappers = TempDir::new().unwrap();
    let probe = wrappers.path().join("ffprobe");
    let log = wrappers.path().join("graph.log");
    let wrapper = wrappers.path().join("ffmpeg");
    fs::write(&probe, "#!/bin/sh\nexec /bin/sleep 5\n").unwrap();
    fs::set_permissions(&probe, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexec '{}' \"$@\"\n",
            log.display(),
            ffmpeg.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();

    let first = scan(
        root.path(),
        Some(wrappers.path()),
        &["--ffmpeg-timeout-seconds", "1"],
    );
    assert!(!first.status.success(), "{first:?}");
    let partial = metrics(root.path()).pop().unwrap();
    assert_eq!(partial["errorCodes"], serde_json::json!(["E_TIMEOUT"]));
    assert_eq!(partial["extractionStages"]["probe"], "failed");
    assert_eq!(partial["extractionStages"]["loudness"], "complete");
    assert_eq!(partial["extractionStages"]["spectrum"], "pending");
    assert_eq!(partial["cacheHit"], false);
    assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 1);

    fs::remove_file(&probe).unwrap();
    symlink(&ffprobe, &probe).unwrap();
    let second = scan(root.path(), Some(wrappers.path()), &[]);
    assert!(second.status.success(), "{second:?}");
    let recovered = metrics(root.path()).pop().unwrap();
    assert_eq!(recovered["cacheHit"], false);
    assert_eq!(
        partial["integratedLoudnessLufs"],
        recovered["integratedLoudnessLufs"]
    );
    assert_eq!(recovered["extractionStages"]["probe"], "complete");
    assert_eq!(recovered["extractionStages"]["spectrum"], "complete");
    assert_eq!(recovered["errorCodes"], serde_json::json!([]));
    let calls = fs::read_to_string(&log).unwrap();
    assert_eq!(calls.lines().count(), 2);
    let retry_call = calls.lines().nth(1).unwrap();
    assert!(!retry_call.contains("ebur128"));
    assert!(!retry_call.contains("astats@overall"));

    let cache = root.path().join(".audio-quality/cache.json");
    let before = fs::metadata(&cache).unwrap();
    let third = scan(root.path(), Some(wrappers.path()), &[]);
    assert!(third.status.success(), "{third:?}");
    assert_eq!(metrics(root.path())[0]["cacheHit"], true);
    assert_eq!(fs::metadata(&cache).unwrap().ino(), before.ino());
    assert_eq!(fs::read_to_string(&log).unwrap(), calls);

    // Replace content without changing size or mtime.
    let mut bytes = fs::read(&audio).unwrap();
    let mtime = fs::metadata(&audio).unwrap().modified().unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    fs::write(&audio, &bytes).unwrap();
    fs::File::options()
        .write(true)
        .open(&audio)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(mtime))
        .unwrap();
    let changed = scan(root.path(), Some(wrappers.path()), &[]);
    assert!(changed.status.success(), "{changed:?}");
    let refreshed = metrics(root.path()).pop().unwrap();
    assert_eq!(refreshed["cacheHit"], false);
    assert_ne!(recovered["contentSha256"], refreshed["contentSha256"]);
    let calls = fs::read_to_string(&log).unwrap();
    assert_eq!(calls.lines().count(), 3);
    assert!(calls.lines().nth(2).unwrap().contains("ebur128"));
}

#[test]
fn scan_reports_discovered_files_and_walk_failures_before_nonzero_exit() {
    let (ffmpeg, _) = tools();
    let root = TempDir::new().unwrap();
    let audio = root.path().join("first.wav");
    tone(&ffmpeg, &audio);
    let broken = root.path().join("broken.flac");
    fs::write(&broken, b"broken audio").unwrap();

    let locked_file = root.path().join("locked.wav");
    fs::copy(&audio, &locked_file).unwrap();
    fs::set_permissions(&locked_file, fs::Permissions::from_mode(0o000)).unwrap();
    let file_blocked = fs::File::open(&locked_file).is_err();

    let hidden = root.path().join("unreadable");
    fs::create_dir(&hidden).unwrap();
    fs::set_permissions(&hidden, fs::Permissions::from_mode(0o000)).unwrap();
    // A privileged test runner may still have permission to traverse the directory.
    let blocked = fs::read_dir(&hidden).is_err();

    let output = scan(root.path(), None, &["--jsonl", "--sarif"]);
    fs::set_permissions(&hidden, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&locked_file, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(!output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let discovered_failures = 1 + usize::from(file_blocked);
    assert!(
        stdout.contains(&format!(
            "发现: 3 | 成功: {} | 失败: {discovered_failures} | 遍历失败: {}",
            3 - discovered_failures,
            usize::from(blocked)
        )),
        "{stdout}"
    );
    let records = metrics(root.path());
    assert_eq!(records.len(), 3 + usize::from(blocked));
    assert!(records.iter().any(|record| record["filePath"]
        .as_str()
        .unwrap()
        .ends_with("broken.flac")
        && record["errorCodes"]
            .as_array()
            .is_some_and(|codes| !codes.is_empty())));
    if file_blocked {
        assert!(records
            .iter()
            .any(|record| record["errorCodes"] == serde_json::json!(["E_READ_FILE"])));
    }
    if blocked {
        assert!(records
            .iter()
            .any(|record| record["errorCodes"] == serde_json::json!(["E_WALK"])));
    }

    let jsonl =
        fs::read_to_string(report_dir(root.path()).join("audio_quality_report.jsonl")).unwrap();
    assert_eq!(jsonl.lines().count(), records.len());
    assert!(jsonl
        .lines()
        .all(|line| line.matches("\"filePath\"").count() == 1));
    let sarif: Value = serde_json::from_slice(
        &fs::read(report_dir(root.path()).join("audio_quality_report.sarif.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        sarif["runs"][0]["results"].as_array().unwrap().len(),
        records.len()
    );
}

#[test]
fn silent_low_sample_rate_is_complete_and_cacheable() {
    let (ffmpeg, _) = tools();
    let root = TempDir::new().unwrap();
    render(
        &ffmpeg,
        &[
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=32000:cl=stereo:d=1",
            "-c:a",
            "flac",
        ],
        &root.path().join("silent.flac"),
    );
    let first = scan(root.path(), None, &[]);
    assert!(first.status.success(), "{first:?}");
    let data = metrics(root.path()).pop().unwrap();
    for field in ["truePeakDbtp", "peakAmplitudeDb", "overallRmsDb"] {
        assert_eq!(data[field], -200.0);
    }
    for stage in ["highpass16k", "highpass18k", "highpass20k"] {
        assert_eq!(data["extractionStages"][stage], "notApplicable");
    }
    assert!(data["integratedLoudnessLufs"].is_null());
    assert!(data["lra"].is_null());
    assert_eq!(data["spectrum"]["analyzedWindows"], 0);
    assert!(data["spectrum"]["sampledWindows"].as_u64().unwrap() > 0);
    assert!(data["spectrum"]["relativeEnergyAbove16kDb"].is_null());
    let second = scan(root.path(), None, &[]);
    assert!(second.status.success(), "{second:?}");
    assert_eq!(metrics(root.path())[0]["cacheHit"], true);
}

#[test]
fn near_threshold_true_peak_and_integer_rail_keep_measurement_precision() {
    tools();
    let root = TempDir::new().unwrap();
    let values = (0..48_000).flat_map(|i| {
        let angle = f64::from(i) * std::f64::consts::TAU / 48.0;
        (1.003 * angle.sin()).to_le_bytes()
    });
    write_wav(
        &root.path().join("peak.wav"),
        3,
        64,
        48_000,
        values.collect(),
    );
    let values = (0..48_000).flat_map(|i| {
        let sample = if (4000..4004).contains(&i) {
            i32::MAX - 1
        } else {
            0
        };
        sample.to_le_bytes()
    });
    write_wav(
        &root.path().join("samples.wav"),
        1,
        32,
        48_000,
        values.collect(),
    );

    let output = scan(root.path(), None, &["--jsonl"]);
    assert!(output.status.success(), "{output:?}");
    let records = metrics(root.path());
    let peak = records[0]["truePeakDbtp"].as_f64().unwrap();
    assert!((0.01..0.05).contains(&peak), "{peak}");
    assert_eq!(records[1]["spectrum"]["fullScalePlateauRuns"], 0);
    let reports =
        fs::read_to_string(report_dir(root.path()).join("audio_quality_report.jsonl")).unwrap();
    let first: Value = serde_json::from_str(reports.lines().next().unwrap()).unwrap();
    assert_eq!(first["truePeakRisk"], true);
}

#[test]
fn short_and_below_gate_audio_have_no_integrated_loudness_or_score() {
    tools();
    let root = TempDir::new().unwrap();
    for (name, frames, gain) in [("short.wav", 2400, 0.25), ("quiet.wav", 192000, 0.00001)] {
        let samples = (0..frames).flat_map(|i| {
            let angle = f64::from(i) * std::f64::consts::TAU / 48.0;
            (gain * angle.sin()).to_le_bytes()
        });
        write_wav(&root.path().join(name), 3, 64, 48_000, samples.collect());
    }

    let output = scan(root.path(), None, &["--jsonl"]);
    assert!(output.status.success(), "{output:?}");
    let reports =
        fs::read_to_string(report_dir(root.path()).join("audio_quality_report.jsonl")).unwrap();
    for line in reports.lines() {
        let record: Value = serde_json::from_str(line).unwrap();
        assert!(record["integratedLoudnessLufs"].is_null(), "{record}");
        assert!(record["lra"].is_null(), "{record}");
        assert!(record["质量分"].is_null(), "{record}");
        assert!(record["confidence"].as_f64().unwrap() < 1.0);
    }
}

fn write_wav(path: &Path, format: u16, bits: u16, rate: u32, samples: Vec<u8>) {
    let length = u32::try_from(samples.len()).unwrap();
    let mut bytes = Vec::new();
    bytes.extend(b"RIFF");
    bytes.extend((36 + length).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16u32.to_le_bytes());
    bytes.extend(format.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(rate.to_le_bytes());
    bytes.extend((rate * u32::from(bits / 8)).to_le_bytes());
    bytes.extend((bits / 8).to_le_bytes());
    bytes.extend(bits.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend(length.to_le_bytes());
    bytes.extend(samples);
    fs::write(path, bytes).unwrap();
}

#[test]
fn changing_sample_rate_is_never_cached_as_a_complete_measurement() {
    let (ffmpeg, _) = tools();
    let scratch = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let mut chain = Vec::new();
    for rate in [48000, 44100] {
        let source = format!("anullsrc=r={rate}:cl=stereo:d=1");
        let link = scratch.path().join(format!("{rate}.ogg"));
        render(
            &ffmpeg,
            &["-f", "lavfi", "-i", &source, "-c:a", "flac", "-f", "ogg"],
            &link,
        );
        chain.extend(fs::read(link).unwrap());
    }
    fs::write(root.path().join("chained.ogg"), chain).unwrap();

    for _ in 0..2 {
        let output = scan(root.path(), None, &[]);
        assert!(!output.status.success(), "{output:?}");
        let records = metrics(root.path());
        let record = &records[0];
        assert_eq!(record["cacheHit"], false);
        assert!(record["peakAmplitudeDb"].is_null(), "{record}");
        assert!(
            record["errorCodes"].as_array().unwrap().iter().any(|code| {
                matches!(
                    code.as_str(),
                    Some("E_AUDIO_FORMAT_CHANGED" | "E_EXEC_FAILED")
                )
            }),
            "{record}"
        );
    }
}

#[test]
fn reports_publish_in_isolated_batches_and_empty_runs_replace_latest() {
    let (ffmpeg, _) = tools();
    let root = TempDir::new().unwrap();
    let audio = root.path().join("音频 # % take.wav");
    let user_file = root.path().join("analysis_data.json");
    fs::write(&user_file, "existing user data").unwrap();
    tone(&ffmpeg, &audio);

    let output = scan(root.path(), None, &["--jsonl", "--sarif"]);
    assert!(output.status.success(), "{output:?}");
    let first_report = report_dir(root.path());
    let sarif: Value = serde_json::from_slice(
        &fs::read(first_report.join("audio_quality_report.sarif.json")).unwrap(),
    )
    .unwrap();
    let uri = sarif["runs"][0]["results"][0]["locations"][0]["physicalLocation"]
        ["artifactLocation"]["uri"]
        .as_str()
        .unwrap();
    assert!(uri.starts_with("file:///"), "{uri}");
    assert!(
        uri.ends_with("%E9%9F%B3%E9%A2%91%20%23%20%25%20take.wav"),
        "{uri}"
    );

    fs::remove_file(audio).unwrap();
    let output = scan(root.path(), None, &["--profile", "archive"]);
    assert!(output.status.success(), "{output:?}");
    assert!(metrics(root.path()).is_empty());
    let latest = report_dir(root.path());
    assert_ne!(first_report, latest);
    assert!(!latest.join("audio_quality_report.jsonl").exists());
    assert!(!latest.join("audio_quality_report.sarif.json").exists());
    let csv = fs::read_to_string(latest.join("audio_quality_report.csv")).unwrap();
    assert_eq!(csv.lines().count(), 1);
    assert!(csv.starts_with("质量分,"));
    assert_eq!(fs::read_to_string(user_file).unwrap(), "existing user data");
    let cache: Value =
        serde_json::from_slice(&fs::read(root.path().join(".audio-quality/cache.json")).unwrap())
            .unwrap();
    assert!(cache["entries"].as_object().unwrap().is_empty());
}

#[test]
fn concurrent_scans_publish_consistent_batches() {
    let (ffmpeg, _) = tools();
    let root = TempDir::new().unwrap();
    tone(&ffmpeg, &root.path().join("track.wav"));
    let scans: Vec<_> = ["archive", "broadcast"]
        .into_iter()
        .map(|profile| {
            Command::new(env!("CARGO_BIN_EXE_AudioQuality-rs"))
                .arg(root.path())
                .args(["--profile", profile, "--jsonl"])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for child in scans {
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    let workspace = root.path().join(".audio-quality");
    let manifest: Value =
        serde_json::from_slice(&fs::read(workspace.join("latest.json")).unwrap()).unwrap();
    let current = report_dir(root.path());
    let mut profiles = Vec::new();
    for entry in fs::read_dir(&workspace).unwrap() {
        let batch = entry.unwrap().path();
        if !batch.is_dir() {
            continue;
        }
        assert!(batch.join("analysis_data.json").is_file());
        assert!(batch.join("audio_quality_report.csv").is_file());
        let jsonl = fs::read_to_string(batch.join("audio_quality_report.jsonl")).unwrap();
        let report: Value = serde_json::from_str(&jsonl).unwrap();
        if batch == current {
            assert_eq!(manifest["profile"], report["profile"]);
        }
        profiles.push(report["profile"].as_str().unwrap().to_owned());
    }
    profiles.sort();
    assert_eq!(profiles, ["archive", "broadcast"]);
}

#[test]
fn timed_command_with_inherited_pipes_is_bounded() {
    let (ffmpeg, _) = tools();
    let root = TempDir::new().unwrap();
    tone(&ffmpeg, &root.path().join("track.wav"));
    let wrappers = TempDir::new().unwrap();
    symlink(ffmpeg, wrappers.path().join("ffmpeg")).unwrap();
    let probe = wrappers.path().join("ffprobe");
    fs::write(&probe, "#!/bin/sh\n/bin/sleep 8 &\nexit 0\n").unwrap();
    fs::set_permissions(&probe, fs::Permissions::from_mode(0o755)).unwrap();

    let start = Instant::now();
    let output = scan(
        root.path(),
        Some(wrappers.path()),
        &["--ffmpeg-timeout-seconds", "2"],
    );
    assert!(start.elapsed() < Duration::from_secs(6), "{output:?}");
    assert!(!output.status.success());
    let record = &metrics(root.path())[0];
    assert!(record["errorCodes"]
        .as_array()
        .unwrap()
        .contains(&Value::from("E_TIMEOUT")));
    assert!(record["stageFailures"][0]["detail"]
        .as_str()
        .unwrap()
        .contains("超时"));
}

#[test]
fn interactive_mode_exits_when_input_closes() {
    use std::io::Write;

    for input in [b"".as_slice(), b"1\n".as_slice()] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_AudioQuality-rs"))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("interactive mode ignored EOF");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
