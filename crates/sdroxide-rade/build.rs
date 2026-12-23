//! Builds the vendored RADE C library (modem and vocoder) and generates raw
//! bindings for its two public headers, `rade_api.h` and `rade_speech.h`.
//!
//! `vendor/rade_c` is a git submodule, used unmodified. Its CMake downloads the
//! Opus release tarball (`opus-1.6.1.tar.gz`, from downloads.xiph.org), patches
//! it (`PatchOpus.cmake`) and builds it with the vocoder enabled
//! (`--enable-osce --enable-dred`). The release tarball ships `configure` and
//! the neural model, so neither autotools nor the model download is involved;
//! the first build needs network access, later builds reuse the `OUT_DIR` tree.
//!
//! Xiph has outages (one failed the Windows release on 2026-11-30), so
//! `SDROXIDE_OPUS_TARBALL` can name a copy fetched beforehand —
//! `packaging/fetch-opus.sh` does that, from a mirror first. It is handed to
//! rade_c as `OPUS_URL` with its pinned SHA-256, and nothing is downloaded.
//!
//! Upstream builds `librade` as a shared object. We want it static — a shared
//! library would have to be shipped and found next to the executable on three
//! platforms, each with its own rules. So a small generated wrapper project
//! adds a second target over *the same source list*, read back off upstream's
//! own target rather than copied, so it cannot drift when the submodule moves.

use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());

    let rade_c = manifest.join("../../vendor/rade_c");
    if !rade_c.join("src/rade_api.h").exists() {
        panic!(
            "vendored RADE sources are missing at {}\n\
             run: git submodule update --init --recursive",
            rade_c.display()
        );
    }
    let rade_c = rade_c.canonicalize().expect("canonicalize vendor/rade_c");

    let wrapper = write_wrapper_project(&out);

    // Always Release: the neural encoder/decoder is unusably slow unoptimized,
    // including under a plain `cargo build`.
    let mut config = cmake::Config::new(&wrapper);
    config
        .define("RADE_C_DIR", rade_c.to_string_lossy().as_ref())
        .profile("Release")
        .build_target("rade_static");
    if let Some(tarball) = opus_tarball() {
        config.define("OPUS_URL", &tarball);
        config.define("OPUS_URL_HASH", format!("SHA256={OPUS_SHA256}"));
    }
    let dst = config.build();

    let build = dst.join("build");
    // ExternalProject's default layout for rade_c's `build_opus` target, which
    // is configured BUILD_IN_SOURCE so its source and binary dirs coincide.
    let opus_src = build.join("build_opus-prefix/src/build_opus");
    let opus_lib_dir = opus_src.join(".libs");
    assert!(
        opus_lib_dir.is_dir(),
        "expected the Opus build at {} — did rade_c's ExternalProject change layout?",
        opus_lib_dir.display()
    );

    println!("cargo:rustc-link-search=native={}", build.display());
    println!("cargo:rustc-link-lib=static=rade_static");
    println!("cargo:rustc-link-search=native={}", opus_lib_dir.display());
    println!("cargo:rustc-link-lib=static=opus");
    println!("cargo:rustc-link-lib=dylib=m");
    // Opus's use of MinGW's _FORTIFY_SOURCE string functions, as rade_c's own
    // tools link it (RADE_EXE_OPUS_LIBS).
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rustc-link-lib=dylib=ssp");
    }

    // Both public headers stand alone — no Opus, none of rade's internals —
    // and `struct rade` is opaque in them, so bindgen sees exactly the API.
    bindgen::Builder::default()
        .header(rade_c.join("src/rade_api.h").to_string_lossy())
        .header(rade_c.join("src/rade_speech.h").to_string_lossy())
        .allowlist_function("rade_.*")
        .allowlist_type("RADE_COMP")
        .allowlist_var("RADE_.*")
        .layout_tests(false)
        .derive_debug(false)
        .generate()
        .expect("bindgen rade_api.h + rade_speech.h")
        .write_to_file(out.join("bindings.rs"))
        .expect("write bindings.rs");

    println!("cargo:rerun-if-changed={}", rade_c.join("src").display());
    println!("cargo:rerun-if-changed={}", rade_c.join("cmake").display());
    println!("cargo:rerun-if-env-changed=SDROXIDE_OPUS_TARBALL");
}

/// SHA-256 of `opus-1.6.1.tar.gz`, the release rade_c v2.0.0 builds
/// (`RADE_OPUS_SHA256` in `vendor/rade_c/cmake/BuildOpus.cmake`). Keep it, and
/// `packaging/fetch-opus.sh`, in step when the submodule moves.
const OPUS_SHA256: &str = "6ffcb593207be92584df15b32466ed64bbec99109f007c82205f0194572411a1";

