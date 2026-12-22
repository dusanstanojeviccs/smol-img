//! Local stdio Model Context Protocol (MCP) server for `smol-img`.
//!
//! Launches via `smol-img mcp` and speaks JSON-RPC 2.0 over newline-delimited stdin/stdout
//! (MCP protocol versions `2024-11-05` & `2025-03-26`). Zero network or external runtime needed.
//!
//! Tools exposed:
//! - `minify_image`: Minify a single PNG, JPEG, or WebP file with SSIMULACRA2 + Butteraugli verification.
//! - `minify_directory`: Recursively minify all PNG/JPEG/WebP images in a directory in parallel.
//! - `compare_images`: Evaluate SSIMULACRA2, Butteraugli (3-norm & max), and PSNR between two images,
//!   optionally writing a colorized Butteraugli diff heatmap PNG.
//! - `inspect_image`: Inspect format, dimensions, byte size, alpha channel, and ICC profile status.

use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rayon::prelude::*;
use serde_json::{Value, json};
use walkdir::WalkDir;

use crate::codecs::{ImageFormat, decode_to_rgba};
use crate::{MinifyConfig, Preset, compare_image_bytes, minify_bytes};

const PROTOCOL_VERSION: &str = "2024-11-05";

/// Run the stdio MCP server loop until stdin closes.
pub fn run_stdio_mcp() -> Result<()> {
    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();

    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {e}") }
                });
                writeln!(stdout, "{err}")?;
                stdout.flush()?;
                continue;
            }
        };

        // Notifications have no "id" and must not receive a response.
        let Some(id) = req.get("id").cloned() else {
            continue;
        };

        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or(Value::Null);

        let resp = match handle_request(method, &params) {
            Ok(result) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": result
            }),
            Err((code, msg)) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": code, "message": msg }
            }),
        };

        writeln!(stdout, "{resp}")?;
        stdout.flush()?;
    }

    Ok(())
}

fn handle_request(method: &str, params: &Value) -> std::result::Result<Value, (i32, String)> {
    match method {
        "initialize" => {
            let client_ver = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(PROTOCOL_VERSION);
            let negotiated = match client_ver {
                "2025-03-26" | "2024-11-05" => client_ver,
                _ => PROTOCOL_VERSION,
            };
            Ok(json!({
                "protocolVersion": negotiated,
                "capabilities": {
                    "tools": { "listChanged": false }
                },
                "serverInfo": {
                    "name": "smol-img",
                    "version": env!("CARGO_PKG_VERSION")
                },
                "instructions": "Use smol-img tools to minify PNG, JPEG, and WebP images locally with closed-loop SSIMULACRA2 and Butteraugli perceptual verification. Default preset 'balanced' matches or beats TinyPNG with zero visible drop; use 'visually-lossless' for strict hero assets."
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions() })),
        "tools/call" => {
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .ok_or((-32602, "Missing tool name".to_string()))?;
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match call_tool(name, &args) {
                Ok(data) => Ok(json!({
                    "content": [{
                        "type": "text",
                        "text": serde_json::to_string_pretty(&data).unwrap_or_else(|_| data.to_string())
                    }],
                    "isError": false
                })),
                Err(e) => Ok(json!({
                    "content": [{
                        "type": "text",
                        "text": format!("Error: {e:#}")
                    }],
                    "isError": true
                })),
            }
        }
        _ => Err((-32601, format!("Method not found: {method}"))),
    }
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "minify_image",
            "description": "Minify a single PNG, JPEG, or WebP image file locally using closed-loop SSIMULACRA2 + Butteraugli perceptual verification (zero perceptible quality drop, automatic Display P3 -> sRGB color management).",
            "inputSchema": {
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string", "description": "Absolute or relative path to the input image (PNG, JPEG, or WebP)." },
                    "out_path": { "type": "string", "description": "Optional output file path. Ignored if in_place is true. Defaults to <stem>.smol.<ext>." },
                    "in_place": { "type": "boolean", "default": false, "description": "Overwrite the input file in place." },
                    "preset": {
                        "type": "string",
                        "enum": ["balanced", "visually-lossless", "strict", "lossless"],
                        "default": "balanced",
                        "description": "Perceptual quality preset. 'balanced' (default) is the TinyPNG sweet spot; 'visually-lossless' is stricter (SSIMULACRA2 >= 88)."
                    },
                    "format": {
                        "type": "string",
                        "enum": ["png", "jpeg", "webp"],
                        "description": "Optional output format conversion. Omit to keep the original format."
                    },
                    "ultra": { "type": "boolean", "default": false, "description": "Enable Zopfli DEFLATE for PNG, ProgressiveSmallest trellis for JPEG, and method=6 for WebP." }
                }
            }
        },
        {
            "name": "minify_directory",
            "description": "Recursively minify all PNG, JPEG, and WebP images in a directory in parallel using smol-img's perceptual engine.",
            "inputSchema": {
                "type": "object",
                "required": ["dir"],
                "properties": {
                    "dir": { "type": "string", "description": "Directory containing images to minify." },
                    "out_dir": { "type": "string", "description": "Optional output directory (preserves relative subfolders). Required unless in_place is true." },
                    "in_place": { "type": "boolean", "default": false, "description": "Overwrite images in place." },
                    "preset": {
                        "type": "string",
                        "enum": ["balanced", "visually-lossless", "strict", "lossless"],
                        "default": "balanced"
                    },
                    "format": { "type": "string", "enum": ["png", "jpeg", "webp"] },
                    "ultra": { "type": "boolean", "default": false }
                }
            }
        },
        {
            "name": "compare_images",
            "description": "Measure human perceptual similarity between two images using SSIMULACRA2, Butteraugli (3-norm and peak max-norm), and PSNR, optionally saving a blended Butteraugli diff heatmap PNG.",
            "inputSchema": {
                "type": "object",
                "required": ["original_path", "compressed_path"],
                "properties": {
                    "original_path": { "type": "string", "description": "Path to original reference image." },
                    "compressed_path": { "type": "string", "description": "Path to compressed/candidate image." },
                    "heatmap_out_path": { "type": "string", "description": "Optional path to save a Butteraugli perceptual diff heatmap PNG." }
                }
            }
        },
        {
            "name": "inspect_image",
            "description": "Inspect an image file's format, pixel dimensions, file size, alpha channel presence, and whether it carries a non-sRGB ICC color profile (such as Display P3).",
            "inputSchema": {
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string", "description": "Path to PNG, JPEG, or WebP image." }
                }
            }
        }
    ])
}

