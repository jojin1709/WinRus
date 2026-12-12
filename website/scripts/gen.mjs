// Generates src/data/generated.json from ROADMAP.md + test-results.json
// so the site's roadmap/stats pages can never go stale.
import { readFileSync, writeFileSync, mkdirSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const root = join(here, '..', '..');

const roadmap = readFileSync(join(root, 'ROADMAP.md'), 'utf8');
const results = JSON.parse(readFileSync(join(root, 'test-results.json'), 'utf8'));

const stages = [];
let cur = null;
for (const line of roadmap.split(/\r?\n/)) {
  const h = line.match(/^## (Stage (\d+)|Quality pass|Completed)\b[^\n]*/);
  if (h) {
    if (cur) stages.push(cur);
    cur = {
      id: h[2] ? `stage-${h[2]}` : h[1].toLowerCase().replace(/\s+/g, '-'),
      title: line.replace(/^##\s*/, '').trim(),
      done: 0,
      total: 0,
    };
    continue;
  }
  if (cur && /^- \[[x ]\]/.test(line)) {
    cur.total += 1;
    if (line.startsWith('- [x]')) cur.done += 1;
  }
}
if (cur) stages.push(cur);

const numbered = stages.filter((s) => /^stage-\d+$/.test(s.id));
const completedStages = numbered.filter((s) => s.total > 0 && s.done === s.total).length;
const testEntries = Object.entries(results.tests ?? {});
const testsPass = testEntries.filter(([, v]) => v === 'PASS').length;

const out = {
  stages: stages.map((s) => ({ ...s, complete: s.total > 0 && s.done === s.total })),
  numberedStages: numbered.length,
  completedStages,
  bootSeconds: results.bootSeconds ?? null,
  bootSource: results.bootSource ?? '',
  dragTest9Seconds: results.dragTest9Seconds ?? null,
  testsTotal: testEntries.length,
  testsPass,
  tests: results.tests ?? {},
};

mkdirSync(join(here, '..', 'src', 'data'), { recursive: true });
writeFileSync(join(here, '..', 'src', 'data', 'generated.json'), JSON.stringify(out, null, 2) + '\n');
console.log(`gen: ${completedStages}/${numbered.length} stages complete, ${testsPass}/${testEntries.length} tests passing`);
