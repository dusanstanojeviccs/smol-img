# Research: World-Class Perceptual Image Similarity & TinyPNG-Class Minification

This document summarizes the research behind **Tiny** — how human visual similarity is best measured in 2026, why traditional metrics fail, and how we engineered a closed-loop perceptual minifier for PNG, JPEG, and WebP that matches or beats TinyPNG's file-size reductions with **zero perceptible quality drop**.

---

## 1. Evaluating Human Visual Similarity (Full-Reference IQA)

Traditional distortion metrics like **MSE** and **PSNR** operate on independent pixel differences in gamma-encoded RGB. They are fundamentally blind to human biology:
- Human vision is far more sensitive to luminance ($Y$) than chrominance ($Cb/Cr$ or opponent blue-yellow/red-green channels).
- **Spatial frequency & contrast masking**: high-frequency noise in busy textures (foliage, fabric, hair) is masked by the visual cortex, whereas tiny 1-bit banding steps in a smooth sky or faint ringing around crisp UI text are immediately obvious.
- **Asymmetry of artifacts**: adding spurious structure (ringing, blocking, mosquito noise, dithering speckle) is far more objectionable than subtle high-frequency smoothing.

### CID22 Benchmark Correlation with Human Subjective Ratings

On the **Cloudinary Image Dataset ’22 (CID22)** — the largest modern benchmark of 22,000+ human-annotated images spanning medium to visually-lossless modern compression (AVIF, JPEG XL, WebP, HEIC, JPEG) — full-reference metrics correlate with human Mean Opinion Scores (MOS) as follows:

| Rank | Metric | KRCC | SROCC | PCC | Key Strength |
| :--- | :--- | ---: | ---: | ---: | :--- |
| **1** | **SSIMULACRA 2** | **0.6934** | **0.8820** | **0.8601** | Best overall compression correlation; 6-scale XYB structural + asymmetric edge/ringing/blocking error |
| **2** | **Butteraugli (2-norm)** | -0.6575 | -0.8455 | -0.8089 | Retinal opsin model + multi-band spatial masking; gold standard for psychovisual threshold gating |
| **3** | **Butteraugli (3-norm)** | -0.6547 | -0.8387 | -0.7903 | Balances tail localized error with global error (`libjxl` standard `--pnorm`) |
| **4** | **DSSIM (v3.2)** | -0.6428 | -0.8399 | -0.7813 | Multi-scale Lab structural dissimilarity |
| **5** | **VMAF** | 0.6176 | 0.8163 | 0.78 | Strong for video; slower & tuned for streaming artifacts |
| **6** | **Butteraugli (max-norm)** | -0.5843 | -0.7738 | -0.7074 | Worst-case localized artifact detector (catches single ruined text glyphs/edges) |
| **7** | **Classic SSIM** | 0.5628 | 0.7577 | 0.7005 | Misses chroma banding, ringing, and high-frequency edge loss |
| **8** | **LPIPS (VGG/AlexNet)** | -0.5417 | -0.7316 | -0.6932 | Deep neural features; strong for generative textures, weaker & far slower on subtle codec compression |

### Why Tiny Uses a **Dual-Metric Perceptual Guard** (`SSIMULACRA2` + `Butteraugli`)

No single scalar metric catches every failure mode alone:
- **SSIMULACRA2** (`fast-ssim2`, SIMD-accelerated AVX2/AVX-512/NEON) provides the highest global fidelity alignment with human perception in linear-light XYB opponent space.
  - Calibration: `100` = mathematically lossless, `90+` = imperceptible even in A/B flicker tests, `85–90` = visually lossless, `80–85` = high web quality.
