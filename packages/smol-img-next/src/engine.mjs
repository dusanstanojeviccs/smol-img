import fs from 'node:fs';
import path from 'node:path';
import zlib from 'node:zlib';
import crypto from 'node:crypto';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const WASM_GZ_PATH = path.resolve(__dirname, '../wasm/smol_img.wasm.gz');

const IMAGE_EXT_RE = /\.(png|jpe?g|webp)$/i;
const dec = new TextDecoder();
const enc = new TextEncoder();

let cachedInstancePromise = null;

async function getWasmInstance() {
  if (!cachedInstancePromise) {
    cachedInstancePromise = (async () => {
      if (!fs.existsSync(WASM_GZ_PATH)) {
        throw new Error(
          `smol-img-next: missing bundled WASM at ${WASM_GZ_PATH}. Run scripts/build_demo.py to build wasm.`
        );
      }
      const wasmBytes = zlib.gunzipSync(fs.readFileSync(WASM_GZ_PATH));
      let inst;
      const imports = {
        env: {
          js_on_progress() {},
        },
      };
      const result = await WebAssembly.instantiate(wasmBytes, imports);
      inst = result.instance;
      return inst;
    })();
  }
  return cachedInstancePromise;
}

/**
 * Minify a single PNG, JPEG, or WebP Buffer/Uint8Array using smol-img's embedded WASM engine.
 *
 * @param {Buffer | Uint8Array} input
 * @param {{ preset?: 'balanced' | 'visually-lossless' | 'strict' | 'lossless', format?: 'original' | 'png' | 'jpeg' | 'webp', ultra?: boolean }} [options]
 * @returns {Promise<{ bytes: Buffer, result: object }>}
 */
export async function minifyBuffer(input, options = {}) {
  const inst = await getWasmInstance();
  const e = inst.exports;
  const inBytes = input instanceof Uint8Array ? input : new Uint8Array(input);
  const optsBytes = enc.encode(
    JSON.stringify({
      preset: options.preset || 'balanced',
      format: options.format || 'original',
      ultra: Boolean(options.ultra),
    })
  );

  const inPtr = e.wasm_alloc(inBytes.length);
  new Uint8Array(e.memory.buffer, inPtr, inBytes.length).set(inBytes);
  const optsPtr = e.wasm_alloc(optsBytes.length);
  new Uint8Array(e.memory.buffer, optsPtr, optsBytes.length).set(optsBytes);

  const rc = e.wasm_minify(inPtr, inBytes.length, optsPtr, optsBytes.length);
  e.wasm_dealloc(inPtr, inBytes.length);
  e.wasm_dealloc(optsPtr, optsBytes.length);

  const raw = new Uint8Array(e.memory.buffer, e.wasm_result_ptr(), e.wasm_result_len()).slice();
  if (rc !== 0) {
    throw new Error(`smol-img-next: ${dec.decode(raw)}`);
  }

  const jlen = new DataView(raw.buffer, raw.byteOffset, raw.byteLength).getUint32(0, true);
  const result = JSON.parse(dec.decode(raw.subarray(4, 4 + jlen)));
  const bytes = Buffer.from(raw.subarray(4 + jlen));
  return { bytes, result };
}

function cacheKey(buf, options) {
  const h = crypto.createHash('sha256');
  // Invalidate cached JPEGs from the pre-orientation, unchecked quality search.
  h.update('smol-img-next-v2:');
  h.update(String(options.preset || 'balanced'));
  h.update(':');
  h.update(String(options.format || 'original'));
  h.update(':');
  h.update(options.ultra ? '1' : '0');
  h.update(':');
  h.update(buf);
  return h.digest('hex');
}

/**
 * Minify a buffer with optional content-addressed disk caching.
 */
export async function minifyBufferCached(buf, options = {}) {
  const cacheDir = options.cacheDir;
  if (cacheDir) {
    const key = cacheKey(buf, options);
    const binPath = path.join(cacheDir, `${key}.bin`);
    const metaPath = path.join(cacheDir, `${key}.json`);
    if (fs.existsSync(binPath) && fs.existsSync(metaPath)) {
      return {
        bytes: fs.readFileSync(binPath),
        result: JSON.parse(fs.readFileSync(metaPath, 'utf8')),
        cached: true,
      };
    }
    const out = await minifyBuffer(buf, options);
    fs.mkdirSync(cacheDir, { recursive: true });
    fs.writeFileSync(binPath, out.bytes);
    fs.writeFileSync(metaPath, JSON.stringify(out.result));
    return { ...out, cached: false };
  }
  const out = await minifyBuffer(buf, options);
  return { ...out, cached: false };
}

function walkImages(dir, out = []) {
  if (!fs.existsSync(dir)) return out;
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    if (entry.name.startsWith('.')) continue;
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      if (entry.name === 'node_modules' || entry.name === '.next') continue;
      walkImages(full, out);
    } else if (entry.isFile() && IMAGE_EXT_RE.test(entry.name)) {
      out.push(full);
    }
  }
  return out;
}

/**
 * Recursively minify all PNG, JPEG, and WebP images in a directory in place.
 *
 * @param {string} dir
 * @param {{ preset?: string, format?: string, ultra?: boolean, cacheDir?: string, quiet?: boolean }} [options]
 */
export async function minifyDirectory(dir, options = {}) {
  const files = walkImages(dir);
  let totalBefore = 0;
  let totalAfter = 0;
  let cachedCount = 0;
  let processed = 0;

  for (const file of files) {
    const orig = fs.readFileSync(file);
    totalBefore += orig.length;
    try {
      const { bytes, cached } = await minifyBufferCached(orig, options);
      if (cached) cachedCount++;
      if (bytes.length < orig.length) {
        fs.writeFileSync(file, bytes);
        totalAfter += bytes.length;
      } else {
        totalAfter += orig.length;
      }
      processed++;
    } catch (err) {
      totalAfter += orig.length;
      if (!options.quiet) {
        console.warn(`[smol-img-next] skipped ${file}: ${err.message}`);
      }
    }
  }

  const saved = Math.max(0, totalBefore - totalAfter);
  const pct = totalBefore > 0 ? (saved / totalBefore) * 100 : 0;
  return { files: processed, cached: cachedCount, totalBefore, totalAfter, saved, pct };
}
