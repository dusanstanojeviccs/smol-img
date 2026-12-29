export type SmolPreset = 'balanced' | 'visually-lossless' | 'strict' | 'lossless';
export type SmolFormat = 'original' | 'png' | 'jpeg' | 'webp';

export interface SmolNextOptions {
  /** Enable or disable build-time minification (default: true). */
  enabled?: boolean;
  /** Perceptual quality preset (default: 'balanced'). */
  preset?: SmolPreset;
  /** Enable Zopfli PNG / ProgressiveSmallest JPEG / max effort WebP (default: false). */
  ultra?: boolean;
  /** Content-addressed cache directory, or false to disable (default: '.next/cache/smol-img'). */
  cacheDir?: string | false;
  /** Also run during `next dev` (default: false). */
  runInDev?: boolean;
  /** Suppress summary log output (default: false). */
  quiet?: boolean;
}

export interface SmolMinifyResult {
  bytes: Buffer;
  result: {
    input_format: string;
    output_format: string;
    width: number;
    height: number;
    original_bytes: number;
    minified_bytes: number;
    saved_bytes: number;
    saved_percent: number;
    kept_original: boolean;
    score: {
      ssimulacra2: number;
      butteraugli_pnorm3: number;
      butteraugli_max: number;
      psnr_db: number | null;
    };
    verdict: string;
    strategy: string;
  };
}

export function withSmolImg<T extends Record<string, any>>(
  nextConfig?: T,
  options?: SmolNextOptions
): T;

export function minifyBuffer(
  input: Buffer | Uint8Array,
  options?: { preset?: SmolPreset; format?: SmolFormat; ultra?: boolean }
): Promise<SmolMinifyResult>;

export function minifyBufferCached(
  input: Buffer | Uint8Array,
  options?: { preset?: SmolPreset; format?: SmolFormat; ultra?: boolean; cacheDir?: string | null }
): Promise<SmolMinifyResult & { cached: boolean }>;

export function minifyDirectory(
  dir: string,
  options?: { preset?: SmolPreset; format?: SmolFormat; ultra?: boolean; cacheDir?: string | null; quiet?: boolean }
): Promise<{
  files: number;
  cached: number;
  totalBefore: number;
  totalAfter: number;
  saved: number;
  pct: number;
}>;

export default withSmolImg;
