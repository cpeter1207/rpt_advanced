import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import process from 'node:process';
import { test as base } from '@playwright/test';

export { expect } from '@playwright/test';

const directory = process.env.RPT_CONSOLE_BROWSER_COVERAGE;

export const test = directory ? base.extend({
  sourceCounters: [async ({ page }, use) => {
    let documents = 0;
    await page.exposeBinding('__rptCoverageDocument', ({ frame }) => {
      if (frame === page.mainFrame()) documents++;
    });
    await page.addInitScript(() => globalThis.__rptCoverageDocument());
    await use();
    const counters = await page.evaluate(() => globalThis.__coverage__);
    assert.equal(documents, 1, 'Browser source counters must be captured before replacing the application document');
    assert(counters && Object.keys(counters).length, 'The browser did not load instrumented source');
    writeFileSync(join(directory, `${randomUUID()}.json`), JSON.stringify(counters));
  }, { auto: true }],
}) : base;
