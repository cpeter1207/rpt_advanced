import { writeFileSync } from 'node:fs';
import { join } from 'node:path';

const directory = process.env.RPT_CONSOLE_UNIT_COVERAGE;
if (directory) process.once('exit', () => {
  const counters = globalThis.__coverage__;
  if (counters && Object.keys(counters).length) {
    writeFileSync(join(directory, `${process.pid}.json`), JSON.stringify(counters));
  }
});