/// The Opus release tarball `SDROXIDE_OPUS_TARBALL` names, if it is set, as a
/// path CMake can take: forward slashes, which MSYS make and the MinGW tools all
/// read. Set but unusable is an error rather than a quiet fall back to the
/// download, since whoever set it meant the build not to depend on Xiph.
fn opus_tarball() -> Option<String> {
    let path = PathBuf::from(std::env::var_os("SDROXIDE_OPUS_TARBALL").filter(|v| !v.is_empty())?);
    assert!(path.is_file(), "SDROXIDE_OPUS_TARBALL={} does not exist", path.display());
    Some(path.to_string_lossy().replace('\\', "/"))
}

/// Generate the wrapper CMake project into `OUT_DIR` and return its path.
///
/// It mirrors rade_c's own top-level `CMakeLists.txt` (include `BuildOpus`,
/// then add `src`) and adds one static target built from upstream's own source
/// list. `BuildOpus.cmake` finds `PatchOpus.cmake` next to itself, so nothing
/// has to be copied in. On Windows the C sources are copied into the build tree
/// — see the comment in the generated file.
fn write_wrapper_project(out: &std::path::Path) -> PathBuf {
    let wrapper = out.join("wrapper");
    std::fs::create_dir_all(&wrapper).expect("create wrapper dir");
    std::fs::write(
        wrapper.join("CMakeLists.txt"),
        r#"# Generated by sdroxide-rade/build.rs — do not edit.
cmake_minimum_required(VERSION 3.16)
project(sdroxide_rade C)
set(CMAKE_C_STANDARD 11)
set(CMAKE_POSITION_INDEPENDENT_CODE ON)

# What rade_c's top level sets up before `add_subdirectory(src)`: the API
# version (read off rade_api.c, which its package files carry) and the GNU
# install directories its install rules name. We never install, but the rules
# are still evaluated at configure time.
file(STRINGS ${RADE_C_DIR}/src/rade_api.c RADE_VERSION_LINES REGEX "^#define VERSION(_MINOR)? ")
string(REGEX REPLACE ".*#define VERSION +([0-9]+).*" "\\1" RADE_VERSION_MAJOR "${RADE_VERSION_LINES}")
string(REGEX REPLACE ".*#define VERSION_MINOR +([0-9]+).*" "\\1" RADE_VERSION_MINOR "${RADE_VERSION_LINES}")
set(RADE_VERSION "${RADE_VERSION_MAJOR}.${RADE_VERSION_MINOR}")
include(GNUInstallDirs)

# Fetches and patches the FARGAN/LPCNet-enabled Opus, and defines the imported
# `opus` target plus its include directories for everything below.
include(${RADE_C_DIR}/cmake/BuildOpus.cmake)

# Upstream's own targets, unmodified. We never build its shared `rade`; we only
# borrow the source list of the object library it is made from (`rade` itself
# lists only `$<TARGET_OBJECTS:rade_objects>`).
add_subdirectory(${RADE_C_DIR}/src rade_c_src)

get_target_property(RADE_SOURCES rade_objects SOURCES)
get_target_property(RADE_SRC_DIR rade_objects SOURCE_DIR)

if(WIN32)
    # The windows-gnu build runs through MSYS make, whose makefile parser has
    # no notion of drive letters. For a source outside the build tree CMake
    # emits the rule line
    #     CMakeFiles/rade_static.dir/....obj: D:/.../rade_api.c
    # whose second colon makes it a malformed static pattern rule — make stops
    # with "target pattern contains no '%'". Compiling from copies inside the
    # binary directory keeps every path in the generated makefiles relative.
    set(RADE_COPY_DIR ${CMAKE_CURRENT_BINARY_DIR}/rade_src)
    set(RADE_ABS_SOURCES ${RADE_SOURCES})
    list(TRANSFORM RADE_ABS_SOURCES PREPEND "${RADE_SRC_DIR}/")
    file(GLOB RADE_HEADERS "${RADE_SRC_DIR}/*.h")
    file(COPY ${RADE_ABS_SOURCES} ${RADE_HEADERS} DESTINATION ${RADE_COPY_DIR})
    list(TRANSFORM RADE_SOURCES PREPEND "${RADE_COPY_DIR}/")
else()
    list(TRANSFORM RADE_SOURCES PREPEND "${RADE_SRC_DIR}/")
endif()

add_library(rade_static STATIC ${RADE_SOURCES})
# Upstream gives rade_speech.c Opus's SILK headers (for OSCE) as a source-file
# property, which is scoped to its own directory and so does not reach a
# target defined here; give them to the whole target instead.
target_include_directories(rade_static PRIVATE ${RADE_SRC_DIR} ${RADE_OPUS_SOURCE_DIR}/silk)
target_compile_definitions(rade_static PRIVATE IS_BUILDING_RADE_API=1)
target_link_libraries(rade_static opus m)
add_dependencies(rade_static opus)
"#,
    )
    .expect("write wrapper CMakeLists.txt");
    wrapper
}
