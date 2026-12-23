//! Raw bindings to `rade_api.h` and `rade_speech.h`.
//!
//! Private by design: nothing here is re-exported. Every caller goes through
//! the safe wrappers in [`crate`], which own the lifetime rules and turn the C
//! return conventions into `Result`. `struct rade` and the vocoder handles are
//! opaque in the headers themselves, so nothing in Rust can depend on their
//! layout.

#![allow(non_upper_case_globals, non_camel_case_types, non_snake_case, dead_code)]

include!(concat!(env!("OUT_DIR"), "/bindings.rs"));
