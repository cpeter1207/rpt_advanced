import assert from 'node:assert/strict';

export function browserTestIds(report, discovery = false) {
  assert.deepEqual(report.errors, [], 'Playwright reported runner errors');
  const ids = new Set();
  function visit({ specs, suites = [] }) {
    for (const { id, tests } of specs) {
      assert(typeof id === 'string' && id && !ids.has(id), 'Duplicate or missing Playwright case ID');
      assert.equal(tests.length, 1, 'Expected one console browser project per case');
      const [test] = tests;
      assert.equal(test.expectedStatus, 'passed', `Not expected to run and pass: ${id}`);
      if (!discovery) {
        assert.equal(test.results.length, 1, `Expected exactly one result: ${id}`);
        assert.equal(test.results[0].retry, 0, `Unexpected retry: ${id}`);
        assert.equal(test.results[0].status, 'passed', `Case did not pass: ${id}`);
      }
      ids.add(id);
    }
    suites.forEach(visit);
  }
  report.suites.forEach(visit);
  assert(ids.size > 0, 'Empty Playwright suite');
  return [...ids];
}

export function matchReportIds(expected, reports) {
  assert.deepEqual([...reports].sort(), [...expected].sort(), 'Missing or duplicated per-case coverage reports');
}

export function proveShardPartition(expected, shards) {
  assert.equal(shards.length, 2, 'Incomplete browser shards');
  const ids = shards.map(({ tests, reports }) => {
    const cases = browserTestIds(tests);
    matchReportIds(cases, reports);
    return cases;
  });
  assert.deepEqual(ids.flat().sort(), [...expected].sort(), 'Browser shards are not an exact disjoint test partition');
  return ids.map(cases => cases.length);
}
