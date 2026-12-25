# AudioQuality-rs API 文档（当前实现）

## 核心数据结构

### FileMetrics

`src/analyzer/metrics.rs` 中的核心结果结构，包含：

- 基础字段包括 `filePath`、`fileUri`、`fileSizeBytes`、`processingTimeMs`
- ffmpeg 指标：`lra`、`integratedLoudnessLufs`、`truePeakDbtp`、`peakAmplitudeDb`、`overallRmsDb`、`rmsDbAbove16k/18k/20k`
- ffprobe 指标：`sampleRateHz`、`bitrateKbps`、`channels`、`codecName`、`containerFormat`、`durationSeconds`
- 缓存与审计字段包括 `cacheHit`、`contentSha256`、`errorCodes`、`stageFailures`、`extractionVersion`、`extractionStages`、`scanError`
- `spectrum` 包括相对频带能量、断崖复核频率、窗口采样覆盖率及满幅平顶次数

### QualityStatus

当前状态枚举：

- `Good`（质量良好）
- `Incomplete`（数据不完整）
- `InsufficientAudio`（有效响度数据不足）
- `Clipped`（波形削波迹象）
- `PeakDeliveryExceeded`（超交付真峰值阈值）
- `TruePeakRisk`（真峰值风险）
- `LoudnessOffTarget`（响度偏离目标）
- `SeverelyCompressed`（极低宏观动态）
- `LowDynamic`（低动态）
- `LowBitrate`（低码率）
- `LowSampleRate`（低采样率）
- `Mono`（单声道）

### QualityAnalysis

评分结果结构：

- `质量分` 在有效评分时为整数，测量不足时留空
- `状态`
- `备注`
- `profile`
- `confidence`
- `peakDeliveryExceeded`、`truePeakRisk`、`waveformClippingEvidence`
- `FileMetrics` 展平字段，含唯一的 `filePath`

## FFmpeg/FFprobe 处理 API

文件：`src/analyzer/ffmpeg.rs`

### ProcessingConfig

```rust
pub struct ProcessingConfig {
    pub ffmpeg_path: PathBuf,
    pub ffprobe_path: Option<PathBuf>,
    pub command_timeout: Duration,
    pub process_limiter: ProcessLimiter,
}
```

### ProcessLimiter

全局并发控制，限制外部进程总数，避免并发放大导致资源耗尽。

### process_file

```rust
pub fn process_file(file: &File, config: &ProcessingConfig, metrics: &mut FileMetrics)
```

行为：

- 先探测首个音轨，再运行一个 FFmpeg 滤镜图补齐缺少的指标
- 从同一打开的文件探测和解码，可保留兼容缓存中的已完成阶段
- 输出阶段状态及 `stageFailures`，并汇总 `errorCodes`

## 缓存 API

文件：`src/analyzer/cache.rs`

### AnalysisCache::load / save

- 读写 `.audio-quality/cache.json`，限制读取大小
- 缓存版本不匹配时自动忽略旧缓存

### fingerprint_file

```rust
pub fn fingerprint_file(file: &File, path: &Path, metadata: &Metadata) -> Result<FileFingerprint>
```

生成 `mtime + size + SHA-256` 指纹。

### AnalysisCache::lookup / upsert

- `lookup` 校验提取版本、可执行文件标识、阶段与字段，对完整结果标记 `cacheHit=true`
- `upsert` 返回条目是否变化，供调用方决定是否写盘

## 报告 API

文件：`src/analyzer/report.rs`

### ReportGenerator::new

```rust
pub fn new(safe_mode: bool) -> Self
```

### generate_csv_report

```rust
pub fn generate_csv_report<P: AsRef<Path>>(&self, analyses: &[QualityAnalysis], output_path: P) -> Result<()>
```

### generate_jsonl_report

```rust
pub fn generate_jsonl_report<P: AsRef<Path>>(&self, analyses: &[QualityAnalysis], output_path: P) -> Result<()>
```

### generate_sarif_report

```rust
pub fn generate_sarif_report<P: AsRef<Path>>(&self, analyses: &[QualityAnalysis], output_path: P) -> Result<()>
```

### display_summary

控制台打印状态分布、Top N、统计摘要（文件名经过终端控制字符清洗）。

## 安全写入 API

文件：`src/analyzer/safe_io.rs`

- `atomic_write(path, safe_mode, write)`
- `atomic_json(path, safe_mode, value)`

`ScanWorkspace` 管理工作区锁和批次发布。调用方通过 `.audio-quality/latest.json` 定位完整报告。
