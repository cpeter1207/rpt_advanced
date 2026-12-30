import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { cpSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { availableParallelism, tmpdir } from 'node:os';
import { join, relative } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import coverage from 'istanbul-lib-coverage';
import instrumentation from 'istanbul-lib-instrument';
import { browserTestIds, matchReportIds, proveShardPartition } from './browser-coverage.js';

const root = fileURLToPath(new URL('..', import.meta.url));
const maps = ['statementMap', 'fnMap', 'branchMap'];

/** Count original JS and JSX before Vite converts JSX or rewrites imports. */
export function instrumentSource(source, filename) {
  assert(!/\bistanbul\s+ignore\b/u.test(source), `Coverage suppression in ${filename}`);
  const instrumenter = instrumentation.createInstrumenter({
    esModules: true, parserPlugins: ['jsx'], coverageGlobalScope: 'globalThis', coverageGlobalScopeFunc: false,
  });
  const code = instrumenter.instrumentSync(source, filename);
  // Implicit branches have no source location. Use the same JSON shape the
  // two runners serialize, where undefined location coordinates are omitted.
  const baseline = JSON.parse(JSON.stringify(instrumenter.lastFileCoverage()));
  return { code, baseline };
}

/** Verify a shared denominator and keep zero counters for every untouched source. */
export function mergeCoverage(inventory, reports) {
  assert(Object.keys(inventory).length > 0, 'Empty production coverage inventory');
  const merged = coverage.createCoverageMap(structuredClone(inventory));
  for (const report of reports) {
    for (const [filename, measured] of Object.entries(report)) {
      const expected = inventory[filename];
      assert(expected && measured.path === filename, `Unexpected coverage source: ${filename}`);
      for (const map of maps) assert.deepEqual(measured[map], expected[map], `${filename}: coverage maps differ`);
    }
    merged.merge(report);
  }
  return merged;
}

function stageSource(stage) {
  for (const path of ['contracts', 'scripts', 'src', 'test', 'index.html', 'package.json', 'package-lock.json',
    'playwright.config.js', 'vite.config.js', 'COPYING-GPL-3', 'LICENSES']) {
    cpSync(join(root, path), join(stage, path), { recursive: true });
  }
  mkdirSync(join(stage, 'node_modules'));
  for (const name of readdirSync(join(root, 'node_modules'))) {
    if (!name.startsWith('.') || name === '.bin') {
      symlinkSync(join(root, 'node_modules', name), join(stage, 'node_modules', name));
    }
  }
  const sources = readdirSync(join(stage, 'src'), { recursive: true, withFileTypes: true })
    .filter(entry => entry.isFile() && /\.jsx?$/u.test(entry.name))
    .map(entry => join(entry.parentPath, entry.name)).sort();
  const inventory = {};
  for (const file of sources) {
    const filename = relative(stage, file);
    if (filename === join('src', 'generated', 'mapping.js')) continue;
    const { code, baseline } = instrumentSource(readFileSync(file, 'utf8'), filename);
    inventory[filename] = baseline;
    writeFileSync(file, code);
  }
  return inventory;
}

function runCommand(stage, executable, args, env, allowFailure = false) {
  const { error, status } = spawnSync(executable, args, { cwd: stage, env: { ...process.env, ...env }, stdio: 'inherit' });
  if (error) throw error;
  if (!allowFailure) assert.equal(status, 0, `${executable} ${args.join(' ')} failed during coverage collection`);
  return status;
}

function readReports(directory, runner, requireCounters = true) {
  const reports = readdirSync(directory).filter(name => name.endsWith('.json'))
    .map(name => JSON.parse(readFileSync(join(directory, name), 'utf8')));
  if (requireCounters) assert(reports.some(report => Object.keys(report).length > 0), `No ${runner} coverage reports`);
  return reports;
}

function readJson(path) {
  return JSON.parse(readFileSync(path, 'utf8'));
}

function writeJson(path, data, space) {
  writeFileSync(path, JSON.stringify(data, null, space) + '\n');
}

function writeResult(out, combined, mode) {
  const files = Object.fromEntries(combined.files().sort().map(filename => [
    filename, combined.fileCoverageFor(filename).toSummary().toJSON(),
  ]));
  const { lines, branches } = combined.getCoverageSummary().toJSON();
  assert(lines.total > 0 && branches.total > 0, 'Production coverage must contain both lines and branches');
  writeJson(join(out, 'combined.json'), combined.toJSON());
  writeJson(join(out, 'summary.json'), { mode, lines, branches, files }, 2);
  console.log(`${mode} coverage from ${Object.keys(files).length} production source files`);
  console.log(`Lines ${lines.covered}/${lines.total}. Branches ${branches.covered}/${branches.total}.`);
  if (mode === 'partial') {
    console.error('The browser suite failed. The coverage report is partial.');
    process.exitCode = 1;
  } else if (mode !== 'combined' || lines.covered !== lines.total || branches.covered !== branches.total) {
    console.error('Required coverage is 100% of production lines and branches across both runners.');
    process.exitCode = 1;
  }
}

function run(unitOnly, shard, aggregate) {
  const out = join(root, 'coverage');
  const stage = mkdtempSync(join(tmpdir(), 'rpt-console-coverage-'));
  const unitDir = join(stage, 'unit-counters');
  const browserDir = join(stage, 'browser-counters');
  try {
    mkdirSync(out, { recursive: true });
    if (!shard) {
      for (const name of ['combined.json', 'summary.json']) rmSync(join(out, name), { force: true });
    }
    const inventory = stageSource(stage);
    assert(Object.keys(inventory).length > 0, 'Empty production coverage inventory');
    if (aggregate) {
      const discovery = join(stage, 'discovered.json');
      runCommand(stage, 'npm', ['run', 'test:e2e', '--', '--list', '--fully-parallel', '--reporter=json'],
        { PLAYWRIGHT_JSON_OUTPUT_FILE: discovery });
      const parts = [1, 2].map(index => {
        const dir = join(out, 'shards', `console-browser-shard-${index}`);
        const { index: actual, unit, reports } = readJson(join(dir, 'shard.json'));
        assert.equal(actual, index, 'Wrong browser shard artifact');
        assert.equal(unit, index === 1, 'Expected the unit suite in only the first shard');
        return { reports, tests: readJson(join(dir, 'playwright.json')), counters: readJson(join(dir, 'counters.json')) };
      });
      const expected = browserTestIds(readJson(discovery), true);
      const counts = proveShardPartition(expected, parts);
      console.log(`Proved ${expected.length} distinct passing browser tests with matching reports: ${counts.join(' + ')}.`);
      writeResult(out, mergeCoverage(inventory, parts.map(part => part.counters)), 'combined');
      return;
    }
    const unit = !shard || shard === 1;
    const reports = [];
    if (unit) {
      mkdirSync(unitDir);
      const counterModule = new URL('./coverage-counters.js', import.meta.url);
      const nodeOptions = [process.env.NODE_OPTIONS, `--import=${counterModule.href}`].filter(Boolean).join(' ');
      runCommand(stage, 'npm', ['test'], { NODE_OPTIONS: nodeOptions, RPT_CONSOLE_UNIT_COVERAGE: unitDir });
      reports.push(...readReports(unitDir, 'unit'));
    }
    let browserFailed = false;
    if (!unitOnly) {
      mkdirSync(browserDir);
      runCommand(stage, 'npm', ['run', 'build', '--', '--minify=false']);
      runCommand(stage, join(stage, 'node_modules', '.bin', 'esbuild'), [
        'test/browser/reader.js', '--bundle', '--platform=browser', '--format=esm', '--outfile=dist/test/browser/reader.js',
      ]);
      const result = join(stage, 'playwright.json');
      // Leave CPU for Chromium media threads and the instrumented application.
      const parallel = process.env.CI ? Math.min(4, Math.max(1, Math.floor(availableParallelism() / 2))) : 1;
      const workers = `--workers=${parallel}`;
      const browserArgs = shard
        ? [workers, '--reporter=line,json', '--fully-parallel', `--shard=${shard}/2`]
        : [workers, '--reporter=line'];
      const browserStatus = runCommand(stage, 'npm', ['run', 'test:e2e', '--', ...browserArgs],
        { RPT_CONSOLE_BROWSER_COVERAGE: browserDir, PLAYWRIGHT_JSON_OUTPUT_FILE: result }, !shard);
      browserFailed = browserStatus !== 0;
      const ids = readdirSync(browserDir).filter(name => name.endsWith('.json')).map(name => name.slice(0, -5));
      if (!browserFailed) assert(ids.length, 'No browser coverage reports');
      const browserReports = ids.flatMap(id => {
        const record = readJson(join(browserDir, `${id}.json`));
        assert(Array.isArray(record) && record.length && record.every(data => Object.keys(data).length),
          `Empty browser coverage: ${id}`);
        return record;
      });
      reports.push(...browserReports);
      if (shard) {
        const tests = readJson(result);
        matchReportIds(browserTestIds(tests), ids);
        const dir = join(out, `shard-${shard}`);
        mkdirSync(dir, { recursive: true });
        writeJson(join(dir, 'playwright.json'), tests);
        writeJson(join(dir, 'counters.json'), mergeCoverage(inventory, reports).toJSON());
        writeJson(join(dir, 'shard.json'), { index: shard, unit, reports: ids });
        return;
      }
    }
    writeResult(out, mergeCoverage(inventory, reports), unitOnly ? 'unit-only' : browserFailed ? 'partial' : 'combined');
  } finally {
    rmSync(stage, { recursive: true, force: true });
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [mode, ...extra] = process.argv.slice(2);
  const shard = /^--shard=([12])\/2$/u.exec(mode ?? '');
  assert((mode === undefined || mode === '--unit-only' || mode === '--merge-shards' || shard) && !extra.length,
    'Usage: npm run coverage [-- --unit-only|--shard=1/2|--shard=2/2|--merge-shards]');
  run(mode === '--unit-only', shard && Number(shard[1]), mode === '--merge-shards');
}
