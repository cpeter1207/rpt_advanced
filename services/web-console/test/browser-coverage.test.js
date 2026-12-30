import assert from 'node:assert/strict';
import test from 'node:test';
import { browserTestIds, proveShardPartition } from '../scripts/browser-coverage.js';

const spec = (id, status = 'passed') => ({
  id, tests: [{ expectedStatus: 'passed', results: [{ status, retry: 0 }] }],
});
const report = (...specs) => ({ errors: [], suites: [{ specs: [], suites: [{ specs }] }] });

test('the coverage gate requires an exact disjoint partition of discovered browser cases', () => {
  const full = browserTestIds(report(spec('alpha'), spec('beta')), true);
  const one = { tests: report(spec('alpha')), reports: ['alpha'] };
  const two = { tests: report(spec('beta')), reports: ['beta'] };
  assert.deepEqual(proveShardPartition(full, [one, two]), [1, 1]);
  assert.throws(() => proveShardPartition(full, [one]), /Incomplete/);
  assert.throws(() => proveShardPartition(full, [one, one]), /disjoint/);
  assert.throws(() => proveShardPartition(full, [one, { ...two, reports: [] }]), /coverage reports/);
  assert.throws(() => proveShardPartition(full, [one, { ...two, reports: ['beta', 'beta'] }]), /coverage reports/);
  assert.throws(() => proveShardPartition([...full, 'gamma'], [one, two]), /disjoint/);
});

test('unexpected results and duplicate test IDs cannot qualify a shard', () => {
  for (const result of [
    report(spec('same'), spec('same')),
    report(spec('failed', 'failed')),
    report(spec('skipped', 'skipped')),
    { errors: [{ message: 'runner failure' }], suites: [] },
    report({ id: 'retried', tests: [{ expectedStatus: 'passed',
      results: [{ status: 'passed', retry: 1 }] }] }),
  ]) assert.throws(() => browserTestIds(result));
});