fn parse_config(args: &Value) -> MinifyConfig {
    let preset = args
        .get("preset")
        .and_then(Value::as_str)
        .and_then(Preset::from_str_loose)
        .unwrap_or(Preset::Balanced);
    let output_format = args
        .get("format")
        .and_then(Value::as_str)
        .and_then(ImageFormat::from_str_loose);
    let ultra = args.get("ultra").and_then(Value::as_bool).unwrap_or(false);
    MinifyConfig {
        preset,
        custom_gate: None,
        output_format,
        ultra,
        never_inflate: true,
    }
}

fn call_tool(name: &str, args: &Value) -> Result<Value> {
    match name {
        "minify_image" => {
            let path_str = args
                .get("path")
                .and_then(Value::as_str)
                .context("Missing required argument 'path'")?;
            let input_path = PathBuf::from(path_str);
            let input_bytes = fs::read(&input_path)
                .with_context(|| format!("Failed to read {}", input_path.display()))?;

            let config = parse_config(args);
            let res = minify_bytes(&input_bytes, config)?;

            let in_place = args
                .get("in_place")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let out_path = if in_place {
                input_path.with_extension(res.output_format.extension())
            } else if let Some(p) = args.get("out_path").and_then(Value::as_str) {
                PathBuf::from(p)
            } else {
                let stem = input_path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("image");
                let parent = input_path.parent().unwrap_or_else(|| Path::new("."));
                parent.join(format!("{stem}.smol.{}", res.output_format.extension()))
            };

            if let Some(parent) = out_path.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)?;
            }
            fs::write(&out_path, &res.bytes)
                .with_context(|| format!("Failed to write {}", out_path.display()))?;

            Ok(json!({
                "input_path": input_path,
                "output_path": out_path,
                "result": res
            }))
        }
        "minify_directory" => {
            let dir_str = args
                .get("dir")
                .and_then(Value::as_str)
                .context("Missing required argument 'dir'")?;
            let dir = PathBuf::from(dir_str);
            anyhow::ensure!(dir.is_dir(), "Directory does not exist: {}", dir.display());

            let in_place = args
                .get("in_place")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let out_dir = args
                .get("out_dir")
                .and_then(Value::as_str)
                .map(PathBuf::from);
            anyhow::ensure!(
                in_place || out_dir.is_some(),
                "Specify either 'out_dir' or 'in_place: true'"
            );

            let config = parse_config(args);
            let files: Vec<PathBuf> = WalkDir::new(&dir)
                .into_iter()
                .filter_map(|e| e.ok())
                .filter(|e| e.file_type().is_file())
                .map(|e| e.into_path())
                .filter(|p| {
                    p.extension()
                        .and_then(|s| s.to_str())
                        .and_then(ImageFormat::from_str_loose)
                        .is_some()
                })
                .collect();

            let items: Vec<Value> = files
                .par_iter()
                .map(|path| {
                    let bytes = match fs::read(path) {
                        Ok(b) => b,
                        Err(e) => return json!({ "input": path, "error": format!("{e:#}") }),
                    };
                    match minify_bytes(&bytes, config) {
                        Ok(res) => {
                            let target = if in_place {
                                path.with_extension(res.output_format.extension())
                            } else {
                                let rel = path.strip_prefix(&dir).unwrap_or(path);
                                out_dir
                                    .as_ref()
                                    .unwrap()
                                    .join(rel)
                                    .with_extension(res.output_format.extension())
                            };
                            if let Some(p) = target.parent() {
                                let _ = fs::create_dir_all(p);
                            }
                            if let Err(e) = fs::write(&target, &res.bytes) {
                                return json!({ "input": path, "error": format!("{e:#}") });
                            }
                            json!({
                                "input": path,
                                "output": target,
                                "original_bytes": res.original_bytes,
                                "minified_bytes": res.minified_bytes,
                                "saved_percent": (res.saved_percent * 10.0).round() / 10.0,
                                "ssimulacra2": (res.score.ssimulacra2 * 10.0).round() / 10.0,
                                "butteraugli_3norm": (res.score.butteraugli_pnorm3 * 100.0).round() / 100.0,
                                "strategy": res.strategy
                            })
                        }
                        Err(e) => json!({ "input": path, "error": format!("{e:#}") }),
                    }
                })
                .collect();

            let mut orig_total = 0u64;
            let mut mini_total = 0u64;
            let mut failed = 0usize;
            for item in &items {
                if item.get("error").is_some() {
                    failed += 1;
                } else {
                    orig_total += item["original_bytes"].as_u64().unwrap_or(0);
                    mini_total += item["minified_bytes"].as_u64().unwrap_or(0);
                }
            }
            let saved = orig_total.saturating_sub(mini_total);
            let saved_pct = if orig_total > 0 {
                (saved as f64 / orig_total as f64) * 100.0
            } else {
                0.0
            };

            Ok(json!({
                "files_processed": items.len() - failed,
                "files_failed": failed,
                "original_bytes": orig_total,
                "minified_bytes": mini_total,
                "saved_bytes": saved,
                "saved_percent": (saved_pct * 10.0).round() / 10.0,
                "files": items
            }))
        }
        "compare_images" => {
            let orig_path = PathBuf::from(
                args.get("original_path")
                    .and_then(Value::as_str)
                    .context("Missing 'original_path'")?,
            );
            let comp_path = PathBuf::from(
                args.get("compressed_path")
                    .and_then(Value::as_str)
                    .context("Missing 'compressed_path'")?,
            );
            let hm_path = args
                .get("heatmap_out_path")
                .and_then(Value::as_str)
                .map(PathBuf::from);

            let orig = fs::read(&orig_path)
                .with_context(|| format!("Failed to read {}", orig_path.display()))?;
            let comp = fs::read(&comp_path)
                .with_context(|| format!("Failed to read {}", comp_path.display()))?;

            let (score, hm_png) = compare_image_bytes(&orig, &comp, hm_path.is_some())?;
            if let (Some(p), Some(png_bytes)) = (&hm_path, hm_png) {
                if let Some(parent) = p.parent()
                    && !parent.as_os_str().is_empty()
                {
                    fs::create_dir_all(parent)?;
                }
                fs::write(p, png_bytes)?;
            }

            Ok(json!({
                "original_bytes": orig.len(),
                "compressed_bytes": comp.len(),
                "score": score,
                "verdict": score.verdict(),
                "heatmap_path": hm_path
            }))
        }
        "inspect_image" => {
            let path = PathBuf::from(
                args.get("path")
                    .and_then(Value::as_str)
                    .context("Missing 'path'")?,
            );
            let bytes = fs::read(&path).with_context(|| format!("Failed to read {}", path.display()))?;
            let fmt = ImageFormat::detect(&bytes)
                .ok_or_else(|| anyhow::anyhow!("Unsupported image format"))?;
            let dec = decode_to_rgba(&bytes, fmt)?;
            Ok(json!({
                "path": path,
                "format": fmt,
                "bytes": bytes.len(),
                "width": dec.width,
                "height": dec.height,
                "has_alpha": dec.has_alpha,
                "has_non_srgb_icc_profile": dec.icc_converted
            }))
        }
        other => anyhow::bail!("Unknown tool: {other}"),
    }
}
