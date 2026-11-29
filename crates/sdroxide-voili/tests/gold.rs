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
    let dir = std::env::var("VOILI_DIR").expect("VOILI_DIR: directory of the Python export and gold");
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
    for name in ["edges", "decoder.scale", "decoder.shift", "cfg.vorschau_wahl", "cfg.attention_fenster", "cfg.koepfe"] {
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
