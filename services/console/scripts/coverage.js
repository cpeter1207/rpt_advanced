import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { cpSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, relative } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import coverage from 'istanbul-lib-coverage';
import instrumentation from 'istanbul-lib-instrument';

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
    'playwright.config.js', 'vite.config.js']) {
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

function runCommand(stage, executable, args, env) {
  const { error, status } = spawnSync(executable, args, { cwd: stage, env: { ...process.env, ...env }, stdio: 'inherit' });
  if (error) throw error;
  assert.equal(status, 0, `${executable} ${args.join(' ')} failed during coverage collection`);
}

function readReports(directory, runner) {
  const reports = readdirSync(directory).filter(name => name.endsWith('.json'))
    .map(name => JSON.parse(readFileSync(join(directory, name), 'utf8')));
  assert(reports.some(report => Object.keys(report).length > 0), `No ${runner} coverage reports`);
  return reports;
}

function run(unitOnly) {
  const out = join(root, 'coverage');
  const stage = mkdtempSync(join(tmpdir(), 'rpt-console-coverage-'));
  const unitDir = join(stage, 'unit-counters');
  const browserDir = join(stage, 'browser-counters');
  try {
    mkdirSync(out, { recursive: true });
    for (const name of ['combined.json', 'summary.json']) rmSync(join(out, name), { force: true });
    mkdirSync(unitDir);
    mkdirSync(browserDir);
    const inventory = stageSource(stage);
    assert(Object.keys(inventory).length > 0, 'Empty production coverage inventory');
    const counterModule = new URL('./coverage-counters.js', import.meta.url);
    const nodeOptions = [process.env.NODE_OPTIONS, `--import=${counterModule.href}`].filter(Boolean).join(' ');
    runCommand(stage, 'npm', ['test'], { NODE_OPTIONS: nodeOptions, RPT_CONSOLE_UNIT_COVERAGE: unitDir });
    const reports = readReports(unitDir, 'unit');
    if (!unitOnly) {
      runCommand(stage, 'npm', ['run', 'build', '--', '--minify=false']);
      runCommand(stage, join(stage, 'node_modules', '.bin', 'esbuild'), [
        'test/browser/reader.js', '--bundle', '--platform=browser', '--format=esm', '--outfile=dist/test/browser/reader.js',
      ]);
      runCommand(stage, 'npm', ['run', 'test:e2e', '--', '--workers=1'], { RPT_CONSOLE_BROWSER_COVERAGE: browserDir });
      reports.push(...readReports(browserDir, 'browser'));
    }
    const combined = mergeCoverage(inventory, reports);
    const files = Object.fromEntries(combined.files().sort().map(filename => [
      filename, combined.fileCoverageFor(filename).toSummary().toJSON(),
    ]));
    const { lines, branches } = combined.getCoverageSummary().toJSON();
    assert(lines.total > 0 && branches.total > 0, 'Production coverage must contain both lines and branches');
    const measured = { mode: unitOnly ? 'unit-only' : 'combined', lines, branches, files };
    writeFileSync(join(out, 'combined.json'), JSON.stringify(combined.toJSON()) + '\n');
    writeFileSync(join(out, 'summary.json'), JSON.stringify(measured, null, 2) + '\n');
    console.log(`${measured.mode} coverage from ${Object.keys(files).length} production source files`);
    console.log(`Lines ${lines.covered}/${lines.total}. Branches ${branches.covered}/${branches.total}.`);
    if (unitOnly || lines.covered !== lines.total || branches.covered !== branches.total) {
      console.error('Required coverage is 100% of production lines and branches across both runners.');
      process.exitCode = 1;
    }
  } finally {
    rmSync(stage, { recursive: true, force: true });
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [mode, ...extra] = process.argv.slice(2);
  assert((mode === undefined || mode === '--unit-only') && !extra.length, 'Usage: npm run coverage [-- --unit-only]');
  run(mode === '--unit-only');
}
