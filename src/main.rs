//! smol-img CLI — Melt your image bytes with zero perceptible quality loss!

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use rayon::prelude::*;
use walkdir::WalkDir;

use smol_img::codecs::ImageFormat;
use smol_img::{MinifyConfig, MinifyResult, Preset, compare_image_bytes, minify_bytes};

#[derive(Parser)]
#[command(
    name = "smol-img",
    version,
    about = "Melt your image bytes with zero perceptible quality loss (SSIMULACRA2 + Butteraugli)"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Clone, Copy, ValueEnum)]
enum CliPreset {
    /// Visually lossless (default): SSIMULACRA2 >= 88, Butteraugli 3-norm <= 1.15
    VisuallyLossless,
    /// TinyPNG balanced sweet spot: SSIMULACRA2 >= 82, Butteraugli 3-norm <= 1.55
    Balanced,
    /// Strict flicker-test transparent: SSIMULACRA2 >= 91, Butteraugli 3-norm <= 0.95
    Strict,
    /// Mathematically 100% lossless
    Lossless,
}

impl From<CliPreset> for Preset {
    fn from(p: CliPreset) -> Self {
        match p {
            CliPreset::VisuallyLossless => Preset::VisuallyLossless,
            CliPreset::Balanced => Preset::Balanced,
            CliPreset::Strict => Preset::Strict,
            CliPreset::Lossless => Preset::Lossless,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum CliFormat {
    Png,
    Jpeg,
    Webp,
}

impl From<CliFormat> for ImageFormat {
    fn from(f: CliFormat) -> Self {
        match f {
            CliFormat::Png => ImageFormat::Png,
            CliFormat::Jpeg => ImageFormat::Jpeg,
            CliFormat::Webp => ImageFormat::Webp,
        }
    }
}

#[derive(Subcommand)]
enum Commands {
    /// Melt (minify) one or more images or directories in parallel
    #[command(alias = "melt")]
    Compress {
        /// Input files or directories
        #[arg(required = true)]
        inputs: Vec<PathBuf>,

        /// Write here and preserve subfolders. Otherwise use <name>.smol.<ext> beside each input
        #[arg(short, long)]
        out_dir: Option<PathBuf>,

        /// Overwrite input files in place
        #[arg(long, conflicts_with = "out_dir")]
        in_place: bool,

        /// Replace existing output files. Two inputs may never share one output
        #[arg(long)]
        overwrite: bool,

        /// Perceptual quality preset
        #[arg(short, long, value_enum, default_value_t = CliPreset::VisuallyLossless)]
        preset: CliPreset,

        /// Convert output to a specific format (png, jpeg, webp)
        #[arg(short, long, value_enum)]
        format: Option<CliFormat>,

        /// Ultra mode: Zopfli DEFLATE for PNG, ProgressiveSmallest trellis for JPEG, method=6 for WebP
        #[arg(long)]
        ultra: bool,

        /// Custom minimum SSIMULACRA2 score (overrides preset floor)
        #[arg(long)]
        min_ssim2: Option<f64>,

        /// Custom maximum Butteraugli 3-norm distance (overrides preset ceiling)
        #[arg(long)]
        max_butteraugli: Option<f64>,

        /// Output machine-readable JSON summary
        #[arg(long)]
        json: bool,
    },

    /// Evaluate human perceptual similarity between two images (SSIMULACRA2 + Butteraugli)
    Compare {
        /// Original reference image
        original: PathBuf,
        /// Compressed or distorted image
        compressed: PathBuf,
        /// Optional path to write a colorized Butteraugli perceptual diff heatmap PNG
        #[arg(long)]
        heatmap: Option<PathBuf>,
        /// Output JSON
        #[arg(long)]
        json: bool,
    },

    /// Launch the Smol Web UI & REST API server
    Serve {
        /// Bind host
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        /// Bind port
        #[arg(short, long, default_value_t = 3000)]
        port: u16,
    },

    /// Run a local stdio MCP server for AI agents (Claude Code, Cursor, Codex, etc.)
    Mcp,

    /// Run a built-in benchmark across synthetic image archetypes
    Bench {
        /// Preset to benchmark
        #[arg(short, long, value_enum, default_value_t = CliPreset::VisuallyLossless)]
        preset: CliPreset,
        /// Enable ultra mode
        #[arg(long)]
        ultra: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Compress {
            inputs,
            out_dir,
            in_place,
            overwrite,
            preset,
            format,
            ultra,
            min_ssim2,
            max_butteraugli,
            json,
        } => {
            let p: Preset = preset.into();
            let config = MinifyConfig {
                preset: p,
                custom_gate: p.custom_gate(min_ssim2, max_butteraugli),
                output_format: format.map(Into::into),
                ultra,
                never_inflate: true,
            };

            cmd_compress(
                &inputs,
                out_dir.as_deref(),
                in_place,
                overwrite,
                config,
                json,
            )?;
        }
        Commands::Compare {
            original,
            compressed,
            heatmap,
            json,
        } => {
            let orig_bytes = fs::read(&original)
                .with_context(|| format!("Failed to read {}", original.display()))?;
            let comp_bytes = fs::read(&compressed)
                .with_context(|| format!("Failed to read {}", compressed.display()))?;
            let (score, hm_png) =
                compare_image_bytes(&orig_bytes, &comp_bytes, heatmap.is_some())?;

            if let (Some(hm_path), Some(png_bytes)) = (&heatmap, hm_png) {
                fs::write(hm_path, png_bytes)
                    .with_context(|| format!("Failed to write heatmap {}", hm_path.display()))?;
            }

            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "original": original,
                        "compressed": compressed,
                        "score": score,
                        "verdict": score.verdict(),
                    }))?
                );
            } else {
                println!("Perceptual Comparison:");
                println!("  Original:           {} ({})", original.display(), fmt_bytes(orig_bytes.len()));
                println!("  Compressed:         {} ({})", compressed.display(), fmt_bytes(comp_bytes.len()));
                println!("  SSIMULACRA2:        {:.2} / 100.0  (90+ imperceptible, 85+ visually lossless)", score.ssimulacra2);
                println!("  Butteraugli 3-norm: {:.3}          (<1.0 imperceptible, >2.0 visible)", score.butteraugli_pnorm3);
                println!("  Butteraugli max:    {:.3}          (worst localized pixel error)", score.butteraugli_max);
                println!("  PSNR (reference):   {:.2} dB", score.psnr_db);
                println!("  Verdict:            {}", score.verdict());
                if let Some(hm_path) = heatmap {
                    println!("  Heatmap saved:      {}", hm_path.display());
                }
            }
        }
        Commands::Serve { host, port } => {
            smol_img::server::run_server(&host, port).await?;
        }
        Commands::Mcp => {
            smol_img::mcp::run_stdio_mcp()?;
        }
        Commands::Bench { preset, ultra } => {
            run_builtin_benchmark(preset.into(), ultra)?;
        }
    }

    Ok(())
}

