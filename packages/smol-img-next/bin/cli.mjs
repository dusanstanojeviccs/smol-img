#!/usr/bin/env node
import path from 'node:path';
import { minifyDirectory } from '../src/engine.mjs';

const args = process.argv.slice(2);
let dirs = [];
let preset = 'balanced';
let ultra = false;
let cacheDir = path.join(process.cwd(), '.next', 'cache', 'smol-img');
let quiet = false;

for (let i = 0; i < args.length; i++) {
  const a = args[i];
  if (a === '--dir' || a === '-d') {
    dirs.push(args[++i]);
  } else if (a === '--preset' || a === '-p') {
    preset = args[++i];
  } else if (a === '--ultra') {
    ultra = true;
  } else if (a === '--cache-dir') {
    cacheDir = args[++i];
  } else if (a === '--no-cache') {
    cacheDir = null;
  } else if (a === '--quiet' || a === '-q') {
    quiet = true;
  } else if (a === '--help' || a === '-h') {
    console.log(`smol-img-next — Build-time perceptual image minifier for Next.js (WASM)

Usage:
  smol-img-next --dir <path> [--dir <path>...] [options]

Options:
  -d, --dir <path>      Directory to minify in place (default: public)
  -p, --preset <name>   balanced (default) | visually-lossless | strict | lossless
      --ultra           Enable Zopfli PNG / ProgressiveSmallest JPEG
      --cache-dir <dir> Content-hash cache dir (default: .next/cache/smol-img)
      --no-cache        Disable disk cache
  -q, --quiet           Suppress output
`);
    process.exit(0);
  } else if (!a.startsWith('-')) {
    dirs.push(a);
  }
}

if (dirs.length === 0) dirs = ['public'];

let grandBefore = 0;
let grandAfter = 0;
let grandFiles = 0;
let grandCached = 0;

for (const dir of dirs) {
  const resolved = path.resolve(process.cwd(), dir);
  const stats = await minifyDirectory(resolved, { preset, ultra, cacheDir, quiet });
  grandBefore += stats.totalBefore;
  grandAfter += stats.totalAfter;
  grandFiles += stats.files;
  grandCached += stats.cached;
}

if (!quiet) {
  const saved = Math.max(0, grandBefore - grandAfter);
  const pct = grandBefore > 0 ? ((saved / grandBefore) * 100).toFixed(1) : '0.0';
  console.log(
    `[smol-img-next] melted ${grandFiles} image(s): ${(grandBefore / 1024).toFixed(1)} KB -> ${(grandAfter / 1024).toFixed(1)} KB (-${(saved / 1024).toFixed(1)} KB, -${pct}%)` +
      (grandCached > 0 ? ` (${grandCached} cached)` : '')
  );
}
