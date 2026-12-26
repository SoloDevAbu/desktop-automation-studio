#!/usr/bin/env node
// Reports the gzip size of every JS chunk in the production build and enforces the budget for
// the JS a first paint needs ("initial JS": the entry script plus everything index.html
// preloads). Lazy chunks are listed but not budgeted.
//
//   node scripts/bundle-size.mjs [--dist dist] [--budget-kb 200] [--summary] [--json]
//
// --summary also writes the table to $GITHUB_STEP_SUMMARY when that is set.
// Exit code 1 when the initial JS is over the budget, 2 when the build output is missing.
import { readFileSync, readdirSync, appendFileSync, existsSync } from 'node:fs';
import { join, posix } from 'node:path';
import { gzipSync } from 'node:zlib';

const args = process.argv.slice(2);
const option = (name, fallback) => {
  const at = args.indexOf(name);
  return at >= 0 && args[at + 1] !== undefined ? args[at + 1] : fallback;
};
const dist = option('--dist', 'dist');
const budgetKb = Number(option('--budget-kb', '200'));
const indexPath = join(dist, 'index.html');

if (!existsSync(indexPath)) {
  console.error(`${indexPath} not found. Run "pnpm exec vite build" first.`);
  process.exit(2);
}

// What the browser fetches before the app can render: <script src> and <link rel=modulepreload>.
const html = readFileSync(indexPath, 'utf8');
const initial = new Set();
for (const tag of html.match(/<(?:script|link)\b[^>]*>/g) ?? []) {
  const isScript = tag.startsWith('<script');
  if (!isScript && !/rel=["']?modulepreload/.test(tag)) continue;
  const url = tag.match(/\b(?:src|href)=["']([^"']+\.js)["']/)?.[1];
  if (url) initial.add(posix.normalize(url.replace(/^\.?\//, '')));
}

const walk = (dir, prefix = '') =>
  readdirSync(join(dist, dir), { withFileTypes: true }).flatMap((entry) => {
    const rel = posix.join(prefix, entry.name);
    return entry.isDirectory() ? walk(join(dir, entry.name), rel) : [rel];
  });

const chunks = walk('')
  .filter((file) => file.endsWith('.js'))
  .map((file) => {
    const raw = readFileSync(join(dist, file));
    return {
      file,
      raw: raw.length,
      gzip: gzipSync(raw, { level: 9 }).length,
      initial: initial.has(file),
    };
  })
  .sort((a, b) => Number(b.initial) - Number(a.initial) || b.gzip - a.gzip);

const missing = [...initial].filter((file) => !chunks.some((chunk) => chunk.file === file));
if (initial.size === 0 || missing.length > 0) {
  console.error(
    `Could not resolve the initial scripts of ${indexPath}: ${missing.join(', ') || 'none found'}`,
  );
  process.exit(2);
}

const kb = (bytes) => (bytes / 1024).toFixed(1);
const sum = (list, key) => list.reduce((total, chunk) => total + chunk[key], 0);
const initialGzip = sum(
  chunks.filter((chunk) => chunk.initial),
  'gzip',
);
const lazyGzip = sum(
  chunks.filter((chunk) => !chunk.initial),
  'gzip',
);
const over = initialGzip > budgetKb * 1024;

if (args.includes('--json')) {
  console.log(JSON.stringify({ budgetKb, initialGzip, lazyGzip, over, chunks }, null, 2));
} else {
  const lines = [
    '| Chunk | Loaded | Raw KB | Gzip KB |',
    '|---|---|---:|---:|',
    ...chunks.map(
      (c) => `| \`${c.file}\` | ${c.initial ? 'initial' : 'lazy'} | ${kb(c.raw)} | ${kb(c.gzip)} |`,
    ),
    `| **Initial JS** | | | **${kb(initialGzip)}** (budget ${budgetKb}) |`,
    `| All lazy chunks | | | ${kb(lazyGzip)} |`,
  ];
  console.log(lines.join('\n'));
  if (args.includes('--summary') && process.env.GITHUB_STEP_SUMMARY) {
    appendFileSync(process.env.GITHUB_STEP_SUMMARY, `### JS bundle size\n\n${lines.join('\n')}\n`);
  }
}

if (over) {
  const message = `Initial JS is ${kb(initialGzip)} KB gzip, over the ${budgetKb} KB budget.`;
  console.error(process.env.GITHUB_ACTIONS ? `::error::${message}` : message);
  process.exit(1);
}
