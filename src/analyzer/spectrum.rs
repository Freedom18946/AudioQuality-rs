use std::io::{self, BufRead, BufReader, Read};

use rustfft::{num_complex::Complex, FftPlanner};

use super::metrics::SpectrumMetrics;

#[cfg(test)]
const WINDOW_SIZE: usize = 4096;
const CUTOFF_CANDIDATES: [u32; 21] = [
    12_000, 12_500, 13_000, 13_500, 14_000, 14_500, 15_000, 15_500, 16_000, 16_500, 17_000, 17_500,
    18_000, 18_500, 19_000, 19_500, 20_000, 20_500, 21_000, 21_500, 22_000,
];

/// 分析每个声道的满幅平顶。每隔约 250 ms 取 Hann 窗，按声道汇总 FFT 功率。
pub fn analyze_pcm(
    reader: impl Read,
    sample_rate: u32,
    channels: u32,
    positive_full_scale: f64,
) -> io::Result<SpectrumMetrics> {
    if sample_rate == 0 || !(1..=64).contains(&channels) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "PCM 参数无效"));
    }
    let mut reader = BufReader::with_capacity(64 * 1024, reader);
    let channels = channels as usize;
    let mut frame = vec![0; channels * size_of::<f64>()];
    let mut previous = vec![0.0; channels];
    let mut run_lengths = vec![0u8; channels];
    let mut plateau_runs = 0;
    let mut interval = 0;
    let mut offset = 0;
    let mut frames_read = 0u64;
    let window_size = (sample_rate as usize / 12)
        .clamp(256, 32_768)
        .next_power_of_two();
    let stride = (sample_rate as usize / 4).max(window_size);
    let mut window = vec![vec![Complex::default(); window_size]; channels];
    let hann: Vec<_> = (0..window_size)
        .map(|i| 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / window_size as f64).cos())
        .collect();
    let fft = FftPlanner::new().plan_fft_forward(window_size);
    let mut scratch = vec![Complex::default(); fft.get_inplace_scratch_len()];
    let mut power = vec![0.0; window_size / 2 + 1];
    let mut prefix = vec![0.0; power.len() + 1];
    let mut windows = 0;
    let mut sampled_windows = 0;
    let mut total_power = 0.0;
    let mut high_power = [0.0; 3];
    let mut cutoff_votes = [(0u64, 0.0_f64); CUTOFF_CANDIDATES.len()];
    let cutoffs = [16_000, 18_000, 20_000];
    let bin = |hz| (hz as usize * window_size).div_ceil(sample_rate as usize);

    while !reader.fill_buf()?.is_empty() {
        reader.read_exact(&mut frame)?;
        frames_read += 1;

        for (channel, bytes) in frame.as_chunks::<8>().0.iter().enumerate() {
            let sample = f64::from_le_bytes(*bytes);
            if !sample.is_finite() {
                io::copy(&mut reader, &mut io::sink())?;
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "PCM 包含非有限样本",
                ));
            }
            if sample == previous[channel] && (sample == positive_full_scale || sample == -1.0) {
                run_lengths[channel] = run_lengths[channel].saturating_add(1);
                plateau_runs += u64::from(run_lengths[channel] == 3);
            } else {
                run_lengths[channel] = 1;
            }
            previous[channel] = sample;

            if (offset..offset + window_size).contains(&interval) {
                let index = interval - offset;
                window[channel][index] = Complex::new(sample * hann[index], 0.0);
            }
        }

        interval += 1;
        if interval == offset + window_size {
            sampled_windows += 1;
            power.fill(0.0);
            for samples in &mut window {
                fft.process_with_scratch(samples, &mut scratch);
                for (sum, value) in power.iter_mut().zip(samples) {
                    *sum += value.norm_sqr();
                }
            }
            // DC 与 Nyquist 在单边功率谱中各只出现一次。
            power[0] *= 0.5;
            *power.last_mut().unwrap() *= 0.5;
            for (i, value) in power.iter().enumerate() {
                prefix[i + 1] = prefix[i] + value;
            }

            let total = *prefix.last().unwrap();
            if total.is_finite() && total > 0.0 {
                windows += 1;
                total_power += total;
                for (accumulated, cutoff) in high_power.iter_mut().zip(cutoffs) {
                    if cutoff * 2 < sample_rate {
                        *accumulated += power[bin(cutoff)..].iter().sum::<f64>();
                    }
                }
                for (votes, cutoff) in cutoff_votes.iter_mut().zip(CUTOFF_CANDIDATES) {
                    if (cutoff + 1_250) * 2 >= sample_rate {
                        break;
                    }
                    let band = |low, high| prefix[bin(high)] - prefix[bin(low)];
                    let lower = band(cutoff - 1_250, cutoff - 750);
                    let near = band(cutoff - 750, cutoff - 250);
                    let upper = band(cutoff + 250, cutoff + 1_250) / 2.0;
                    // 两个相邻低侧频带都应有信号，且高侧每 Hz 能量至少低 24 dB。
                    let reference = lower.min(near);
                    if reference >= total * 0.000_031_6 && upper <= reference * 0.003_98 {
                        votes.0 += 1;
                        votes.1 += reference / total;
                    }
                }
            }
        }
        if interval == stride {
            interval = 0;
            // Stagger the window so periodic material cannot always fall in gaps.
            offset = (offset + 7919) % (stride - window_size + 1);
        }
    }

    if frames_read == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "没有 PCM 样本",
        ));
    }

    let relative = |index: usize| {
        (cutoffs[index] * 2 < sample_rate && total_power > 0.0)
            .then(|| (10.0 * (high_power[index] / total_power).log10()).max(-200.0))
    };
    // 至少八个非静音窗口，并且至少 80% 的窗口重复出现同一断崖。
    let cutoff_risk_hz = cutoff_votes
        .into_iter()
        .zip(CUTOFF_CANDIDATES)
        .filter(|&((votes, _), _)| windows >= 8 && votes * 5 >= windows * 4)
        .max_by(|((votes_a, strength_a), _), ((votes_b, strength_b), _)| {
            votes_a
                .cmp(votes_b)
                .then_with(|| strength_a.total_cmp(strength_b))
        })
        .map(|(_, cutoff)| cutoff);
    Ok(SpectrumMetrics {
        relative_energy_above_16k_db: relative(0),
        relative_energy_above_18k_db: relative(1),
        relative_energy_above_20k_db: relative(2),
        cutoff_risk_hz,
        analyzed_windows: windows,
        sampled_windows,
        sampled_fraction: (sampled_windows as f64 * window_size as f64) / frames_read as f64,
        full_scale_plateau_runs: plateau_runs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn noise_frame(cutoff_hz: u32) -> Vec<Complex<f32>> {
        let mut bins = vec![Complex::default(); WINDOW_SIZE];
        let mut random = 42u32;
        for bin in 1..(WINDOW_SIZE / 2) {
            if bin * RATE as usize / WINDOW_SIZE < cutoff_hz as usize {
                random ^= random << 13;
                random ^= random >> 17;
                random ^= random << 5;
                let phase = (random as f32 / u32::MAX as f32) * std::f32::consts::TAU;
                bins[bin] = Complex::from_polar(1.0 / WINDOW_SIZE as f32, phase);
                bins[WINDOW_SIZE - bin] = bins[bin].conj();
            }
        }
        FftPlanner::new()
            .plan_fft_inverse(WINDOW_SIZE)
            .process(&mut bins);
        bins
    }

    fn clip_with_spectra(cutoffs: &[u32], gain: f32) -> SpectrumMetrics {
        let pcm: Vec<_> = cutoffs
            .iter()
            .flat_map(|&cutoff| {
                noise_frame(cutoff)
                    .into_iter()
                    .cycle()
                    .take(RATE as usize / 4)
                    .flat_map(move |sample| f64::from(sample.re * gain).to_le_bytes())
            })
            .collect();
        analyze_pcm(pcm.as_slice(), RATE, 1, 1.0).unwrap()
    }

    #[test]
    fn spectrum_requires_stable_cutoff_and_survives_gain_change() {
        let cut = clip_with_spectra(&[18_000; 12], 1.0);
        let quieter = clip_with_spectra(&[18_000; 12], 10.0_f32.powf(-2.0 / 20.0));
        assert_eq!(cut.analyzed_windows, 12);
        assert_eq!(cut.cutoff_risk_hz, Some(18_000));
        assert_eq!(quieter.cutoff_risk_hz, cut.cutoff_risk_hz);
        assert!(
            (cut.relative_energy_above_16k_db.unwrap()
                - quieter.relative_energy_above_16k_db.unwrap())
            .abs()
                < 0.001
        );
        assert!(cut.relative_energy_above_20k_db.unwrap() < -90.0);

        let broadband = clip_with_spectra(&[24_000; 12], 0.01);
        assert!(broadband.cutoff_risk_hz.is_none());
        let unstable = clip_with_spectra(&[18_000, 24_000].repeat(6), 1.0);
        assert!(unstable.cutoff_risk_hz.is_none());
    }

    #[test]
    fn waveform_counts_plateaus_per_channel_at_integer_full_scale() {
        let rail = 32767.0_f64 / 32768.0;
        let frames = [
            [rail, 0.995],
            [rail, 0.995],
            [rail, 0.995],
            [rail, -1.0],
            [0.0, -1.0],
            [0.0, -1.0],
            [rail, -1.0],
            [rail, -1.0],
        ];
        let pcm: Vec<_> = frames
            .into_iter()
            .flatten()
            .flat_map(f64::to_le_bytes)
            .collect();
        let report = analyze_pcm(pcm.as_slice(), RATE, 2, rail).unwrap();
        assert_eq!(report.full_scale_plateau_runs, 2);
        assert_eq!(report.analyzed_windows, 0);
    }
}
