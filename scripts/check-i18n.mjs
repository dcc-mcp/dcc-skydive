#!/usr/bin/env node
/**
 * Fails when user-facing source still hardcodes CJK text instead of using the
 * locale catalogs in `hud/locales/<lang>/<module>.json`.
 *
 * Data that must stay in a specific language (speech-recognition vocabulary,
 * model prompt examples) is exempt with an `i18n-allow` comment on the line,
 * or `i18n-allow-file` near the top of a lexicon file. Rust test modules
 * (after a top-level `#[cfg(test)]`) and `*.test.ts` files are ignored.
 *
 * Usage: node scripts/check-i18n.mjs [--summary] [paths...]
 */
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const CJK = /[\u3000-\u303f\u3400-\u4dbf\u4e00-\u9fff\uff00-\uffef]/;
const COMMENT = /^\s*(\/\/|\/\*|\*|<!--|#(?!\[))/;
const DEFAULT_ROOTS = ['hud/src', 'src', 'hud/web', 'hud/assets'];
const ASSETS = new Set(['buddy.js', 'hud.html', 'overlay.html', 'i18n.js']);
const PINNED_FILES = loadPinnedFiles();

function loadPinnedFiles() {
  const sourcesPath = path.join(ROOT, 'hud', 'assets', 'sources.json');
  if (!fs.existsSync(sourcesPath)) return new Set();
  const manifest = JSON.parse(fs.readFileSync(sourcesPath, 'utf8'));
  return new Set((manifest.files || []).map((entry) => `hud/${entry.file}`.replace(/\\/g, '/')));
}

function walk(dir, out) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    if (entry.name === 'node_modules' || entry.name === 'target') continue;
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) walk(full, out);
    else out.push(full);
  }
  return out;
}

function eligible(file) {
  const rel = path.relative(ROOT, file).replace(/\\/g, '/');
  if (PINNED_FILES.has(rel)) return false;
  if (rel.startsWith('hud/assets/')) return ASSETS.has(path.basename(file));
  if (/\.test\.tsx?$/.test(rel) || rel.endsWith('/tests.rs') || rel.includes('/tests/')) return false;
  return /\.(rs|ts|tsx)$/.test(rel);
}

function scan(file) {
  const lines = fs.readFileSync(file, 'utf8').split(/\r?\n/);
  if (lines.slice(0, 15).some((l) => l.includes('i18n-allow-file'))) return [];
  const hits = [];
  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i];
    if (file.endsWith('.rs') && /^#\[cfg\(test\)\]/.test(line)) break;
    if (!CJK.test(line) || line.includes('i18n-allow') || COMMENT.test(line)) continue;
    hits.push({ line: i + 1, text: line.trim().slice(0, 140) });
  }
  return hits;
}

const args = process.argv.slice(2);
const summary = args.includes('--summary');
const targets = args.filter((a) => !a.startsWith('--'));
const files = (targets.length ? targets : DEFAULT_ROOTS)
  .map((p) => path.resolve(ROOT, p))
  .flatMap((p) => (fs.statSync(p).isDirectory() ? walk(p, []) : [p]))
  .filter(eligible);

let total = 0;
for (const file of files) {
  const hits = scan(file);
  if (!hits.length) continue;
  total += hits.length;
  const rel = path.relative(ROOT, file).replace(/\\/g, '/');
  if (summary) console.log(`${String(hits.length).padStart(5)}  ${rel}`);
  else for (const h of hits) console.log(`${rel}:${h.line}: ${h.text}`);
}
console.log(total ? `\n${total} hardcoded CJK line(s); move them to hud/locales.` : 'No hardcoded CJK UI text.');
process.exit(total ? 1 : 0);
