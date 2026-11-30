//! Checks against files that are not in the repository (Inworld's checkpoint and
//! the PyTorch gold export), so they are ignored by default:
//!
//! ```sh
//! VOILI_HF=…/denoiser_realtime.safetensors VOILI_DIR=~/voili-burn \
//!     cargo test -p sdroxide-voili --test gold -- --ignored --nocapture
//! ```
//!
//! `VOILI_DIR` holds `echtzeit.safetensors` (the Python export) and
//! `gold-echtzeit.safetensors` (PyTorch output of the same stream).

use sdroxide_voili::echtzeit::{Echtzeit, STUECK};
use sdroxide_voili::Roh;

fn paths() -> (String, String) {
    let hf = std::env::var("VOILI_HF").expect("VOILI_HF: path of denoiser_realtime.safetensors");
    let dir =
        std::env::var("VOILI_DIR").expect("VOILI_DIR: directory of the Python export and gold");
    (hf, dir)
}

fn max_abs(a: &[f32], b: &[f32]) -> f32 {
    assert_eq!(a.len(), b.len(), "lengths differ");
    a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0.0, f32::max)
}

/// What the loader derives from Inworld's checkpoint equals what the Python
/// export wrote: band edges, the decoder's scale and shift, the three config
/// values. CPU only.
#[test]
#[ignore]
fn the_checkpoint_loader_derives_what_the_export_wrote() {
    let (hf, dir) = paths();
    let ours = Roh::lade_hf(&hf).expect("checkpoint loads");
    let export = Roh::lade(&format!("{dir}/echtzeit.safetensors"));
    for name in [
        "edges",
        "decoder.scale",
        "decoder.shift",
        "cfg.vorschau_wahl",
        "cfg.attention_fenster",
        "cfg.koepfe",
    ] {
        let (a, b) = (ours.werte(name).1, export.werte(name).1);
        let d = max_abs(a, b);
        println!("{name}: {} values, max |Δ| {d:e}", a.len());
        assert!(d <= 1e-6, "{name} differs by {d}");
    }
}

/// The whole gold signal through the stream, loaded from Inworld's checkpoint,
/// against PyTorch: full band and with the 6 kHz limit. Needs a GPU.
#[test]
#[ignore]
fn the_stream_from_the_checkpoint_matches_pytorch() {
    let (hf, dir) = paths();
    let gold = Roh::lade(&format!("{dir}/gold-echtzeit.safetensors"));
    let dev = sdroxide_voili::geraet();
    let mut rt = Echtzeit::aus_roh(Roh::lade_hf(&hf).expect("checkpoint loads"), &dev, 2, None);
    let x = gold.werte("x").1.to_vec();
    let n = x.len() / STUECK;
    let y: Vec<f32> = (0..n).flat_map(|k| rt.schritt(&x[k * STUECK..(k + 1) * STUECK])).collect();
    let d = max_abs(&y, gold.werte("voll").1);
    println!("full band: {} samples, max |Δ| {d:e}", y.len());
    assert!(d < 1e-4, "full band differs by {d}");
    rt.zuruecksetzen();
    rt.setze_khz(6);
    let y: Vec<f32> = (0..n).flat_map(|k| rt.schritt(&x[k * STUECK..(k + 1) * STUECK])).collect();
    let d = max_abs(&y, gold.werte("voll_6").1);
    println!("6 kHz: max |Δ| {d:e}");
    assert!(d < 1e-4, "6 kHz differs by {d}");
}

