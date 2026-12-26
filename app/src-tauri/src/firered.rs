//! CPU inference for the pinned FireRed Stream-VAD (causal DFSMN, no lookahead).
//! The SHA check is part of the layout contract: never apply this fixed F32 tensor
//! layout to arbitrary GGUF files. See FireRedTeam/FireRedVAD, core/detect_model.py.
use openlysub_core::endpoint::{Vad, FRAME};
use sha2::{Digest, Sha256};
use std::path::Path;

pub const ID: &str = "firered-stream-vad";
pub const SILERO: &str = "silero-vad-v6.2.0";
const FILE: &str = "firered-stream-vad.gguf";
const SIZE: u64 = 2_275_328;
const SHA: &str = "e862745198423ecb263491fbeef126f4e1c0f8021a5d5d2eb30ee4f03a66dd29";
const HEADER: usize = 2912;
const WINDOW: usize = 400;
const SHIFT: usize = 160;
const WIDTH: usize = 128;
const ORDER: usize = 20;

struct Frontend {
    window: Vec<f32>,
    twiddle: Vec<(f32, f32)>,
    filters: Vec<Vec<(usize, f32)>>,
}

impl Frontend {
    fn new() -> Self {
        use std::f32::consts::TAU;
        let window = (0..WINDOW).map(|i| {
            let phase = TAU * i as f32 / (WINDOW-1) as f32;
            (0.5 - 0.5 * phase.cos()).powf(0.85)
        }).collect();
        let twiddle = (0..256).map(|i| (-TAU * i as f32 / 512.).sin_cos()).collect();
        let mel = |hz: f32| 1127. * (1. + hz / 700.).ln();
        let step = (mel(8000.) - mel(20.)) / 81.;
        let filters = (0..80).map(|i| {
            let center = mel(20.) + (i+1) as f32 * step;
            (0..256).filter_map(|j| {
                let weight = 1. - (mel(j as f32 * 31.25) - center).abs() / step;
                (weight > 0.).then_some((j, weight))
            }).collect()
        }).collect();
        Self { window, twiddle, filters }
    }

    // Kaldi 25 ms Povey window, 10 ms hop, 512-point power spectrum.
    fn extract(&self, pcm: &[f32], mean: &[f32], std: &[f32]) -> [f32; 80] {
        let dc = pcm.iter().sum::<f32>() / WINDOW as f32;
        let mut fft = [(0f32, 0f32); 512];
        let mut prev = pcm[0] - dc;
        for (i, &s) in pcm.iter().enumerate() {
            let x = s - dc;
            fft[i.reverse_bits() >> (usize::BITS-9)].0 = (x - 0.97 * prev) * self.window[i] * 32768.;
            prev = x;
        }
        for stage in 1..=9 {
            let n = 1 << stage;
            for block in fft.chunks_exact_mut(n) {
                for k in 0..n/2 {
                    let (s,c) = self.twiddle[k * (512/n)];
                    let (x,y) = block[k+n/2];
                    let (u,v) = (c*x-s*y, s*x+c*y);
                    let (a,b) = block[k];
                    block[k] = (a+u,b+v);
                    block[k+n/2] = (a-u,b-v);
                }
            }
        }
        std::array::from_fn(|i| {
            let energy = self.filters[i].iter().map(|&(j,w)| {
                let (r,t) = fft[j];
                (r*r+t*t)*w
            }).sum::<f32>();
            (energy.max(f32::EPSILON).ln() - mean[i]) / std[i]
        })
    }
}

struct Dense {
    bias: Vec<f32>,
    weights: Vec<f32>,
}

impl Dense {
    fn apply(&self, input: &[f32], output: &mut [f32], relu: bool) {
        for ((y, &b), row) in output.iter_mut().zip(&self.bias).zip(self.weights.chunks_exact(input.len())) {
            // Independent accumulators let the compiler vectorize the inner loop.
            let mut acc = [0.; 8];
            for (xs, ws) in input.chunks_exact(8).zip(row.chunks_exact(8)) {
                for j in 0..8 { acc[j] += xs[j]*ws[j]; }
            }
            let sum = b + acc.iter().sum::<f32>();
            *y = if relu { sum.max(0.) } else { sum };
        }
    }
}

