# FFmpeg/ffprobe 指标提取

`src/analyzer/ffmpeg.rs` 先用 ffprobe 找到首个音轨。FFmpeg 滤镜图显式绑定 `[0:a:0]`，同时计算 ebur128 响度、样本峰值和 RMS、高通 RMS、超采样真峰值，以及供 Rust 分析的 64 位 PCM。正常冷扫每个文件最多执行一次 ffprobe 和一次 FFmpeg 解码。两者通过 `fd:` 读取同一打开的文件。

ffprobe 读取首轨编码、采样率、声道数、时长及码率。容器级时长和码率只在容器只有一个流时作为探测后备。解码成功后，报告的时长以首轨解码样本数为准。检测到首轨解码参数变化会将测量标记为失败。

## 测量字段

- `lra` 和 `integratedLoudnessLufs` 来自 ebur128 帧元数据。缺少有效门控窗口时留空。`truePeakDbtp` 从超采样波形的峰值估算，并保留原始样本峰值作为下界。
- `peakAmplitudeDb` 和 `overallRmsDb` 来自 astats 总体统计。
- `rmsDbAbove16k/18k/20k` 保留高通滤波测量。滤波过渡带会贡献能量。达到 Nyquist 频率的高通阶段标记为 `notApplicable`。
- `spectrum` 报告抽样 FFT 的相对频带功率、稳定断崖、窗口覆盖率及连续满幅平顶次数。`sampledWindows` 统计计算过 FFT 的窗口，`analyzedWindows` 统计其中有效的非静音窗口。参见 [评分逻辑](SCORING_LOGIC.md)。
- 测得的负无穷电平用 `-200` dB 表示。无法提取或不适用的字段为 `null`。

外部进程共享并发上限，执行和管道读取使用同一截止时间。Unix 上超时会终止子进程组。stderr 保留最后 64 KiB，PCM 通过有界缓冲读取。缺少 ffprobe 时，仍尝试首轨响度和样本统计。缓存按工具标识、提取版本及阶段状态重试缺失指标。