struct CollectedInput {
    path: PathBuf,
    base_dir: Option<PathBuf>,
}

struct PlannedJob {
    input: PathBuf,
    output: PathBuf,
    format: ImageFormat,
    replace: bool,
}

fn cmd_compress(
    inputs: &[PathBuf],
    out_dir: Option<&Path>,
    in_place: bool,
    overwrite: bool,
    config: MinifyConfig,
    json: bool,
) -> Result<()> {
    let jobs = plan_outputs(inputs, out_dir, in_place, overwrite, config.output_format)?;
    let results: Vec<_> = jobs
        .par_iter()
        .map(|job| compress_file(job, config))
        .collect();
    let errors = results.iter().filter(|r| r.is_err()).count();

    if json {
        let mut records = Vec::new();
        for (job, res) in jobs.iter().zip(&results) {
            match res {
                Ok(r) => records.push(serde_json::json!({
                    "input": job.input.to_string_lossy(),
                    "output": job.output.to_string_lossy(),
                    "result": r,
                })),
                Err(e) => records.push(serde_json::json!({
                    "input": job.input.to_string_lossy(),
                    "error": format!("{e:#}"),
                })),
            }
        }
        println!("{}", serde_json::to_string_pretty(&records)?);
        anyhow::ensure!(errors == 0, "{errors} image(s) failed");
        return Ok(());
    }

    println!(
        "{:<28} {:>10} {:>10} {:>8} {:>7} {:>7} {:>6}  {}",
        "FILE", "BEFORE", "AFTER", "MELTED", "SSIM2", "BUTTER", "TIME", "STRATEGY"
    );
    println!("{}", "-".repeat(110));

    let (mut orig, mut mini) = (0, 0);
    for (job, res) in jobs.iter().zip(&results) {
        let name = job
            .input
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("image");
        let short_name = truncate_filename(name, 27);
        match res {
            Ok(r) => {
                orig += r.original_bytes;
                mini += r.minified_bytes;
                println!(
                    "{:<28} {:>10} {:>10} {:>7.1}% {:>7.1} {:>7.2} {:>5}ms  {}",
                    short_name,
                    fmt_bytes(r.original_bytes),
                    fmt_bytes(r.minified_bytes),
                    r.saved_percent,
                    r.score.ssimulacra2,
                    r.score.butteraugli_pnorm3,
                    r.elapsed_ms,
                    r.strategy
                );
            }
            Err(e) => {
                eprintln!("{:<28} ERROR: {e:#}", short_name);
            }
        }
    }

    let saved = orig.saturating_sub(mini);
    let pct = if orig > 0 {
        (saved as f64 / orig as f64) * 100.0
    } else {
        0.0
    };
    println!("{}", "-".repeat(110));
    println!(
        "Total: {} -> {} (melted {}, -{:.1}%) across {} file(s){}",
        fmt_bytes(orig),
        fmt_bytes(mini),
        fmt_bytes(saved),
        pct,
        results.len() - errors,
        if errors > 0 {
            format!(" ({errors} failed)")
        } else {
            String::new()
        }
    );

    anyhow::ensure!(errors == 0, "{errors} image(s) failed");
    Ok(())
}

