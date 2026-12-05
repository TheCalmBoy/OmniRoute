/**
 * Native hot-path bridge.
 *
 * The Rust ports under native/ are optional accelerators. Nothing here may
 * make the app fail: if a .node is missing, built for the wrong platform, or
 * has a different signature than expected, we fall back to the TypeScript
 * implementation. The hybrid is therefore always at least as correct as the
 * pure-TS app, and faster when the addons are present.
 *
 * Kill switch: set OMNIROUTE_DISABLE_NATIVE=1 to force pure TypeScript.
 */

import { createRequire } from 'node:module';
import { existsSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const require_ = createRequire(import.meta.url);
const HERE = dirname(fileURLToPath(import.meta.url));
const LIB = join(HERE, '..', 'lib');

type NativeFn = (...args: unknown[]) => unknown;

interface NativeModule {
  name: string;
  file: string;
  fn: NativeFn | null;
  error: string | null;
}

const disabled = process.env.OMNIROUTE_DISABLE_NATIVE === '1';

function loadOne(name: string, exportName: string): NativeModule {
  const file = join(LIB, `${name}.node`);
  if (disabled) {
    return { name, file, fn: null, error: 'disabled via OMNIROUTE_DISABLE_NATIVE' };
  }
  if (!existsSync(file)) {
    return { name, file, fn: null, error: 'not built' };
  }
  try {
    const mod = require_(file) as Record<string, unknown>;
    const fn = mod[exportName];
    if (typeof fn !== 'function') {
      return { name, file, fn: null, error: `missing export ${exportName}` };
    }
    return { name, file, fn: fn as NativeFn, error: null };
  } catch (err) {
    return { name, file, fn: null, error: err instanceof Error ? err.message : String(err) };
  }
}

const modules: Record<string, NativeModule> = {
  applyLiteCompression: loadOne('applyLiteCompression', 'applyLiteCompression'),
  estimateCompressionTokens: loadOne('estimateCompressionTokens', 'estimateCompressionTokens'),
  encodedStringLength: loadOne('encodedStringLength', 'encodedStringLength'),
};

/** True when at least one native accelerator loaded. */
export function nativeAvailable(): boolean {
  return Object.values(modules).some((m) => m.fn !== null);
}

/** Diagnostic snapshot — used by /health or a debug endpoint. */
export function nativeStatus(): Array<{ name: string; loaded: boolean; error: string | null }> {
  return Object.values(modules).map((m) => ({
    name: m.name,
    loaded: m.fn !== null,
    error: m.error,
  }));
}

/**
 * Run the Rust implementation if it loaded; otherwise run the TS fallback.
 * Any throw from the native side is caught and retried on the TS path, so a
 * mis-built addon degrades to "slower" and never to "broken".
 */
export function withNative<T>(name: string, tsFallback: () => T, nativeArgs: unknown[]): T {
  const mod = modules[name];
  if (mod?.fn) {
    try {
      return mod.fn(...nativeArgs) as T;
    } catch {
      // fall through to the TS implementation
    }
  }
  return tsFallback();
}

export const native = modules;
