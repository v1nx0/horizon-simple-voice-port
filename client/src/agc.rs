//! SVC's automatic gain control: SpeexDSP 1.2.1's `speex_compute_agc` (preprocess.c), as speex4j
//! runs it, ported to Rust.
//!
//! Copyright (C) 2003 Epic Games (written by Jean-Marc Valin), 2004-2006 Epic Games.
//! Redistribution and use in source and binary forms, with or without modification, are permitted
//! under the BSD-style license of SpeexDSP (see the SpeexDSP COPYING file).
//!
//! Differences from Speex, both deliberate:
//! - `Pframe` (Speex's speech probability from its own noise estimate) is RNNoise's speech
//!   probability, which SVC already computes for every frame.
//! - Speex applies the gain inside its denoiser's overlap-add, delaying the voice one frame (20 ms).
//!   Here the same gain crossfade (the squared window) is applied to the current frame, without the delay.

use realfft::{RealFftPlanner, RealToComplex};
use std::sync::Arc;

const LOUDNESS_EXP: f32 = 5.0;
const AMP_SCALE: f32 = 0.001;

pub struct Agc {
    n: usize,
    rate: f32,
    window: Vec<f32>,
    loudness_weight: Vec<f32>,
    fft: Arc<dyn RealToComplex<f32>>,
    inbuf: Vec<f32>,
    /// SVC's `SpeexManager.TARGET`: `dbSample(-5)`.
    agc_level: f32,
    loudness: f32,
    loudness_accum: f32,
    agc_gain: f32,
    max_gain: f32,
    init_max: f32,
    prev_loudness: f32,
    nb_adapt: u32,
}

impl Agc {
    /// `speex_preprocess_state_init(frame_size, sampling_rate)` with AGC on.
    pub fn new(frame_size: usize, sampling_rate: u32) -> Self {
        let n = frame_size;
        let rate = sampling_rate as f32;
        let loudness_weight = (0..n)
            .map(|i| {
                let ff = i as f32 * 0.5 * rate / n as f32;
                let w = (0.35 - 0.35 * ff / 16000.0 + 0.73 * (-0.5 * (ff - 3800.0) * (ff - 3800.0) / 9e5).exp()).max(0.01);
                w * w
            })
            .collect();
        Self {
            n,
            rate,
            window: conj_window(2 * n),
            loudness_weight,
            fft: RealFftPlanner::new().plan_fft_forward(2 * n),
            inbuf: vec![0.0; n],
            agc_level: (32768.0 * 10f32.powf(-5.0 / 20.0)).round(),
            loudness: 1e-15,
            // speex_alloc zeroes; state_init leaves it.
            loudness_accum: 0.0,
            agc_gain: 1.0,
            max_gain: 30.0,
            init_max: 1.0,
            prev_loudness: 1.0,
            nb_adapt: 0,
        }
    }

