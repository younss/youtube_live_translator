//! Homme ou femme ? Un petit réseau (ECAPA-TDNN, 16 Mo) écoute chaque réplique transcrite. Sert
//! aux accords de la traduction locale en arabe, que ni le turc ni l'anglais ne marquent.
//!
//! La hauteur de la voix ne suffit pas : une actrice qui parle bas descend aussi grave qu'un
//! acteur, et un acteur qui crie monte aussi haut qu'une actrice.

use std::f32::consts::TAU;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use tract_onnx::pb::{GraphProto, TensorProto};
use tract_onnx::prelude::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Sex {
    Female,
    Male,
}

const FILE: &str = "voice-gender-ecapa-int8.onnx";
/// JaesungHuh/voice-gender-classifier (MIT), converti ; version figée.
const URL: &str = "https://huggingface.co/anhnq1130/voice-gender-ecapa-int8-onnx/resolve/4311066b4285d9571da4cefb667c9703a2f0ff82/gender_ecapa_int8.onnx";
const SIZE: usize = 15_798_486;

const RATE: usize = 16_000;
/// Plus court, la voix n'est pas reconnaissable ; plus long n'apporte rien et coûte du temps.
const SHORTEST: usize = RATE / 4;
const LONGEST: usize = 5 * RATE;
/// Écart minimal entre les deux scores pour se prononcer.
const MARGIN: f32 = 1.0;

pub fn model_path(models_dir: &Path) -> PathBuf {
    models_dir.join(FILE)
}

/// Télécharge le modèle une seule fois.
pub async fn ensure_model(models_dir: &Path) -> Result<()> {
    let path = model_path(models_dir);
    if path.is_file() {
        return Ok(());
    }
    tokio::fs::create_dir_all(models_dir).await?;
    let data = reqwest::get(URL).await?.error_for_status().context("téléchargement du modèle de voix")?.bytes().await?;
    if data.len() != SIZE {
        bail!("modèle de voix incomplet");
    }
    let tmp = path.with_extension("part");
    tokio::fs::write(&tmp, &data).await?;
    tokio::fs::rename(&tmp, &path).await?;
    Ok(())
}

type Plan = SimplePlan<TypedFact, Box<dyn TypedOp>, Graph<TypedFact, Box<dyn TypedOp>>>;

/// Le réseau chargé (~60 Mo), le temps d'une transcription.
pub struct Ear {
    plan: Plan,
    mel: Vec<Vec<(usize, f32)>>,
}

impl Ear {
    pub fn open(path: &Path) -> Result<Self> {
        let onnx = tract_onnx::onnx();
        let mut proto = onnx.proto_model_for_path(path)?;
        unpack(proto.graph.as_mut().ok_or_else(|| anyhow!("modèle de voix vide"))?)?;
        let model = onnx.model_for_proto_model(&proto)?;
        let time = model.symbols.sym("T");
        let fact = f32::fact([1.to_dim(), (BANDS as i64).to_dim(), time.to_dim()]);
        let plan = model.with_input_fact(0, fact.into())?.into_optimized()?.into_runnable()?;
        Ok(Self { plan, mel: mel_filters() })
    }

    /// Voix de chaque extrait (16 kHz mono) ; `None` dans le doute.
    pub fn sexes(&self, clips: &[&[f32]]) -> Vec<Option<Sex>> {
        let threads = std::thread::available_parallelism().map_or(2, |n| n.get() / 2).clamp(1, 6);
        let mut out = vec![None; clips.len()];
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|s| {
            let work = || {
                let mut found = Vec::new();
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(clip) = clips.get(i) else { return found };
                    found.push((i, self.score(clip).ok().flatten()));
                }
            };
            let handles: Vec<_> = (0..threads.min(clips.len())).map(|_| s.spawn(work)).collect();
            for (i, score) in handles.into_iter().filter_map(|h| h.join().ok()).flatten() {
                out[i] = score.filter(|v: &f32| v.abs() > MARGIN).map(|v| if v > 0.0 { Sex::Female } else { Sex::Male });
            }
        });
        out
    }

    /// Positif pour une femme, négatif pour un homme.
    fn score(&self, clip: &[f32]) -> Result<Option<f32>> {
        let clip = &clip[..clip.len().min(LONGEST)];
        let energy = clip.iter().map(|v| v * v).sum::<f32>() / clip.len().max(1) as f32;
        if clip.len() < SHORTEST || energy < 1e-6 {
            return Ok(None);
        }
        let (features, frames) = log_mel(clip, &self.mel);
        let input = tract_ndarray::Array3::from_shape_vec((1, BANDS, frames), features)?.into_tensor();
        let out = self.plan.run(tvec!(input.into()))?;
        let logits: Vec<f32> = out[0].to_array_view::<f32>()?.iter().copied().collect();
        Ok((logits.len() == 2).then(|| logits[1] - logits[0]))
    }
}

