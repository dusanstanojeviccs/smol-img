#!/usr/bin/env python3
"""Build the single-file GitHub Pages WASM demo (`docs/index.html`) for smol-img.

Embeds:
  1. Gzipped `smol_img.wasm` (decompressed in-browser via native DecompressionStream('gzip')
     inside an inline Web Worker so the UI stays 60fps responsive).
  2. Minified `assets/smol.png` mascot as a base64 data URI.
  3. Zero external scripts, stylesheets, or network requests — 100% self-contained!
"""

import base64
import gzip
import os
import pathlib
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
WASM_PATH = ROOT / "target/wasm32-unknown-unknown/wasm-release/smol_img.wasm"
MASCOT_PATH = ROOT / "assets/smol.png"
TEMPLATE_PATH = ROOT / "src/web/index.html"
OUT_PATH = ROOT / "docs/index.html"


def main() -> None:
    if "--skip-build" not in sys.argv:
        env = os.environ.copy()
        env["RUSTFLAGS"] = "-C target-feature=+simd128"
        env["CC_wasm32_unknown_unknown"] = "clang"
        print("Building smol_img.wasm (wasm32-unknown-unknown + SIMD128)...")
        subprocess.check_call(
            [
                "cargo",
                "build",
                "--locked",
                "--target",
                "wasm32-unknown-unknown",
                "--profile",
                "wasm-release",
                "--no-default-features",
                "--lib",
            ],
            cwd=ROOT,
            env=env,
        )

    wasm_bytes = WASM_PATH.read_bytes()
    wasm_gz = gzip.compress(wasm_bytes, compresslevel=9, mtime=0)
    wasm_b64 = base64.b64encode(wasm_gz).decode("ascii")

    mascot_bytes = MASCOT_PATH.read_bytes()
    mascot_data_url = "data:image/png;base64," + base64.b64encode(mascot_bytes).decode("ascii")

    html = TEMPLATE_PATH.read_text(encoding="utf-8")
    assert "<!--__SMOL_RUNTIME_CONFIG__-->" in html, "Missing runtime config placeholder"
    assert "/smol.png" in html, "Missing /smol.png reference"

    runtime_script = f"""<script>
window.__SMOL_MODE__ = "wasm";
window.__SMOL_WASM_GZ_B64__ = "{wasm_b64}";
window.__SMOL_MASCOT_URL__ = "{mascot_data_url}";
</script>"""

    out_html = html.replace("<!--__SMOL_RUNTIME_CONFIG__-->", runtime_script)
    # Remove server-only /smol.png paths so there are zero 404s on GitHub Pages / file://
    out_html = out_html.replace('src="/smol.png"', 'src=""')
    out_html = out_html.replace('href="/smol.png"', 'href=""')

    OUT_PATH.parent.mkdir(parents=True, exist_ok=True)
    OUT_PATH.write_text(out_html, encoding="utf-8")

    # Keep docs/og.png, docs/install.sh, docs/llms.txt, docs/llm.txt, and docs/CNAME synced for GitHub Pages
    og_src = ROOT / "assets/og.png"
    if og_src.exists():
        (OUT_PATH.parent / "og.png").write_bytes(og_src.read_bytes())

    install_src = ROOT / "scripts/install.sh"
    if install_src.exists():
        (OUT_PATH.parent / "install.sh").write_bytes(install_src.read_bytes())

    llms_src = ROOT / "llms.txt"
    if llms_src.exists():
        llms_bytes = llms_src.read_bytes()
        (OUT_PATH.parent / "llms.txt").write_bytes(llms_bytes)
        (OUT_PATH.parent / "llm.txt").write_bytes(llms_bytes)

    cname_domain = os.environ.get("SMOL_CNAME", "smol-img.com").strip()
    if cname_domain:
        (OUT_PATH.parent / "CNAME").write_text(cname_domain + "\n", encoding="utf-8")

    # Also bundle gzipped WASM + LICENSE into packages/smol-img-next for local tests & npm publishing
    npm_pkg_dir = ROOT / "packages/smol-img-next"
    if npm_pkg_dir.exists():
        wasm_dir = npm_pkg_dir / "wasm"
        wasm_dir.mkdir(parents=True, exist_ok=True)
        (wasm_dir / "smol_img.wasm.gz").write_bytes(wasm_gz)
        license_src = ROOT / "LICENSE"
        if license_src.exists():
            (npm_pkg_dir / "LICENSE").write_bytes(license_src.read_bytes())

    print(f"WASM raw:      {len(wasm_bytes)/1024:.1f} KB")
    print(f"WASM gzipped:  {len(wasm_gz)/1024:.1f} KB")
    print(f"Mascot PNG:    {len(mascot_bytes)/1024:.1f} KB")
    print(f"Single HTML:   {OUT_PATH} ({OUT_PATH.stat().st_size/1024:.1f} KB)")


if __name__ == "__main__":
    main()