fn compress_file(job: &PlannedJob, config: MinifyConfig) -> Result<MinifyResult> {
    let bytes = fs::read(&job.input)?;
    let mut result = minify_bytes(&bytes, config)?;
    anyhow::ensure!(
        result.output_format == job.format,
        "Input format changed during compression"
    );
    if job.input != job.output || !result.kept_original {
        write_output_file(&job.output, &result.bytes, job.replace)
            .with_context(|| format!("Failed to write {}", job.output.display()))?;
    }
    // Only the summary is needed after writing. Release image data as each job finishes.
    result.bytes = Vec::new();
    Ok(result)
}

fn collect_image_files(inputs: &[PathBuf]) -> Vec<CollectedInput> {
    let mut out = Vec::new();
    for path in inputs {
        if path.is_file() {
            out.push(CollectedInput {
                path: path.clone(),
                base_dir: None,
            });
        } else if path.is_dir() {
            for entry in WalkDir::new(path).into_iter().filter_map(|e| e.ok()) {
                if entry.file_type().is_file()
                    && let Some(ext) = entry.path().extension().and_then(|s| s.to_str())
                    && ImageFormat::from_str_loose(ext).is_some()
                {
                    out.push(CollectedInput {
                        path: entry.into_path(),
                        base_dir: Some(path.clone()),
                    });
                }
            }
        }
    }
    out
}

/// Resolve all destinations before starting any parallel writes, including conversions.
fn plan_outputs(
    inputs: &[PathBuf],
    out_dir: Option<&Path>,
    in_place: bool,
    overwrite: bool,
    forced_format: Option<ImageFormat>,
) -> Result<Vec<PlannedJob>> {
    let files = collect_image_files(inputs);
    anyhow::ensure!(
        !files.is_empty(),
        "No supported images (PNG, JPEG, WebP) found"
    );
    let sources = files
        .iter()
        .map(|f| path_key(&f.path))
        .collect::<Result<HashSet<_>>>()?;
    let mut seen = HashMap::new();
    let mut jobs = Vec::with_capacity(files.len());
    for file in files {
        let input = file.path;
        let format = match forced_format {
            Some(fmt) => fmt,
            None => {
                // Use the same magic bytes as minify_bytes, even for mislabeled files.
                let mut header = Vec::with_capacity(32);
                fs::File::open(&input)
                    .with_context(|| format!("Failed to open {}", input.display()))?
                    .take(32)
                    .read_to_end(&mut header)?;
                ImageFormat::detect(&header)
                    .with_context(|| format!("Unsupported image format in {}", input.display()))?
            }
        };
        let ext = format.extension();
        let output = if let Some(dir) = out_dir {
            let relative = match file.base_dir {
                Some(base) => input.strip_prefix(base)?,
                None => Path::new(input.file_name().context("Missing input filename")?),
            };
            dir.join(relative).with_extension(ext)
        } else if in_place {
            // Keep the actual input path for aliases like .jpeg or .JPG.
            if input
                .extension()
                .and_then(|s| s.to_str())
                .and_then(ImageFormat::from_str_loose)
                == Some(format)
            {
                input.clone()
            } else {
                input.with_extension(ext)
            }
        } else {
            input.with_extension(format!("smol.{ext}"))
        };

        let key = path_key(&output)?;
        if let Some(first) = seen.insert(key.clone(), input.clone()) {
            anyhow::bail!(
                "Output path collision: {} and {} both resolve to {}. Pass a parent directory to preserve relative paths, or use distinct output locations.",
                first.display(),
                input.display(),
                output.display()
            );
        }
        let replace = overwrite || (in_place && input == output);
        anyhow::ensure!(
            !output.is_dir(),
            "Output {} is a directory",
            output.display()
        );
        anyhow::ensure!(
            !sources.contains(&key) || path_key(&input)? == key,
            "Output {} would overwrite another input in the batch",
            output.display()
        );
        anyhow::ensure!(
            replace || !(output.try_exists()? || output.is_symlink()),
            "Refusing to overwrite existing output file: {} (pass --overwrite to replace it)",
            output.display()
        );
        jobs.push(PlannedJob {
            input,
            output,
            format,
            replace,
        });
    }
    Ok(jobs)
}

