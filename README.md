<p align="center">
  <img src="assets/smol.png" alt="Smol — the melted snowman mascot" width="160" />
</p>

<h1 align="center">smol-img</h1>

<p align="center">
  <strong>Melt your image bytes. Zero visible quality loss.</strong><br />
  <a href="https://smol-img.com">smol-img.com</a> · PNG, JPEG &amp; WebP · MIT License
</p>

---

**smol-img** is an open-source, TinyPNG-class image minifier written in Rust. Instead of guessing a fixed quality slider, it verifies every compressed image against **SSIMULACRA2** and **Butteraugli** — shrinking files as far as possible without any drop you can actually see.

- **100% browser WASM demo** ([`docs/index.html`](docs/index.html)) — single HTML file, zero uploads.
- **Display P3 → sRGB color-managed** — strips heavy ICC profiles without shifting colors.
- **Beats TinyPNG** on real-world PNGs while keeping permissive **MIT / BSD** dependencies.

### Benchmark vs TinyPNG (20 real-world files, 3.08 MB)

| Format | Original | TinyPNG | `smol-img` |
| :--- | ---: | ---: | ---: |
| **PNG** (12) | 1,844.7 KB | 526.4 KB (-71.5%) | **456.6 KB (-75.2%)** |
| **WebP** (7) | 1,085.7 KB | 818.0 KB (-24.7%) | 838.3 KB (-22.8%) |
| **JPEG** (1) | 151.3 KB | 95.9 KB (-36.6%) | 110.5 KB (-26.9%, +5.8 SSIM2) |
| **Total** | **3,081.7 KB** | 1,440.2 KB (-53.3%) | **1,405.4 KB (-54.4%)** |

*(Smol himself in `assets/smol.png` was melted from `800.3 KB → 204.6 KB`, `-74.4%`.)*

### Install

**Linux, macOS, or Windows (Git Bash):**

```sh
curl -fsSL https://smol-img.com/install.sh | bash
```

**Windows (PowerShell):**

```powershell
& ([scriptblock]::Create((Invoke-RestMethod 'https://smol-img.com/install.sh')))
```

### Usage

```sh
# Melt images or folders in parallel
smol-img melt ./images --out-dir ./smol

# Launch the local web UI + REST API
smol-img serve --port 3000
```

Or build from source: `cargo build --release` (and `python3 scripts/build_demo.py` to rebuild [`docs/index.html`](docs/index.html)).

See [RESEARCH.md](RESEARCH.md) for the perceptual metric research behind Smol.

### License

[MIT](LICENSE)
