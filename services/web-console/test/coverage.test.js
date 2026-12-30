import assert from 'node:assert/strict';
import test from 'node:test';
import { instrumentSource, mergeCoverage } from '../scripts/coverage.js';

test('combined source coverage keeps unexecuted JSX in the denominator', () => {
  const filename = 'src/view.jsx';
  const source = 'export const view = ok => ok ? <p>yes</p> : <p>no</p>;';
  const { baseline } = instrumentSource(source, filename);
  const never = instrumentSource('export const unused = 1;', 'src/never.js').baseline;
  const inventory = { [filename]: baseline, [never.path]: never };
  const left = structuredClone(baseline);
  const right = structuredClone(baseline);
  const [branch] = Object.keys(left.b);
  left.b[branch][0] = 1;
  right.b[branch][1] = 1;
  for (const counter of Object.keys(left.s)) left.s[counter] = 1;

  const result = mergeCoverage(inventory, [{ [filename]: left }, { [filename]: right }]);
  assert.deepEqual(result.fileCoverageFor(filename).b[branch], [1, 1]);
  assert.deepEqual(result.fileCoverageFor(never.path).getUncoveredLines(), ['1']);
  assert.equal(result.getCoverageSummary().lines.total, 2);
  assert.equal(result.getCoverageSummary().lines.covered, 1);
});

test('rejects an empty inventory and altered counter maps', () => {
  assert.throws(() => mergeCoverage({}, []), /Empty production coverage inventory/);
  const filename = 'src/values.js';
  const { baseline } = instrumentSource('export const value = 1;', filename);
  const report = structuredClone(baseline);
  report.statementMap[0].start.line = 2;
  assert.throws(() => mergeCoverage({ [filename]: baseline }, [{ [filename]: report }]), /coverage maps differ/);
});

test('retains implicit branch slots when counters are serialized', () => {
  const filename = 'src/guard.js';
  const { baseline } = instrumentSource('export function guard(ok) { if (ok) return 1; }', filename);
  const recorded = JSON.parse(JSON.stringify({ [filename]: baseline }));
  const result = mergeCoverage({ [filename]: baseline }, [recorded]);
  assert.equal(result.getCoverageSummary().branches.total, 2);
});
