import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import process from 'node:process';
import { test as base } from '@playwright/test';

export { expect } from '@playwright/test';

const directory = process.env.RPT_CONSOLE_BROWSER_COVERAGE;

function restoreCounters(sources, documentCounts) {
  return Object.fromEntries(Object.entries(documentCounts).map(([path, counts]) => {
    const coverage = sources[path];
    return [path, {
      ...coverage,
      s: { ...coverage.s, ...counts.s },
      f: { ...coverage.f, ...counts.f },
      b: { ...coverage.b, ...counts.b },
    }];
  }));
}

export const test = directory ? base.extend({
  sourceCounters: [async ({ page }, use, { testId }) => {
    const documents = new Set();
    const storageKey = '__rptCoverageArchive';
    await page.exposeBinding('__rptCoverageDocument', ({ frame }, id) => {
      if (frame === page.mainFrame()) documents.add(id);
    });
    await page.addInitScript((key) => {
      if (window !== window.top) return;
      const id = globalThis.__rptCoverageIdentity = crypto.randomUUID();
      void globalThis.__rptCoverageDocument(id);
      // Navigation can destroy the context before Playwright receives a binding call.
      // Archive synchronously, sharing source maps across documents in the test tab.
      window.addEventListener('pagehide', () => {
        const archive = JSON.parse(sessionStorage.getItem(key) || '{"sources":{},"documents":{}}');
        const documentCounts = archive.documents[id] = {};
        for (const [path, coverage] of Object.entries(globalThis.__coverage__ ?? {})) {
          const source = archive.sources[path];
          if (source && source.hash !== coverage.hash) throw new Error('Coverage maps changed for ' + path);
          const sparse = counts => Object.fromEntries(Object.entries(counts)
            .filter(([, count]) => Array.isArray(count) ? count.some(Boolean) : count > 0));
          const zero = counts => Object.fromEntries(Object.entries(counts)
            .map(([id, count]) => [id, Array.isArray(count) ? count.map(() => 0) : 0]));
          archive.sources[path] ??= {
            ...coverage, s: zero(coverage.s), f: zero(coverage.f), b: zero(coverage.b),
          };
          documentCounts[path] = { s: sparse(coverage.s), f: sparse(coverage.f), b: sparse(coverage.b) };
        }
        sessionStorage.setItem(key, JSON.stringify(archive));
      });
    }, storageKey);
    await use();
    // A JSON string avoids Playwright's recursive encoding of every source map entry.
    const current = JSON.parse(await page.evaluate(key => JSON.stringify({
      id: globalThis.__rptCoverageIdentity,
      counters: globalThis.__coverage__,
      archive: JSON.parse(sessionStorage.getItem(key) || '{"sources":{},"documents":{}}'),
    }), storageKey));
    assert(documents.size, 'No browser documents ran the coverage fixture');
    assert(documents.has(current.id), 'The current document was not tracked for coverage');
    const reports = [];
    for (const id of documents) {
      const counters = id === current.id ? current.counters : current.archive.documents[id] &&
        restoreCounters(current.archive.sources, current.archive.documents[id]);
      assert(counters && Object.keys(counters).length, 'A browser document did not report instrumented source counters');
      reports.push(counters);
    }
    writeFileSync(join(directory, `${testId}.json`), JSON.stringify(reports), { flag: 'wx' });
  }, { auto: true }],
}) : base;
