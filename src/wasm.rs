//! Zero-overhead WebAssembly ABI for running Tiny 100% client-side in browsers.
//!
//! No `wasm-bindgen` runtime or external JS glue required — callers allocate an input buffer
//! with [`wasm_alloc`], invoke [`wasm_minify`] or [`wasm_heatmap`], and copy out the result
//! slice from `memory.buffer[wasm_result_ptr() .. wasm_result_ptr() + wasm_result_len()]`.

use std::cell::RefCell;

use serde::Deserialize;

use crate::codecs::ImageFormat;
use crate::{MinifyConfig, Preset, compare_image_bytes, minify_bytes_with_progress};

#[link(wasm_import_module = "env")]
unsafe extern "C" {
    /// Host callback imported from JS Web Worker (`env.js_on_progress`) to report
    /// live compression progress (`0..=100`, UTF-8 stage label).
    fn js_on_progress(pct: u32, stage_ptr: *const u8, stage_len: u32);
}

thread_local! {
    static RESULT_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

#[derive(Deserialize, Default)]
struct WasmMinifyOpts {
    preset: Option<String>,
    format: Option<String>,
    ultra: Option<bool>,
    min_ssim2: Option<f64>,
    max_butteraugli: Option<f64>,
}

/// Allocate `len` bytes in WASM linear memory for passing inputs from JS.
#[unsafe(no_mangle)]
pub extern "C" fn wasm_alloc(len: usize) -> *mut u8 {
    let mut buf = Vec::<u8>::with_capacity(len);
    let ptr = buf.as_mut_ptr();
    std::mem::forget(buf);
    ptr
}

/// Free a buffer previously allocated by [`wasm_alloc`].
///
/// # Safety
/// `ptr` and `len` must match a prior [`wasm_alloc`] call and must not be freed twice.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wasm_dealloc(ptr: *mut u8, len: usize) {
    if !ptr.is_null() && len > 0 {
        // SAFETY: Matches the Vec::with_capacity(len) allocation in wasm_alloc.
        let _ = unsafe { Vec::from_raw_parts(ptr, 0, len) };
    }
}

/// Pointer to the latest result payload (or UTF-8 error message if last call returned -1).
#[unsafe(no_mangle)]
pub extern "C" fn wasm_result_ptr() -> *const u8 {
    RESULT_BUF.with(|b| b.borrow().as_ptr())
}

/// Byte length of the latest result payload.
#[unsafe(no_mangle)]
pub extern "C" fn wasm_result_len() -> usize {
    RESULT_BUF.with(|b| b.borrow().len())
}

fn store_ok(json_bytes: &[u8], payload: &[u8]) -> i32 {
    RESULT_BUF.with(|cell| {
        let mut buf = cell.borrow_mut();
        buf.clear();
        buf.reserve(4 + json_bytes.len() + payload.len());
        buf.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        buf.extend_from_slice(json_bytes);
        buf.extend_from_slice(payload);
    });
    0
}

fn store_err(msg: &str) -> i32 {
    RESULT_BUF.with(|cell| {
        let mut buf = cell.borrow_mut();
        buf.clear();
        buf.extend_from_slice(msg.as_bytes());
    });
    -1
}

/// Minify an image in WASM.
///
/// - `in_ptr`, `in_len`: raw input PNG/JPEG/WebP bytes
/// - `opts_ptr`, `opts_len`: UTF-8 JSON options (`preset`, `format`, `ultra`, `min_ssim2`, `max_butteraugli`)
///
/// Returns `0` on success (result buffer = `[u32 json_len][MinifyResult JSON][output bytes]`),
/// or `-1` on error (result buffer = UTF-8 error message).
///
/// # Safety
/// Caller must pass valid pointers and lengths into WASM linear memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wasm_minify(
    in_ptr: *const u8,
    in_len: usize,
    opts_ptr: *const u8,
    opts_len: usize,
) -> i32 {
    // SAFETY: Caller passes slices inside WASM linear memory allocated via wasm_alloc.
    let input = unsafe { std::slice::from_raw_parts(in_ptr, in_len) };
    let opts_slice = if opts_ptr.is_null() || opts_len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(opts_ptr, opts_len) }
    };

    let parsed: WasmMinifyOpts = if opts_slice.is_empty() {
        WasmMinifyOpts::default()
    } else {
        match serde_json::from_slice(opts_slice) {
            Ok(v) => v,
            Err(e) => return store_err(&format!("Invalid options JSON: {e}")),
        }
    };

    let preset = parsed
        .preset
        .as_deref()
        .and_then(Preset::from_str_loose)
        .unwrap_or(Preset::VisuallyLossless);
    let output_format = parsed.format.as_deref().and_then(|s| {
        if s.eq_ignore_ascii_case("original") || s.eq_ignore_ascii_case("auto") || s.is_empty() {
            None
        } else {
            ImageFormat::from_str_loose(s)
        }
    });

    let config = MinifyConfig {
        preset,
        custom_gate: preset.custom_gate(parsed.min_ssim2, parsed.max_butteraugli),
        output_format,
        ultra: parsed.ultra.unwrap_or(false),
        never_inflate: true,
    };

    let on_progress = |pct: u8, stage: &str| {
        // SAFETY: Passes valid pointer & length into WASM linear memory for synchronous read by JS host.
        unsafe {
            js_on_progress(pct as u32, stage.as_ptr(), stage.len() as u32);
        }
    };

    match minify_bytes_with_progress(input, config, &on_progress) {
        Ok(res) => match serde_json::to_vec(&res) {
            Ok(json) => store_ok(&json, &res.bytes),
            Err(e) => store_err(&format!("JSON serialization error: {e}")),
        },
        Err(e) => store_err(&format!("{e:#}")),
    }
}

/// Compute a colorized Butteraugli perceptual diff heatmap PNG between two images in WASM.
///
/// Returns `0` on success (result buffer = `[u32 json_len][score JSON][heatmap PNG bytes]`),
/// or `-1` on error.
///
/// # Safety
/// Caller must pass valid pointers and lengths into WASM linear memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wasm_heatmap(
    orig_ptr: *const u8,
    orig_len: usize,
    cand_ptr: *const u8,
    cand_len: usize,
) -> i32 {
    // SAFETY: Caller passes slices inside WASM linear memory allocated via wasm_alloc.
    let orig = unsafe { std::slice::from_raw_parts(orig_ptr, orig_len) };
    let cand = unsafe { std::slice::from_raw_parts(cand_ptr, cand_len) };

    match compare_image_bytes(orig, cand, true) {
        Ok((score, Some(png_bytes))) => {
            let meta = serde_json::json!({
                "score": score,
                "verdict": score.verdict(),
            });
            match serde_json::to_vec(&meta) {
                Ok(json) => store_ok(&json, &png_bytes),
                Err(e) => store_err(&format!("JSON serialization error: {e}")),
            }
        }
        Ok((_, None)) => store_err("Heatmap generation produced no PNG"),
        Err(e) => store_err(&format!("{e:#}")),
    }
}