struct Block {
    up: Dense,
    down: Dense,
    filter: Vec<f32>,
    history: Vec<f32>,
}

impl Block {
    fn forward(&mut self, input: &[f32], slot: usize, residual: bool) -> [f32; WIDTH] {
        let mut hidden = [0.; 256];
        let mut p = [0.; WIDTH];
        self.up.apply(input, &mut hidden, true);
        self.down.apply(&hidden, &mut p, !residual);
        self.history[slot*WIDTH..(slot+1)*WIDTH].copy_from_slice(&p);
        for lag in 0..ORDER {
            let start = ((slot+1+lag)%ORDER)*WIDTH;
            for i in 0..WIDTH {
                p[i] += self.history[start+i] * self.filter[i*ORDER+lag];
            }
        }
        if residual {
            for i in 0..WIDTH { p[i] += input[i]; }
        }
        p
    }
}

pub struct FireRed {
    front: Frontend,
    mean: Vec<f32>,
    std: Vec<f32>,
    blocks: Vec<Block>,
    hidden: Dense,
    out: Dense,
    pending: Vec<f32>,
    slot: usize,
}

impl FireRed {
    pub fn load(path: &Path) -> Result<Self, String> {
        use std::io::Read;
        let mut data = Vec::new();
        std::fs::File::open(path).and_then(|file| file.take(SIZE + 1).read_to_end(&mut data))
            .map_err(|e| e.to_string())?;
        let digest: String = Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect();
        if digest != SHA {
            return Err("unexpected FireRed Stream-VAD weights".into());
        }
        // GGUF payload, in tensor order. All tensors through out.bias are
        // contiguous, then out.weight starts on the next 32-byte boundary.
        let mut floats = data[HEADER..].chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap()));
        let mut take = |n| floats.by_ref().take(n).collect::<Vec<_>>();
        let mean = take(80);
        let std = take(80);
        let hidden = Dense { bias: take(256), weights: take(256*WIDTH) };
        let blocks = (0..8).map(|i| Block {
            up: Dense { bias: take(256), weights: take(256 * if i==0 {80} else {WIDTH}) },
            down: Dense { bias: if i==0 {take(WIDTH)} else {vec![0.; WIDTH]}, weights: take(WIDTH*256) },
            filter: take(WIDTH*ORDER),
            history: vec![0.; WIDTH*ORDER],
        }).collect();
        let bias = take(1);
        drop(take(7));
        let out = Dense { bias, weights: take(256) };
        debug_assert!(floats.next().is_none());
        Ok(Self { front: Frontend::new(), mean, std, blocks, hidden, out,
            pending: Vec::with_capacity(WINDOW+FRAME), slot: 0 })
    }

    fn score(&mut self) -> f32 {
        let f = self.front.extract(&self.pending[..WINDOW], &self.mean, &self.std);
        let mut x = self.blocks[0].forward(&f, self.slot, false);
        for block in &mut self.blocks[1..] { x = block.forward(&x, self.slot, true); }
        self.slot = (self.slot+1)%ORDER;
        let mut hidden = [0.; 256];
        let mut logit = [0.];
        self.hidden.apply(&x, &mut hidden, true);
        self.out.apply(&hidden, &mut logit, false);
        1. / (1. + (-logit[0]).exp())
    }
}

impl Vad for FireRed {
    fn probs(&mut self, pcm: &[f32]) -> Result<Vec<f32>, String> {
        let mut scores = Vec::with_capacity(pcm.len()/FRAME);
        for chunk in pcm.chunks_exact(FRAME) {
            self.pending.extend_from_slice(chunk);
            let mut sum = 0.;
            let mut count = 0;
            while self.pending.len() >= WINDOW {
                sum += self.score();
                count += 1;
                self.pending.drain(..SHIFT);
            }
            scores.push(sum / count as f32);
        }
        Ok(scores)
    }
}

