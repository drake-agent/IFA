import { spawn } from 'node:child_process';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { env } from './settings.mjs';

const __dirname = dirname(fileURLToPath(import.meta.url));
const RENDER_SCRIPT = resolve(__dirname, '..', 'som', 'render_som.py');

/**
 * Render an annotated Set-of-Mark PNG via `app-api/som/render_som.py`.
 */
export function renderSomImage(
  { inputPng = null, outputPng, screen, marks, wireframe = false },
  { pythonBin = env('PYTHON_BIN'), timeoutMs = 15_000 } = {},
) {
  return new Promise((resolvePromise, rejectPromise) => {
    const child = spawn(pythonBin, [RENDER_SCRIPT], { stdio: ['pipe', 'pipe', 'pipe'] });
    let stdout = '';
    let stderr = '';
    let settled = false;

    const timer = setTimeout(() => {
      if (settled) return;
      settled = true;
      child.kill('SIGTERM');
      rejectPromise(new Error(`SoM PNG renderer exceeded ${timeoutMs}ms`));
    }, timeoutMs);

    child.stdout.on('data', (c) => {
      stdout += c.toString('utf8');
    });
    child.stderr.on('data', (c) => {
      stderr += c.toString('utf8');
    });
    child.on('error', (err) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      rejectPromise(new Error(`Failed to spawn ${pythonBin} for SoM rendering: ${err.message}`));
    });
    child.on('close', (code) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      if (code !== 0) {
        rejectPromise(new Error(`SoM renderer failed (code ${code}): ${stderr.trim() || stdout.trim()}`));
        return;
      }
      try {
        resolvePromise(JSON.parse(stdout.trim()));
      } catch (e) {
        rejectPromise(new Error(`Invalid JSON from SoM renderer: ${e.message}`));
      }
    });

    child.stdin.write(JSON.stringify({ inputPng, outputPng, screen, marks, wireframe }));
    child.stdin.end();
  });
}