    /// One frame of samples in -1..1. `increment` is SVC's `setIncrement`: 12 dB/s on clear speech
    /// the user sends, else 0 (the gain may then only fall).
    pub fn process(&mut self, frame: &mut [f32], speech: f32, increment: f32) {
        let n = self.n;
        assert_eq!(frame.len(), n);
        // preprocess_analysis: the previous frame and this one, windowed, in 16-bit sample units.
        let mut buf: Vec<f32> = self.inbuf.iter().chain(frame.iter().map(|s| s * 32768.0).collect::<Vec<_>>().iter()).zip(&self.window).map(|(s, w)| s * w).collect();
        self.inbuf.iter_mut().zip(frame.iter()).for_each(|(b, s)| *b = s * 32768.0);
        let mut spectrum = self.fft.make_output_vec();
        if self.fft.process(&mut buf, &mut spectrum).is_err() {
            return;
        }
        // spx_fft scales by 1/(2N).
        let scale = 1.0 / (2 * n) as f32;
        let ps = |i: usize| (spectrum[i] * scale).norm_sqr();

        self.nb_adapt = (self.nb_adapt + 1).min(20000);
        let pframe = 0.1 + 0.899 * speech.clamp(0.0, 1.0);
        let max_increase_step = (0.11513 * increment * n as f32 / self.rate).exp();
        let max_decrease_step = (-0.11513 * 40.0 * n as f32 / self.rate).exp();

        // speex_compute_agc
        let mut loudness = 1.0f32;
        for i in 2..n {
            loudness += 2.0 * n as f32 * ps(i) * self.loudness_weight[i];
        }
        let loudness = loudness.sqrt();
        if pframe > 0.3 {
            let rate = 0.03 * pframe * pframe;
            self.loudness = (1.0 - rate) * self.loudness + rate * (AMP_SCALE * loudness).powf(LOUDNESS_EXP);
            self.loudness_accum = (1.0 - rate) * self.loudness_accum + rate;
            if self.init_max < self.max_gain && self.nb_adapt > 20 {
                self.init_max *= 1.0 + 0.1 * pframe * pframe;
            }
        }
        let mut target_gain = AMP_SCALE * self.agc_level * (self.loudness / (1e-4 + self.loudness_accum)).powf(-1.0 / LOUDNESS_EXP);
        let prev_gain = self.agc_gain;
        if (pframe > 0.5 && self.nb_adapt > 20) || target_gain < self.agc_gain {
            if target_gain > max_increase_step * self.agc_gain {
                target_gain = max_increase_step * self.agc_gain;
            }
            if target_gain < max_decrease_step * self.agc_gain && loudness < 10.0 * self.prev_loudness {
                target_gain = max_decrease_step * self.agc_gain;
            }
            target_gain = target_gain.min(self.max_gain).min(self.init_max);
            self.agc_gain = target_gain;
        }
        self.prev_loudness = loudness;

        // The overlap-add crossfade from the last gain to this one (the squared window sums to 1),
        // then Speex's peak limit: the gained frame stays under 28000.
        for (i, s) in frame.iter_mut().enumerate() {
            let fade_in = self.window[i] * self.window[i];
            *s *= prev_gain * (1.0 - fade_in) + self.agc_gain * fade_in;
        }
        let peak = frame.iter().fold(0f32, |m, s| m.max(s.abs())) * 32768.0;
        let damp = if peak > 28000.0 { 28000.0 / peak } else { 1.0 };
        frame.iter_mut().for_each(|s| *s = (*s * damp).clamp(-1.0, 1.0));
    }
}

/// SpeexDSP's `conj_window` (float build).
fn conj_window(len: usize) -> Vec<f32> {
    (0..len)
        .map(|i| {
            let mut x = 4.0 * i as f32 / len as f32;
            let mut inv = false;
            if x < 1.0 {
            } else if x < 2.0 {
                x = 2.0 - x;
                inv = true;
            } else if x < 3.0 {
                x -= 2.0;
                inv = true;
            } else {
                x = 2.0 - x + 2.0;
            }
            x *= 1.271903;
            let mut tmp = 0.5 - 0.5 * (0.5 * std::f32::consts::PI * x).cos();
            tmp *= tmp;
            if inv {
                tmp = 1.0 - tmp;
            }
            tmp.sqrt()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_is_power_complementary() {
        let w = conj_window(1920);
        for i in 0..960 {
            assert!((w[i] * w[i] + w[i + 960] * w[i + 960] - 1.0).abs() < 1e-3, "{i}");
        }
    }

    #[test]
    fn raises_quiet_speech_only_with_increment_and_lowers_loud() {
        let tone = |amp: f32| (0..960).map(|i| (i as f32 * 0.07).sin() * amp).collect::<Vec<f32>>();
        let mut agc = Agc::new(960, 48_000);
        let mut f = tone(0.01);
        agc.process(&mut f, 1.0, 0.0);
        assert!((f[100] - tone(0.01)[100]).abs() < 1e-6, "no increment, no rise");
        for _ in 0..300 {
            let mut f = tone(0.01);
            agc.process(&mut f, 1.0, 12.0);
        }
        let raised = agc.agc_gain;
        assert!(raised > 5.0, "{raised}");
        for _ in 0..50 {
            let mut f = tone(0.9);
            agc.process(&mut f, 1.0, 12.0);
            assert!(f.iter().all(|s| s.abs() <= 28000.0 / 32768.0 + 1e-3));
        }
        assert!(agc.agc_gain < raised / 4.0, "{} {raised}", agc.agc_gain);
    }
}