/// Resolve relative paths and existing directory aliases even for a new output tree.
fn path_key(path: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let mut dir = absolute.parent().context("Missing parent directory")?;
    while !dir.try_exists()? {
        dir = dir.parent().context("Missing parent directory")?;
    }
    let key = dir.canonicalize()?.join(absolute.strip_prefix(dir)?);
    #[cfg(any(windows, target_os = "macos"))]
    let key = PathBuf::from(key.to_string_lossy().to_lowercase());
    Ok(key)
}

/// Stage a complete file next to its destination. The no-clobber operation also
/// protects against a destination created between planning and publication.
fn write_output_file(path: &Path, bytes: &[u8], replace: bool) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let existing = if replace && path.try_exists()? {
        Some(path.metadata()?.permissions())
    } else {
        None
    };
    let mut builder = tempfile::Builder::new();
    builder.prefix(".smol-img-");
    #[cfg(unix)]
    if existing.is_none() {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o666));
    }
    let mut staged = builder.tempfile_in(parent)?;
    staged.write_all(bytes)?;
    if replace {
        if let Some(permissions) = existing {
            staged.as_file().set_permissions(permissions)?;
        }
        staged.persist(path)?;
    } else {
        staged.persist_noclobber(path)?;
    }
    Ok(())
}

fn truncate_filename(name: &str, max_chars: usize) -> String {
    let count = name.chars().count();
    if count <= max_chars {
        name.to_string()
    } else {
        let keep = max_chars.saturating_sub(3);
        let suffix: String = name.chars().skip(count - keep).collect();
        format!("...{suffix}")
    }
}

fn fmt_bytes(b: usize) -> String {
    if b < 1024 {
        format!("{b} B")
    } else if b < 1024 * 1024 {
        format!("{:.1} KB", b as f64 / 1024.0)
    } else {
        format!("{:.2} MB", b as f64 / (1024.0 * 1024.0))
    }
}

fn run_builtin_benchmark(preset: Preset, ultra: bool) -> Result<()> {
    println!("Running smol-img Perceptual Benchmark (preset={preset:?}, ultra={ultra})...\n");
    println!(
        "{:<26} {:<6} {:>9} {:>9} {:>7} {:>6} {:>7} {:>7} {:>6}  {}",
        "ARCHETYPE", "FMT", "BEFORE", "AFTER", "MELTED", "SSIM2", "B-3N", "B-MAX", "TIME", "STRATEGY"
    );
    println!("{}", "-".repeat(120));

    let cases = build_benchmark_corpus()?;
    let config = MinifyConfig {
        preset,
        custom_gate: None,
        output_format: None,
        ultra,
        never_inflate: true,
    };

    for (name, fmt_label, bytes) in cases {
        let res = minify_bytes(&bytes, config)?;
        println!(
            "{:<26} {:<6} {:>9} {:>9} {:>6.1}% {:>6.1} {:>7.2} {:>7.2} {:>5}ms  {}",
            name,
            fmt_label,
            fmt_bytes(res.original_bytes),
            fmt_bytes(res.minified_bytes),
            res.saved_percent,
            res.score.ssimulacra2,
            res.score.butteraugli_pnorm3,
            res.score.butteraugli_max,
            res.elapsed_ms,
            res.strategy
        );
    }

    Ok(())
}

