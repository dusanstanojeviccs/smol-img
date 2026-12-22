import path from 'node:path';
import { minifyBuffer, minifyBufferCached, minifyDirectory } from './engine.mjs';

const IMAGE_ASSET_RE = /\.(png|jpe?g|webp)$/i;

class SmolImgWebpackPlugin {
  constructor(options) {
    this.options = options;
  }

  apply(compiler) {
    const { webpack } = compiler;
    const RawSource = webpack?.sources?.RawSource;
    const stage =
      webpack?.Compilation?.PROCESS_ASSETS_STAGE_OPTIMIZE_SIZE ?? 400;

    compiler.hooks.thisCompilation.tap('SmolImgWebpackPlugin', (compilation) => {
      compilation.hooks.processAssets.tapPromise(
        { name: 'SmolImgWebpackPlugin', stage },
        async (assets) => {
          const names = Object.keys(assets).filter((name) => IMAGE_ASSET_RE.test(name));
          if (names.length === 0) return;

          let totalBefore = 0;
          let totalAfter = 0;
          let cacheHits = 0;

          for (const name of names) {
            const asset = compilation.getAsset(name);
            if (!asset) continue;
            const raw = asset.source.source();
            const buf = Buffer.isBuffer(raw) ? raw : Buffer.from(raw);
            totalBefore += buf.length;

            try {
              const { bytes, cached } = await minifyBufferCached(buf, this.options);
              if (cached) cacheHits++;
              if (bytes.length < buf.length) {
                const nextSource = RawSource
                  ? new RawSource(bytes)
                  : { source: () => bytes, size: () => bytes.length };
                compilation.updateAsset(name, nextSource);
                totalAfter += bytes.length;
              } else {
                totalAfter += buf.length;
              }
            } catch (err) {
              totalAfter += buf.length;
              if (!this.options.quiet) {
                console.warn(`[smol-img-next] skipped ${name}: ${err.message}`);
              }
            }
          }

          if (!this.options.quiet && totalBefore > 0) {
            const saved = Math.max(0, totalBefore - totalAfter);
            const pct = ((saved / totalBefore) * 100).toFixed(1);
            const kb = (saved / 1024).toFixed(1);
            console.log(
              `[smol-img-next] melted ${names.length} asset(s): -${kb} KB (-${pct}%)` +
                (cacheHits > 0 ? ` (${cacheHits} cached)` : '')
            );
          }
        }
      );
    });
  }
}

/**
 * Wrap your Next.js config to perceptually minify PNG, JPEG, and WebP assets at build time
 * using smol-img's embedded SSIMULACRA2 + Butteraugli WebAssembly engine.
 *
 * Works out of the box with zero native binaries. Uses a SHA-256 disk cache in
 * `.next/cache/smol-img` so incremental builds stay instant.
 *
 * @param {import('next').NextConfig} [nextConfig]
 * @param {{
 *   enabled?: boolean,
 *   preset?: 'balanced' | 'visually-lossless' | 'strict' | 'lossless',
 *   ultra?: boolean,
 *   cacheDir?: string,
 *   runInDev?: boolean,
 *   quiet?: boolean
 * }} [smolOptions]
 */
export function withSmolImg(nextConfig = {}, smolOptions = {}) {
  const opts = {
    enabled: smolOptions.enabled !== false,
    preset: smolOptions.preset || 'balanced',
    format: 'original',
    ultra: Boolean(smolOptions.ultra),
    cacheDir:
      smolOptions.cacheDir === false
        ? null
        : smolOptions.cacheDir || path.join(process.cwd(), '.next', 'cache', 'smol-img'),
    runInDev: Boolean(smolOptions.runInDev),
    quiet: Boolean(smolOptions.quiet),
  };

  if (!opts.enabled) return nextConfig;

  const userWebpack = nextConfig.webpack;

  return {
    ...nextConfig,
    webpack(config, context) {
      const nextCfg =
        typeof userWebpack === 'function' ? userWebpack(config, context) : config;

      if (!context.isServer && (!context.dev || opts.runInDev)) {
        nextCfg.plugins = nextCfg.plugins || [];
        nextCfg.plugins.push(new SmolImgWebpackPlugin(opts));
      }

      return nextCfg;
    },
  };
}

export { minifyBuffer, minifyBufferCached, minifyDirectory, SmolImgWebpackPlugin };
export default withSmolImg;
