# turso_sdk_kit — provenance

`vendor/turso_sdk_kit` is a copy of the **turso_sdk_kit** crate, the C ABI
layer of Turso (an SQLite-compatible database in Rust), reached through
`[patch.crates-io]` in the workspace manifest rather than as a workspace member.

| | |
|---|---|
| Upstream | <https://github.com/tursodatabase/turso> (`sdk-kit/`) |
| Version | `0.8.4` (crates.io), commit `72eafab83fee6ad5876657c5861b1fc9e5a39ec1` |
| Author | the Turso authors |
| Licence | MIT |

`LICENSE.md` is upstream's own file from the repository root at that commit
(the published crate carries none), copied unchanged. MIT is inbound-compatible
with this workspace's GPL-3.0-or-later.

## Why it is here

Nothing in sdroxide uses Turso directly. Voice NR (`sdroxide-voili`) runs on
burn, whose cubecl backend persists its autotune results through
`cubecl-environment`'s `persistence` feature — on by default in
`cubecl-runtime`, and enabled by too many of burn's own dependency edges to
switch off from here. That feature pulls in `turso`, and `turso` pulls in
`turso_sdk_kit`.

On Windows, `build.rs` compiles a version resource for the crate's own DLL.
The release builds the `x86_64-pc-windows-gnu` target with MSYS2's MinGW, so
that goes through GNU windres, which passes the input path on to its
preprocessor in a command line it re-parses with backslash as an escape:
`D:\a\sdroxide\...\out\turso_sdk_kit_version.rc` reached cc1 as
`D:asdroxide...outturso_sdk_kit_version.rc`, and the build script panicked.
The Windows release failed from the first run that built Voice NR into the
standard build (2026-11-30).

## What is patched

`build.rs`, in three places, each marked `// sdroxide:`.

- On the GNU path, the `.rc` and `.res` paths are handed to windres with
  forward slashes, which every MinGW tool accepts.
- A non-zero exit from the resource compiler prints a cargo warning and skips
  the resource instead of panicking. It is version information for
  `turso_sdk_kit.dll`, which sdroxide never ships, so it is not worth a failed
  release if some other windres misreads its arguments.
- The small `forward_slashes` helper those use.

`Cargo.toml` is the published (normalised) manifest with one table appended,
`[lints.cargo] unused_dependencies = "allow"`: a crate reached through
`[patch.crates-io]` is built as a path dependency, which does not get the
`--cap-lints allow` a registry dependency does, and three of upstream's
dependencies (`env_logger`, `tracing-appender`, and `bindgen`, which only
`bindgen.sh` uses) would otherwise warn on every build of this workspace.

The MSVC branch, the resource script and everything under `src/` are upstream's,
unchanged. The published crate's `Cargo.lock`, `Cargo.toml.orig` and
`.cargo_vcs_info.json` are left out.

## Updating

When `Cargo.lock` moves to a newer `turso_sdk_kit`, check whether its
`build.rs` still hands windres a backslashed path. If it does, copy the new
crate over this one and carry the three `// sdroxide:` changes across. If it no
longer does, delete this directory and the `[patch.crates-io]` entry. A newer
`turso` that needs a newer `turso_sdk_kit` does not fail against this copy:
cargo warns that the patch went unused and takes the registry crate, build
script and all, so that warning is the reminder.