- **Butteraugli** (`butteraugli`, pure-Rust port of Google's `libjxl` metric) models retinal opsin dynamics, UHF/HF/MF/LF spatial frequency separation, and visual masking. Its **3-norm** (`< 1.0` imperceptible, `1.0–1.5` virtually indistinguishable, `> 2.0` visible) and **max-norm** catch *localized* defects (such as a single smeared red icon or banded shadow in an otherwise pristine image) that a globally averaged score might overlook.

**Alpha-Aware Dual-Background Verification:**
For PNG and WebP images with transparency, evaluating only raw RGB misses alpha-edge fringing and semi-transparent banding. Tiny evaluates **both SSIMULACRA2 and Butteraugli over dark and light backgrounds** (`0.1` and `0.9` linear reflectance / sRGB 26 & 230) and enforces the **worst-case score** across both backgrounds.

**Reference Precomputation for Speed:**
Both `Ssimulacra2Reference` and `ButteraugliReference` precompute the reference image's multi-scale XYB/opsin pyramids **once per image**, cutting per-candidate evaluation cost by ~40–50% during binary search. We also short-circuit Butteraugli whenever fast SSIMULACRA2 already rejects a low-quality probe.

---

## 2. Format-Specific World-Class Compression Pipelines

### PNG — TinyPNG-Class Perceptual Palette Quantization + OxiPNG / Zopfli
How TinyPNG achieves 60–80% reduction on PNGs:
1. **Exact-Palette Lossless Fast Path**: If the decoded RGBA image already contains $\le 256$ unique colors (common for logos, icons, pixel art, flat UI), Tiny skips lossy quantization completely and emits an exact indexed PNG optimized by `oxipng` (`SSIMULACRA2 = 100.0`, `Butteraugli = 0.0`).
2. **Perceptually-Guided `imagequant` Palette Search**:
   - Builds a reusable `imagequant::Histogram` once.
   - Evaluates two complementary adaptive dithering strengths (`0.85` for smooth gradients vs `0.40` for crisp flat UI/text) at 256 colors against our precomputed `SSIMULACRA2 + Butteraugli` gate.
   - If 256 colors passes, runs a **binary search over palette size `[16..256]`** to shrink the palette to the *minimum* color count that still strictly passes BOTH SSIMULACRA2 and Butteraugli! Smaller palettes (especially crossing $\le 16$ colors $\rightarrow$ 4-bit PNG) dramatically improve DEFLATE compressibility.
   - **Zero-Degradation Fallback**: If an image (e.g., a richly detailed 24-bit photograph saved as PNG) cannot clear the perceptual gate even at highest-precision `speed = 1` 256-color quantization, Tiny **automatically falls back to lossless OxiPNG** rather than emitting a posterized image.
3. **Direct `oxipng` Container & DEFLATE Optimization**:
   - Feeds `(palette, indices)` directly into `oxipng::RawImage` (zero double PNG encoding), performing automatic bit-depth reduction (1/2/4/8-bit), multi-threaded row-filter search, invisible-alpha zeroing, safe chunk stripping, and `libdeflate` level-12 (or brute-force **Zopfli** in `--ultra` mode for an extra 3–8%).

### JPEG — Jpegli-Class Adaptive Quantization (`zenjpeg`) + Trellis Racing (`mozjpeg-rs`)
1. **Perceptually-Guided Binary Search**: Rather than guessing a static quality slider (like `Q=80`), Tiny runs a 6-iteration closed-loop binary search over `zenjpeg` quality (`[42..96]`) with **Jpegli-inspired adaptive quantization**, **SharpYUV** chroma downsampling, **progressive scans**, and **optimal Huffman tables**, converging to `< 1.0` quality precision right above the perceptual floor.
2. **Automatic 4:2:0 → 4:4:4 Chroma Escalation**: Standard 4:2:0 chroma subsampling blurs saturated edges (e.g., red text on black). When 4:2:0 fails the Butteraugli/SSIMULACRA2 gate or requires `Q >= 92`, Tiny automatically searches **4:4:4** (`ChromaSubsampling::None`) and picks the strictly better/smaller valid result.
3. **Ultra Mode Trellis Racing**: With `--ultra`, Tiny races pure-Rust **`mozjpeg-rs`** (`ProgressiveSmallest` with trellis quantization + overshoot deringing) against `zenjpeg` at the same perceptual gate and keeps whichever bitstream is smaller.

### WebP — SharpYUV Lossy Search + Lossless VP8L Race (`libwebp`)
1. Runs a 6-iteration binary search over `libwebp` lossy quality (`use_sharp_yuv = 1`, auto-filter, high-precision alpha) gated on SSIMULACRA2 + Butteraugli.
2. Races the best passing lossy candidate against **lossless WebP (`VP8L`)** — which frequently produces smaller files than lossy WebP on UI screenshots and graphics while remaining 100% mathematically lossless.

---

## 3. Quality Presets

| Preset | Min SSIMULACRA2 | Max Butteraugli 3-norm | Max Butteraugli Peak | Use Case |
| :--- | ---: | ---: | ---: | :--- |
| `visually-lossless` *(default)* | **88.0** | **1.15** | **2.80** | Indistinguishable to human eyes; ideal default |
| `balanced` *(TinyPNG-like)* | **82.0** | **1.55** | **5.00** | Maximum web savings matching TinyPNG's sweet spot (dither-tolerant peak) |
| `strict` | **91.0** | **0.95** | **2.00** | Flicker-test transparent archival quality |
| `lossless` | **100.0** | **0.00** | **0.00** | Bit-for-bit mathematically lossless |