pub fn session_vad(silero: &Path, fire: bool, cfg: &mut openlysub_core::endpoint::EndpointConfig,
                   fallback: impl FnOnce()) -> Result<Box<dyn Vad>, String> {
    if fire {
        match FireRed::load(&silero.with_file_name(FILE)) {
            Ok(model) => {
                cfg.min_speech_ms = cfg.min_speech_ms.max(96);
                return Ok(Box::new(model));
            }
            Err(e) => {
                log::warn!("FireRed unavailable ({e}), using Silero");
                fallback();
            }
        }
    }
    Ok(Box::new(crate::engine::Silero::load(&silero.to_string_lossy())?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use openlysub_core::{endpoint::EndpointConfig, registry::Registry, tier::Tier};

    #[test]
    fn registry_keeps_silero_and_pins_the_stream_layout() {
        let r = Registry::parse(include_str!("../../models.json")).unwrap();
        for tier in [Tier::Cpu, Tier::Low, Tier::Mid, Tier::High] {
            assert_eq!(r.defaults(tier).unwrap().vad, SILERO);
        }
        let m = r.get(ID).unwrap();
        assert_eq!(m.file, FILE);
        assert_eq!(m.sha256, SHA);
        assert_eq!(m.size, SIZE);
    }

    #[test]
    fn feature_window_removes_dc() {
        let f = Frontend::new();
        let bins = f.extract(&[0.5; WINDOW], &[0.; 80], &[1.; 80]);
        assert_eq!(bins, [f32::EPSILON.ln(); 80]);
    }

    #[test]
    #[ignore = "requires OPENLYSUB_SMOKE_ROOT with both VADs and animation.pcm"]
    fn streaming_batches_and_fallback() {
        let dir = std::path::PathBuf::from(std::env::var_os("OPENLYSUB_SMOKE_ROOT").unwrap());
        let silero = dir.join("ggml-silero-v6.2.0.bin");
        let input = std::fs::read(dir.join("animation.pcm")).unwrap();
        let pcm: Vec<_> = input.chunks_exact(2).map(|s| i16::from_le_bytes([s[0],s[1]]) as f32 / 32768.).collect();
        let pcm = &pcm[..pcm.len()/FRAME*FRAME];
        let mut expected = Vec::new();
        for min in [0, 64, 150] {
            let mut cfg = EndpointConfig { min_speech_ms: min, ..Default::default() };
            let mut v = session_vad(&silero, true, &mut cfg, || panic!("unexpected fallback")).unwrap();
            assert_eq!(cfg.min_speech_ms, min.max(96));
            let got: Vec<_> = pcm.chunks(if min == 0 { FRAME } else { 4*FRAME })
                .flat_map(|x| v.probs(x).unwrap()).collect();
            assert_eq!(got.len(), pcm.len()/FRAME);
            assert!(got.iter().any(|&x| x > 0.5));
            if expected.is_empty() { expected = got; } else { assert_eq!(got, expected); }
        }
        let scratch = dir.join(format!("fallback-{}",std::process::id()));
        std::fs::create_dir(&scratch).unwrap();
        let fallback = scratch.join("backup.bin");
        std::fs::copy(&silero, &fallback).unwrap();
        let mut cfg = EndpointConfig::default();
        let mut baseline = session_vad(&fallback, false, &mut cfg, || panic!()).unwrap();
        let regular = baseline.probs(&pcm[..4*FRAME]).unwrap();
        for corrupt in [false,true] {
            if corrupt { std::fs::write(scratch.join(FILE), vec![0;SIZE as usize]).unwrap(); }
            let mut notified = false;
            let mut actual = session_vad(&fallback, true, &mut cfg, || notified = true).unwrap();
            assert!(notified);
            assert_eq!(cfg.min_speech_ms, 0);
            assert_eq!(actual.probs(&pcm[..4*FRAME]).unwrap(), regular);
        }
        drop(baseline);
        std::fs::remove_file(fallback).unwrap();
        std::fs::remove_file(scratch.join(FILE)).unwrap();
        std::fs::remove_dir(scratch).unwrap();
    }
}