/// Remplace les poids compressés en 8 bits (`DequantizeLinear`) par leurs valeurs : tract
/// applique mal une échelle par canal, et le réseau répondrait n'importe quoi.
fn unpack(graph: &mut GraphProto) -> Result<()> {
    let floats = |t: &TensorProto| -> Vec<f32> {
        if t.raw_data.is_empty() {
            return t.float_data.clone();
        }
        t.raw_data.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
    };
    for node in std::mem::take(&mut graph.node) {
        if node.op_type != "DequantizeLinear" {
            graph.node.push(node);
            continue;
        }
        let get = |i: usize| node.input.get(i).and_then(|n| graph.initializer.iter().find(|t| &t.name == n));
        let (packed, scale) = get(0).zip(get(1)).ok_or_else(|| anyhow!("modèle de voix inattendu"))?;
        let scale = floats(scale);
        let axis = node.attribute.iter().find(|a| a.name == "axis").map_or(1, |a| a.i) as usize;
        let inner = packed.dims.iter().skip(axis + 1).product::<i64>() as usize;
        if scale.is_empty() || inner == 0 || packed.data_type != 3 {
            bail!("modèle de voix inattendu");
        }
        let mut plain = packed.clone();
        plain.name = node.output[0].clone();
        plain.data_type = 1; // f32
        plain.raw_data =
            packed.raw_data.iter().enumerate().flat_map(|(i, &b)| (b as i8 as f32 * scale[i / inner % scale.len()]).to_le_bytes()).collect();
        graph.initializer.push(plain);
    }
    Ok(())
}

// Spectre attendu par le réseau : fenêtres de 25 ms toutes les 10 ms, 80 bandes mel de 20 à
// 7600 Hz, logarithme, moyenne retirée par bande.
const FFT: usize = 512;
const WINDOW: usize = 400;
const HOP: usize = 160;
const BANDS: usize = 80;

/// Pour chaque bande : les raies du spectre qui y contribuent, et leur poids.
fn mel_filters() -> Vec<Vec<(usize, f32)>> {
    let mel = |hz: f32| 2595.0 * (1.0 + hz / 700.0).log10();
    let hz = |mel: f32| 700.0 * (10f32.powf(mel / 2595.0) - 1.0);
    let (low, high) = (mel(20.0), mel(7600.0));
    let edge = |i: usize| hz(low + (high - low) * i as f32 / (BANDS + 1) as f32);
    (0..BANDS)
        .map(|b| {
            let (from, peak, to) = (edge(b), edge(b + 1), edge(b + 2));
            (0..=FFT / 2)
                .filter_map(|k| {
                    let f = (k * RATE) as f32 / FFT as f32;
                    let w = ((f - from) / (peak - from)).min((to - f) / (to - peak));
                    (w > 0.0).then_some((k, w))
                })
                .collect()
        })
        .collect()
}

