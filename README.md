# AudioQuality-rs

Rust 音频质量分析器，基于 FFmpeg/FFprobe 执行指标提取、质量评分和报告输出。

## 功能

- 递归扫描常见音频格式（wav/mp3/m4a/flac/aac/ogg/opus/wma/aiff/alac）
- 固定分析首个音轨，探测后单次解码提取响度、峰值、RMS、相对频带能量和满幅平顶
- `ffprobe` 元数据：采样率、码率、声道、编码器、容器、时长
- 分别报告交付真峰值超限、重建过载风险、波形削波迹象和频谱断崖风险
- 安全模式（默认开启）：
  - 原子写入输出文件
  - 拒绝写入到符号链接路径（防止链接覆盖）
  - 外部命令超时保护
  - 外部命令并发限流
- 增量缓存默认开启。每次核验 SHA-256，复用已完成的提取阶段，重试失败和待执行阶段
- 输出格式：CSV、JSON（默认），可选 JSONL、SARIF

## 快速开始

```bash
cargo build --release
cargo run --release -- /path/to/music
```

交互模式：

```bash
cargo run --release
```

## CLI 参数

```bash
AudioQuality-rs [PATH] [OPTIONS]
```

常用选项：

- `--ffmpeg-timeout-seconds <N>` 每个外部命令超时秒数（默认 `90`）
- `--max-ffmpeg-processes <N>` 最大并发外部进程数（默认 CPU 核心数）
- `--unsafe-mode` 关闭安全模式（不推荐）
- `--no-cache` 关闭增量缓存
- `--jsonl` 额外生成 `audio_quality_report.jsonl`
- `--sarif` 额外生成 `audio_quality_report.sarif.json`
- `--profile <pop|broadcast|archive>` 评分档案（默认 `pop`，面向 A-pop/J-pop/K-pop）
  - `pop` 默认是宽松流行乐档案：约 `-9 LUFS` 目标、`+0.1 dBTP` 交付阈值

## 输出文件

默认输出（写入目标目录）：

- `audio_quality_report.csv`
- `analysis_data.json`
- `.audio_quality_cache.json`（缓存开启时）

可选输出：

- `audio_quality_report.jsonl`（使用 `--jsonl`）
- `audio_quality_report.sarif.json`（使用 `--sarif`）

## 评分说明（实现版）

综合分数范围 `0-99`（硬上限，永不满分），由多维得分叠加并结合额外扣分：

- `Compliance`：基于 `Integrated LUFS` + `True Peak dBTP`
- `Dynamics`：基于 `LRA`
- `Integrity`：基于关键字段完整性与错误码
- 默认 `pop` 档案以流媒体音乐为目标（A-pop/J-pop/K-pop），可切换 `broadcast/archive`
- 三个档案的 LRA 动态分在所有分段边界连续。低动态最高 89 分
- 频谱断崖作为复核提示独立报告

批量扫描汇总发现、成功、失败及遍历失败数。有失败时生成报告后返回非零退出码。详见 [评分逻辑](docs/SCORING_LOGIC.md)。

## 开发与测试

```bash
cargo fmt
cargo clippy --all-targets --all-features
cargo test
```

使用 PATH 中的 `ffmpeg` 和 `ffprobe` 运行音频夹具测试。