fn build_benchmark_corpus() -> Result<Vec<(&'static str, &'static str, Vec<u8>)>> {
    let mut out = Vec::new();
    let ui_rgba = gen_ui_dashboard(512, 512);
    out.push(("ui-dashboard-alpha", "PNG", encode_raw_png(&ui_rgba, 512, 512, true)?));

    let icon_rgba = gen_alpha_badge(384, 384);
    out.push(("alpha-badge-glow", "PNG", encode_raw_png(&icon_rgba, 384, 384, true)?));

    let photo_rgba = gen_landscape_photo(640, 480);
    out.push(("landscape-photo", "PNG", encode_raw_png(&photo_rgba, 640, 480, false)?));
    out.push(("landscape-photo-q95", "JPEG", encode_standard_jpeg(&photo_rgba, 640, 480, 95)?));
    out.push((
        "landscape-photo-q95",
        "WebP",
        webp::Encoder::from_rgba(&photo_rgba, 640, 480).encode(95.0).to_vec(),
    ));

    let chroma_rgba = gen_chroma_stress(512, 384);
    out.push(("chroma-sharp-edges", "JPEG", encode_standard_jpeg(&chroma_rgba, 512, 384, 95)?));

    let flat_rgba = gen_flat_illustration(512, 512);
    out.push(("flat-vector-graphic", "PNG", encode_raw_png(&flat_rgba, 512, 512, true)?));
    Ok(out)
}

fn encode_raw_png(rgba: &[u8], w: u32, h: u32, alpha: bool) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut enc = png::Encoder::new(&mut buf, w, h);
    enc.set_depth(png::BitDepth::Eight);
    if alpha {
        enc.set_color(png::ColorType::Rgba);
        enc.write_header()?.write_image_data(rgba)?;
    } else {
        enc.set_color(png::ColorType::Rgb);
        let rgb = smol_img::metrics::rgba_to_rgb(rgba);
        enc.write_header()?.write_image_data(&rgb)?;
    }
    Ok(buf)
}

fn encode_standard_jpeg(rgba: &[u8], w: u32, h: u32, q: u8) -> Result<Vec<u8>> {
    let rgb = smol_img::metrics::rgba_to_rgb(rgba);
    let img = image::RgbImage::from_raw(w, h, rgb).unwrap();
    let mut buf = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, q);
    enc.encode_image(&img)?;
    Ok(buf)
}

fn gen_ui_dashboard(w: u32, h: u32) -> Vec<u8> {
    let mut buf = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            let dx = (x as f32 - 256.0).abs();
            let dy = (y as f32 - 256.0).abs();
            if dx < 210.0 && dy < 200.0 {
                let (r, g, b) = if y < 115 {
                    let t = x as f32 / w as f32;
                    ((20.0 + 18.0 * t) as u8, (35.0 + 30.0 * t) as u8, (60.0 + 45.0 * t) as u8)
                } else if y > 160 && y < 220 && x > 80 && x < 430 {
                    (83, 196, 255)
                } else if y > 250 && y < 390 && ((x - 80) % 48 < 26) && x > 80 && x < 430 {
                    let bar_h = 250 + ((x / 48) * 19 % 90);
                    if y >= bar_h {
                        (255, 59 + ((y - bar_h) as u8).min(80), 29)
                    } else {
                        (24, 32, 48)
                    }
                } else {
                    (24, 32, 48)
                };
                buf[idx..idx + 4].copy_from_slice(&[r, g, b, 255]);
            } else {
                let dist = ((dx - 210.0).max(0.0).hypot((dy - 200.0).max(0.0))) / 36.0;
                let a = ((1.0 - dist).clamp(0.0, 1.0).powi(2) * 160.0) as u8;
                buf[idx..idx + 4].copy_from_slice(&[5, 10, 20, a]);
            }
        }
    }
    buf
}

