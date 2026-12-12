// Internal link/asset checker for the built site (dist/).
// Scans every HTML file for href/src targets that stay inside the
// site and verifies the referenced file exists in dist/.
import { readFileSync, readdirSync, existsSync, statSync } from 'node:fs';
import { join, dirname, resolve, relative } from 'node:path';

const dist = join(process.cwd(), 'dist');
const base = '/WinRus';

function walk(dir) {
  const out = [];
  for (const e of readdirSync(dir, { withFileTypes: true })) {
    const p = join(dir, e.name);
    if (e.isDirectory()) out.push(...walk(p));
    else if (e.name.endsWith('.html')) out.push(p);
  }
  return out;
}

let checked = 0;
const broken = [];
for (const file of walk(dist)) {
  const html = readFileSync(file, 'utf8');
  const attrs = [...html.matchAll(/(?:href|src)="([^"]+)"/g)].map((m) => m[1]);
  for (const raw of attrs) {
    if (/^(https?:|mailto:|tel:|data:|#)/.test(raw)) continue;
    const urlPath = raw.split('#')[0].split('?')[0];
    if (!urlPath) continue;
    checked++;
    let target;
    if (urlPath.startsWith(base + '/') || urlPath === base) {
      target = join(dist, urlPath.slice(base.length) || 'index.html');
    } else if (urlPath.startsWith('/')) {
      continue; // absolute path outside base (should not happen)
    } else {
      target = resolve(dirname(file), urlPath);
    }
    const candidates = [target, join(target, 'index.html')];
    if (!candidates.some((c) => existsSync(c) && statSync(c).isFile())) {
      broken.push(`${relative(dist, file)} -> ${raw}`);
    }
  }
}

console.log(`check-links: ${checked} internal targets checked`);
if (broken.length) {
  console.error(`BROKEN (${broken.length}):`);
  for (const b of broken) console.error('  ' + b);
  process.exit(1);
}
console.log('check-links: all internal links resolve');
