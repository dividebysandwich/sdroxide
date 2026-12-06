# deep_filter — provenance

`vendor/deep_filter` is a copy of **libDF**, the Rust library of DeepFilterNet
(crate `deep_filter`, library `df`), reached as a path dependency of
`crates/sdroxide-dsp` rather than as a workspace member. It runs DFNR, the
DeepFilterNet3 noise reduction, through tract.

| | |
|---|---|
| Upstream | <https://github.com/Rikorose/DeepFilterNet>, directory `libDF/` |
| Version | `0.5.6`, tag `v0.5.6`, commit `978576aa8400552a4ce9730838c635aa30db5e61` |
| Author | Hendrik Schröter |
| Licence | MIT OR Apache-2.0 (code and model weights) |

`LICENSE`, `LICENSE-MIT` and `LICENSE-APACHE` are upstream's own files from
`libDF/`, copied unchanged. Both licences are inbound-compatible with this
workspace's GPL-3.0-or-later, so the built binary is GPL as before and
upstream's code stays under upstream's terms. Upstream's README puts the model
weights under the same two licences.

`models/DeepFilterNet3_onnx.tar.gz` is upstream's `models/DeepFilterNet3_onnx.tar.gz`
at the same commit, byte for byte. It is the model the `default-model` feature
embeds. The other models (DFN2, and the 36 MB DFN3 low-latency model behind
`default-model-ll`) are not carried, so that feature does not build here.

## What is changed

Everything under `src/` is upstream's v0.5.6 except:

- **`src/tract.rs`**: the two `include_bytes!` paths go from
  `../../models/` to `../models/`, because the model now sits beside the crate
  instead of a directory up. Three `m.symbol_table.sym("S")` become
  `m.symbols.sym("S")`, the field's name since tract 0.21.6. This is the same
  rename as upstream PR #685.

In `Cargo.toml`:

- `tract-core`, `tract-onnx`, `tract-pulse` and `tract-hir` go from `^0.19.4`
  to `^0.22.3`.
- `ndarray` goes from `^0.15` to `^0.16`, the version tract-data 0.22 uses, so
  that `DfTract::process`'s view types are tract's.
- `readme = "../README.md"` becomes `readme = false`, because that file is not
  carried.
- A `[lints.rust] warnings = "allow"` section is appended. A path dependency
  does not get the `--cap-lints allow` a git or registry one does, and
  upstream's v0.5.6 has a dozen warnings on current Rust.

Nothing else is edited. Code that only the `dataset`, `capi` and `bin`
features use is untouched and unbuilt.

## Why the copy exists

Every tract release that v0.5.6's `^0.19.4` can select has two advisories, both
triggered when a model is loaded:

- GHSA-x5mv-8wgw-29hg, `tract-nnef`: an integer overflow in the `.dat` tensor
  parser causes an out-of-bounds read. Fixed in 0.21.16, 0.22.2 and 0.23.1.
- GHSA-h668-6x6g-f8r5, `tract-onnx`: an unsanitised `external_data` location
  lets a model read any file. Fixed in 0.21.17, 0.22.3 and 0.23.2.

sdroxide only loads the model compiled into the binary, so neither could be
reached from outside. Moving off tract 0.19 is still the only way to clear the
advisories.

The upstream repository has no release after v0.5.6, and crates.io stops at
0.2.5 (the DFN2 era). Upstream `main` is on tract `^0.21.4`, which does not
help: every 0.21 release pins `half = "=2.4.1"`, which conflicts with the
`half ^2.5` that wgpu's naga needs. Tract 0.22 accepts `half >=2.4, <3`. It also
stays on ndarray 0.16, where 0.23 moves to 0.17 and renames the `Tensor` view
API (upstream PR #695), so 0.22 is the smallest change that builds.

## Verified

- The `dfnr` unit tests in `sdroxide-dsp` pass.
- Before and after on 11.4 s of real speech (the ALSA channel-test recordings)
  with pink noise added, at 48 kHz, through `DeepFilterNr`: tract 0.19.16 and
  0.22.6 agree to 130.9 dB. The largest sample difference is 1.8e-7, and
  processing time is the same.

## How to remove this

When upstream publishes a release (git tag or crates.io) on a tract that has
both fixes and accepts `half ^2.5`, delete `vendor/deep_filter`. Then point
the `df` dependency in `crates/sdroxide-dsp/Cargo.toml` back at that release,
match its `ndarray` to the one upstream uses, and drop `vendor/deep_filter`
from the workspace `exclude`.