fn gen_alpha_badge(w: u32, h: u32) -> Vec<u8> {
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let (cx, cy) = (w as f32 * 0.5, h as f32 * 0.5);
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            let (dx, dy) = (x as f32 - cx, y as f32 - cy);
            let r = dx.hypot(dy);
            if r < 125.0 {
                let t = (dx + dy + 250.0) / 500.0;
                let cr = (83.0 + 40.0 * t).clamp(0.0, 255.0) as u8;
                let cg = (196.0 - 40.0 * t).clamp(0.0, 255.0) as u8;
                let cb = (255.0 - 45.0 * t).clamp(0.0, 255.0) as u8;
                if (r - 82.0).abs() < 8.0 {
                    buf[idx..idx + 4].copy_from_slice(&[245, 252, 255, 255]);
                } else {
                    buf[idx..idx + 4].copy_from_slice(&[cr, cg, cb, 255]);
                }
            } else if r < 175.0 {
                let a = (((175.0 - r) / 50.0).powf(1.8) * 180.0) as u8;
                buf[idx..idx + 4].copy_from_slice(&[83, 196, 255, a]);
            }
        }
    }
    buf
}

fn gen_landscape_photo(w: u32, h: u32) -> Vec<u8> {
    let mut buf = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        let fy = y as f32 / h as f32;
        for x in 0..w {
            let fx = x as f32 / w as f32;
            let idx = ((y * w + x) * 4) as usize;
            let mtn1 = 0.52 - 0.14 * (fx * 5.2).sin() - 0.06 * (fx * 13.7 + 1.2).cos();
            let mtn2 = 0.65 - 0.09 * (fx * 8.1 + 2.0).sin() - 0.03 * (fx * 23.0).sin();
            let hash = ((x.wrapping_mul(374761393) ^ y.wrapping_mul(668265263))
                .wrapping_mul(1274126177)
                >> 24) as f32
                / 255.0
                - 0.5;
            let (r, g, b) = if fy < mtn1 {
                let sun = ((fx - 0.72).hypot((fy - 0.28) * 0.75) * 4.5).clamp(0.0, 1.0);
                let glow = (1.0 - sun).powi(3);
                (
                    35.0 + 195.0 * fy + 160.0 * glow,
                    55.0 + 115.0 * fy + 130.0 * glow,
                    125.0 + 60.0 * (1.0 - fy) + 80.0 * glow,
                )
            } else if fy < mtn2 {
                let ridge = ((fy - mtn1) * 5.0).clamp(0.0, 1.0);
                let tex = ((fx * 70.0).sin() * (fy * 55.0).cos()) * 14.0 + hash * 10.0;
                (48.0 + 25.0 * ridge + tex, 58.0 + 32.0 * ridge + tex, 92.0 + 35.0 * ridge + tex)
            } else {
                let wave = (fx * 45.0 + (fy * 120.0).sin() * 2.0).sin() * 16.0 + hash * 14.0;
                let depth = (fy - mtn2) / (1.0 - mtn2);
                (
                    28.0 + 95.0 * (1.0 - depth) + wave * 0.6,
                    55.0 + 65.0 * (1.0 - depth) + wave * 0.8,
                    78.0 + 50.0 * (1.0 - depth) + wave,
                )
            };
            buf[idx..idx + 4].copy_from_slice(&[
                r.clamp(0.0, 255.0) as u8,
                g.clamp(0.0, 255.0) as u8,
                b.clamp(0.0, 255.0) as u8,
                255,
            ]);
        }
    }
    buf
}

fn gen_chroma_stress(w: u32, h: u32) -> Vec<u8> {
    let mut buf = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            let mut col = [14u8, 18, 24, 255];
            if (y / 24) % 2 == 1 && x > 32 && x < w - 32 && (x / 6) % 2 == 0 {
                col = [235, 28, 45, 255];
            }
            if y > 200 && y < 340 && ((x + y) / 10) % 3 == 0 {
                col = [0, 225, 255, 255];
            }
            buf[idx..idx + 4].copy_from_slice(&col);
        }
    }
    buf
}

fn gen_flat_illustration(w: u32, h: u32) -> Vec<u8> {
    let palette: &[[u8; 4]] = &[
        [0, 0, 0, 0],
        [15, 23, 42, 255],
        [83, 196, 255, 255],
        [255, 59, 29, 255],
        [255, 138, 0, 255],
        [214, 239, 255, 255],
        [255, 255, 255, 255],
    ];
    let mut buf = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            let (dx, dy) = (x as i32 - 256, y as i32 - 256);
            let r2 = dx * dx + dy * dy;
            let p = if r2 > 220 * 220 {
                palette[0]
            } else if r2 > 195 * 200 {
                palette[1]
            } else {
                palette[2 + (((x / 64 + y / 64) % 5) as usize)]
            };
            buf[idx..idx + 4].copy_from_slice(&p);
        }
    }
    buf
}