/// The stream filter puts every isolated sample exactly [`LATENCY`] behind its
/// input: with no original mixed in, its output is PyTorch's 6 kHz stream
/// shifted by that delay. Waits for the model instead of passing the original,
/// so the GPU's pace does not matter. Needs a GPU.
#[test]
#[ignore]
fn the_stream_filter_is_pytorch_delayed_by_its_latency() {
    use sdroxide_voili::strom::{Strom, Zustand, LATENCY, MODEL_FILE};
    let (hf, dir) = paths();
    let gold = Roh::lade(&format!("{dir}/gold-echtzeit.safetensors"));
    let tmp = std::env::temp_dir().join(format!("voili-test-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let _ = std::fs::remove_file(tmp.join(MODEL_FILE));
    std::os::unix::fs::symlink(&hf, tmp.join(MODEL_FILE)).unwrap();
    let mut s = Strom::new(tmp.clone());
    s.warten = true;
    s.set_original(0.0);
    let t0 = std::time::Instant::now();
    while s.zustand() != Zustand::Bereit {
        assert!(!matches!(s.zustand(), Zustand::Fehler(_)), "{:?}", s.zustand());
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    println!("ready after {:.1} s", t0.elapsed().as_secs_f64());
    let x = gold.werte("x").1.to_vec();
    let mut y = x.clone();
    for chunk in y.chunks_mut(480) {
        s.process(chunk);
    }
    assert!(y[..LATENCY].iter().all(|v| *v == 0.0), "the delay line starts silent");
    let want = gold.werte("voll_6").1;
    let n = (y.len() - LATENCY).min(want.len());
    let d = max_abs(&y[LATENCY..LATENCY + n], &want[..n]);
    println!("{n} samples compared, max |Δ| {d:e}, underruns {}", s.unterlaeufe());
    assert!(d < 1e-4, "stream filter differs by {d}");
    let _ = std::fs::remove_dir_all(&tmp);
}

/// At the pace of real audio (480 samples every 10 ms) and without waiting,
/// how many steps the GPU misses. Prints, asserts only that most arrive.
#[test]
#[ignore]
fn at_real_pace_the_gpu_keeps_up() {
    use sdroxide_voili::strom::{Strom, Zustand, MODEL_FILE};
    let (hf, dir) = paths();
    let gold = Roh::lade(&format!("{dir}/gold-echtzeit.safetensors"));
    let tmp = std::env::temp_dir().join(format!("voili-pace-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let _ = std::fs::remove_file(tmp.join(MODEL_FILE));
    std::os::unix::fs::symlink(&hf, tmp.join(MODEL_FILE)).unwrap();
    let mut s = Strom::new(tmp.clone());
    while s.zustand() != Zustand::Bereit {
        assert!(!matches!(s.zustand(), Zustand::Fehler(_)), "{:?}", s.zustand());
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let x = gold.werte("x").1.to_vec();
    let start = std::time::Instant::now();
    let mut y = x.clone();
    for (i, chunk) in y.chunks_mut(480).enumerate() {
        let due = start + std::time::Duration::from_millis(10 * i as u64);
        if let Some(w) = due.checked_duration_since(std::time::Instant::now()) {
            std::thread::sleep(w);
        }
        s.process(chunk);
    }
    let steps = x.len() / 4800;
    println!("{steps} steps at real pace, {} missed", s.unterlaeufe());
    assert!(s.unterlaeufe() * 10 < steps as u64, "the GPU missed more than a tenth");
    let _ = std::fs::remove_dir_all(&tmp);
}

/// With original mixed in (Low: 20 %), the original is delayed exactly as much
/// as the voice: the output is 0.8 · PyTorch's stream + 0.2 · input, both
/// LATENCY behind. Needs a GPU.
#[test]
#[ignore]
fn the_original_share_is_delayed_like_the_voice() {
    use sdroxide_voili::strom::{Strom, Zustand, LATENCY, MODEL_FILE};
    let (hf, dir) = paths();
    let gold = Roh::lade(&format!("{dir}/gold-echtzeit.safetensors"));
    let tmp = std::env::temp_dir().join(format!("voili-mix-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let _ = std::fs::remove_file(tmp.join(MODEL_FILE));
    std::os::unix::fs::symlink(&hf, tmp.join(MODEL_FILE)).unwrap();
    let mut s = Strom::new(tmp.clone());
    s.warten = true;
    s.set_original(0.2);
    while s.zustand() != Zustand::Bereit {
        assert!(!matches!(s.zustand(), Zustand::Fehler(_)), "{:?}", s.zustand());
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let x = gold.werte("x").1.to_vec();
    let mut y = x.clone();
    for chunk in y.chunks_mut(480) {
        s.process(chunk);
    }
    let voice = gold.werte("voll_6").1;
    let n = (y.len() - LATENCY).min(voice.len());
    let want: Vec<f32> = (0..n).map(|j| 0.8 * voice[j] + 0.2 * x[j]).collect();
    let d = max_abs(&y[LATENCY..LATENCY + n], &want);
    println!("{n} samples, max |Δ| {d:e}");
    assert!(d < 1e-4, "mix differs by {d}");
    let _ = std::fs::remove_dir_all(&tmp);
}
