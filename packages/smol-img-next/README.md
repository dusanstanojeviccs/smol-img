# smol-img-next

Build-time perceptual image minifier plugin for **Next.js** powered by [**smol-img**](https://smol-img.com) (**SSIMULACRA2** + **Butteraugli** WebAssembly engine, zero native dependencies, content-addressed `.next/cache/smol-img` caching).

## Install

```sh
npm install -D smol-img-next
```

## Usage

### Option 1: Webpack plugin (`next.config.mjs` / `next.config.ts`)
Automatically minifies all imported `.png`, `.jpg`, `.jpeg`, and `.webp` assets during `next build`:

```js
import { withSmolImg } from 'smol-img-next';

export default withSmolImg({
  // your Next.js config
});
```

### Option 2: Turbopack / `public/` / static export (`postbuild`)
Works identically with Next.js 15/16 Turbopack or `output: 'export'`:

```json
{
  "scripts": {
    "build": "next build",
    "postbuild": "smol-img-next --dir out"
  }
}
```

Or optimize `public/` directly (cached in `.next/cache/smol-img` so unchanged files are skipped in `<1ms`):

```sh
npx smol-img-next --dir public
```

### Options

```js
withSmolImg(nextConfig, {
  preset: 'balanced', // 'balanced' | 'visually-lossless' | 'strict' | 'lossless'
  ultra: false,       // enable Zopfli PNG + exhaustive MozJPEG trellis
  cacheDir: '.next/cache/smol-img',
  runInDev: false,    // skip during `next dev`
});
```

## License

MIT
