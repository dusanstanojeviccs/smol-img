import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { withSmolImg, minifyBuffer, minifyDirectory } from '../src/index.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const MASCOT_PNG = path.resolve(__dirname, '../../../assets/smol.png');

test('minifyBuffer melts a PNG in WASM with SSIMULACRA2 >= 82', async () => {
  const input = fs.readFileSync(MASCOT_PNG);
  const { bytes, result } = await minifyBuffer(input, { preset: 'balanced' });
  assert.ok(bytes.length <= input.length, 'should never inflate');
  assert.ok(result.score.ssimulacra2 >= 82.0, `SSIM2 too low: ${result.score.ssimulacra2}`);
});

test('the WASM bundle rejects lossless conversion into JPEG', async () => {
  const input = fs.readFileSync(MASCOT_PNG);
  await assert.rejects(minifyBuffer(input, { preset: 'lossless', format: 'jpeg' }), /lossless/i);
});

test('minifyDirectory caches results by SHA-256 on second run', async () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'smol-next-test-'));
  const imgDir = path.join(tmp, 'public');
  const cacheDir = path.join(tmp, 'cache');
  fs.mkdirSync(imgDir, { recursive: true });
  fs.copyFileSync(MASCOT_PNG, path.join(imgDir, 'smol.png'));

  try {
    const first = await minifyDirectory(imgDir, { preset: 'balanced', cacheDir, quiet: true });
    assert.equal(first.files, 1);
    assert.equal(first.cached, 0);

    // Re-copy original to verify cache hit avoids re-running WASM
    fs.copyFileSync(MASCOT_PNG, path.join(imgDir, 'smol.png'));
    const second = await minifyDirectory(imgDir, { preset: 'balanced', cacheDir, quiet: true });
    assert.equal(second.files, 1);
    assert.equal(second.cached, 1);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('withSmolImg attaches webpack plugin on production client builds only', async () => {
  const cfg = withSmolImg({}, { quiet: true, cacheDir: false });
  assert.equal(typeof cfg.webpack, 'function');

  const devOut = cfg.webpack({ plugins: [] }, { dev: true, isServer: false });
  assert.equal(devOut.plugins.length, 0, 'should skip dev builds');

  const srvOut = cfg.webpack({ plugins: [] }, { dev: false, isServer: true });
  assert.equal(srvOut.plugins.length, 0, 'should skip server builds');

  const prodOut = cfg.webpack({ plugins: [] }, { dev: false, isServer: false });
  assert.equal(prodOut.plugins.length, 1, 'should attach SmolImgWebpackPlugin');

  // Exercise the plugin's processAssets hook with a mock Webpack compiler
  const orig = fs.readFileSync(MASCOT_PNG);
  let updatedBuf = null;
  let tapHandler = null;
  const mockCompilation = {
    hooks: {
      processAssets: {
        tapPromise(_opts, fn) {
          tapHandler = fn;
        },
      },
    },
    getAsset() {
      return { source: { source: () => orig } };
    },
    updateAsset(_name, src) {
      updatedBuf = src.source();
    },
  };
  const mockCompiler = {
    webpack: {},
    hooks: {
      thisCompilation: {
        tap(_name, fn) {
          fn(mockCompilation);
        },
      },
    },
  };

  prodOut.plugins[0].apply(mockCompiler);
  assert.ok(tapHandler, 'expected processAssets hook');
  await tapHandler({ 'static/media/smol.png': {} });
  if (updatedBuf) {
    assert.ok(updatedBuf.length < orig.length);
  }
});
