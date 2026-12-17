#![cfg(unix)]

use serde_json::Value;
use std::fs;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn tools() -> Option<(PathBuf, PathBuf)> {
    match (which::which("ffmpeg"), which::which("ffprobe")) {
        (Ok(ffmpeg), Ok(ffprobe)) => Some((ffmpeg, ffprobe)),
        _ => {
            eprintln!("跳过音频夹具测试：需要 ffmpeg 和 ffprobe");
            None
        }
    }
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

fn metrics(directory: &Path) -> Vec<Value> {
    serde_json::from_slice(&fs::read(directory.join("analysis_data.json")).unwrap()).unwrap()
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
    let Some((ffmpeg, _)) = tools() else { return };
    let root = TempDir::new().unwrap();
    let stereo = root.path().join("first.wav");
    let multi = root.path().join("multi.m4a");
    tone(&ffmpeg, &stereo);

    render(
        &ffmpeg,
        &[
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
    let Some((ffmpeg, ffprobe)) = tools() else {
        return;
    };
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

    let cache = root.path().join(".audio_quality_cache.json");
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
    let Some((ffmpeg, _)) = tools() else { return };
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

    let jsonl = fs::read_to_string(root.path().join("audio_quality_report.jsonl")).unwrap();
    assert_eq!(jsonl.lines().count(), records.len());
    assert!(jsonl
        .lines()
        .all(|line| line.matches("\"filePath\"").count() == 1));
    let sarif: Value = serde_json::from_slice(
        &fs::read(root.path().join("audio_quality_report.sarif.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        sarif["runs"][0]["results"].as_array().unwrap().len(),
        records.len()
    );
}

#[test]
fn silent_low_sample_rate_is_complete_and_cacheable() {
    let Some((ffmpeg, _)) = tools() else { return };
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
    assert_eq!(data["spectrum"]["analyzedWindows"], 0);
    assert!(data["spectrum"]["relativeEnergyAbove16kDb"].is_null());
    let second = scan(root.path(), None, &[]);
    assert!(second.status.success(), "{second:?}");
    assert_eq!(metrics(root.path())[0]["cacheHit"], true);
}
