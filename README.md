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

# Run as a local MCP server (Claude Code, Cursor, Codex, etc.)
smol-img mcp

# Launch the local web UI + REST API
smol-img serve --port 3000
```

When you pass a directory, `--out-dir` preserves its subfolders. For individual files, it uses the filenames directly. If two inputs would share an output path, the whole batch stops before writing. Existing files are protected unless you pass `--overwrite` or explicitly use `--in-place` on the source.

JPEGs keep their original bytes under `--preset lossless`. Converting another format to JPEG requires a perceptual preset. If no candidate meets the requested quality thresholds, smol-img keeps the original for same-format output and reports an error for conversions. Dimensions and comparisons account for EXIF orientation.

### Next.js Plugin (`smol-img-next`)

```sh
npm install -D smol-img-next
```

```js
// next.config.mjs
import { withSmolImg } from 'smol-img-next';
export default withSmolImg({ /* your Next.js config */ });
```

### AI Agents (`llms.txt`)

Point any AI coding agent at **[`https://smol-img.com/llms.txt`](https://smol-img.com/llms.txt)** (also `/llm.txt`) for zero-guesswork setup of the CLI, local MCP server, and Next.js plugin.

Or build from source: `cargo build --release` (and `python3 scripts/build_demo.py` to rebuild [`docs/index.html`](docs/index.html)).

### Regression tests

Run `cargo test --release --locked` for the native engine and CLI. After building the demo, run `npm test --prefix packages/smol-img-next` for the plugin. To test the compiled site with Chrome or Chromium installed, use a Python virtual environment with `pip install -r tests/requirements.txt` and run `python tests/test_demo.py`. Set `SMOL_DEMO_URL` to check a deployed copy.

See [RESEARCH.md](RESEARCH.md) for the perceptual metric research behind Smol.

### License

[MIT](LICENSE)
