# tract-linalg — provenance

`vendor/tract-linalg` is a copy of the **tract-linalg** crate, the matrix
kernels under the `tract` inference engine that runs DeepFilterNet
(`vendor/deep_filter`). It is reached through `[patch.crates-io]` in the
workspace manifest rather than as a workspace member.

| | |
|---|---|
| Upstream | <https://github.com/sonos/tract> (`linalg/`) |
| Version | `0.22.6` (crates.io) |
| Author | Mathieu Poumeyrol `<kali@zoy.org>` and the tract contributors |
| Licence | MIT OR Apache-2.0 |

`LICENSE`, `LICENSE-MIT` and `LICENSE-APACHE` are upstream's own files, copied
unchanged. Both licences are inbound-compatible with this workspace's
GPL-3.0-or-later.

## What is patched

`has_amx()` in `src/arm64.rs` also asks macOS whether the chip has SME
(`hw.optional.arm.FEAT_SME`), through a small helper beside it, and answers no
if it does. The other declaration of `sysctlbyname` in that file gained its
return type so the two agree. Nothing else in the source is changed.

The manifest is the one cargo normalised for crates.io, without the tests, the
benches and their dev-dependencies, which are not copied, and with
`warnings = "allow"`, because a path dependency does not get the
`--cap-lints allow` a registry crate does.

## Why the patch exists

Upstream takes every Mac that is not a virtual machine to have AMX, Apple's
undocumented matrix unit. An Apple M6 has the documented SME instead and traps
the AMX instructions, so the first DeepFilterNet block ended the program with
SIGILL (issue #1050, upstream sonos/tract#3766). Without AMX, tract uses its
NEON kernels, which is also what a chip with both now gets; DeepFilterNet is
small enough for that not to matter.

## How to remove this

When a 0.22.x release of tract-linalg no longer uses AMX on a chip that traps
it (0.22.7 still does), delete `vendor/tract-linalg`, drop its line from
`[patch.crates-io]` and from the workspace `exclude`, and run
`cargo update -p tract-linalg`.