fn log_mel(pcm: &[f32], filters: &[Vec<(usize, f32)>]) -> (Vec<f32>, usize) {
    // Préaccentuation, puis bords en miroir.
    let x: Vec<f32> = (0..pcm.len()).map(|i| pcm[i] - 0.97 * if i == 0 { pcm[1] } else { pcm[i - 1] }).collect();
    let mirrored = |i: isize| {
        let last = x.len() as isize - 1;
        x[if i < 0 { -i } else if i > last { 2 * last - i } else { i } as usize]
    };
    let hamming: Vec<f32> = (0..WINDOW).map(|k| 0.54 - 0.46 * (TAU * k as f32 / WINDOW as f32).cos()).collect();
    let pad = (FFT - WINDOW) / 2;
    let frames = x.len() / HOP + 1;
    let mut out = vec![0.0; BANDS * frames];
    let mut frame = [0.0; FFT];
    for t in 0..frames {
        for (k, w) in hamming.iter().enumerate() {
            frame[pad + k] = w * mirrored((t * HOP + pad + k) as isize - (FFT / 2) as isize);
        }
        let power = power_spectrum(&frame);
        for (b, filter) in filters.iter().enumerate() {
            out[b * frames + t] = (filter.iter().map(|&(k, w)| w * power[k]).sum::<f32>() + 1e-6).ln();
        }
    }
    for band in out.chunks_mut(frames) {
        let mean = band.iter().sum::<f32>() / frames as f32;
        band.iter_mut().for_each(|v| *v -= mean);
    }
    (out, frames)
}

/// Transformée de Fourier rapide (base 2).
fn power_spectrum(frame: &[f32; FFT]) -> Vec<f32> {
    let (mut re, mut im) = ([0.0f32; FFT], [0.0f32; FFT]);
    for (i, v) in frame.iter().enumerate() {
        re[i.reverse_bits() >> (usize::BITS - FFT.trailing_zeros())] = *v;
    }
    let mut len = 2;
    while len <= FFT {
        for k in 0..len / 2 {
            let (sin, cos) = (-TAU * k as f32 / len as f32).sin_cos();
            for a in (k..FFT).step_by(len) {
                let b = a + len / 2;
                let (r, i) = (re[b] * cos - im[b] * sin, re[b] * sin + im[b] * cos);
                (re[b], im[b]) = (re[a] - r, im[a] - i);
                (re[a], im[a]) = (re[a] + r, im[a] + i);
            }
        }
        len *= 2;
    }
    (0..=FFT / 2).map(|i| re[i] * re[i] + im[i] * im[i]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spectrum_peaks_at_the_tone() {
        let tone: Vec<f32> = (0..RATE).map(|i| (TAU * 1000.0 * i as f32 / RATE as f32).sin()).collect();
        let power = power_spectrum(tone[..FFT].try_into().unwrap());
        assert_eq!((0..power.len()).max_by(|&a, &b| power[a].total_cmp(&power[b])), Some(1000 * FFT / RATE));
        let (features, frames) = log_mel(&tone, &mel_filters());
        assert_eq!((features.len(), frames), (BANDS * 101, 101));
        // Moyenne nulle dans chaque bande.
        assert!(features.chunks(frames).all(|b| (b.iter().sum::<f32>() / frames as f32).abs() < 1e-3));
    }

    #[test]
    fn packed_weights_use_one_scale_per_channel() {
        let tensor = |name: &str, kind, dims: &[i64], raw: Vec<u8>| TensorProto {
            name: name.into(),
            data_type: kind,
            dims: dims.to_vec(),
            raw_data: raw,
            ..Default::default()
        };
        let mut graph = GraphProto::default();
        graph.initializer.push(tensor("w", 3, &[2, 2], vec![1, 2, 3, 0xFF]));
        graph.initializer.push(tensor("s", 1, &[2], [0.5f32, 2.0].iter().flat_map(|v| v.to_le_bytes()).collect()));
        let mut node = tract_onnx::pb::NodeProto { op_type: "DequantizeLinear".into(), ..Default::default() };
        node.input = vec!["w".into(), "s".into()];
        node.output = vec!["out".into()];
        node.attribute.push(tract_onnx::pb::AttributeProto { name: "axis".into(), i: 0, ..Default::default() });
        graph.node.push(node);
        unpack(&mut graph).unwrap();
        assert!(graph.node.is_empty());
        let out: Vec<f32> = graph.initializer[2].raw_data.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
        assert_eq!(out, [0.5, 1.0, 6.0, -2.0]);
    }
}
