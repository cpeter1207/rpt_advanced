import { readFileSync } from 'node:fs';
import { expect, test } from './runner.js';
import { installFixture, openConfigurationTask, port } from './fixture.js';

const { $defs } = JSON.parse(readFileSync(new URL('../../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
const { radio, scanList, memory, memoryOffset, memoryCtcss } = $defs;
const link = href => ({ href });
const object = properties => ({ type: 'object', properties });

async function rigFixture(page, selectedPort = false, { readOnlyMemories = false, readOnlyScans = false, emptyMemories = false, memoryLimits, siteVisible = true,
  rig = { model: 'RIG_MODEL_SA818U', modes: ['FM'], mode: false, name: 'SA818 port' } } = {}) {
  const api = '/api/v1/';
  const site = api + 'configuration/site/';
  const openapi = api + 'openapi.json';
  const paths = {};
  const siteLinks = {};
  const portCollection = api + 'configuration/ports/';
  const portPath = portCollection + port + '/';
  const owner = selectedPort ? portPath : site;
  const links = selectedPort ? {} : siteLinks;
  const options = api + 'rig-control/options/';
  const resources = {
    [api]: { _links: { ...(siteVisible && { 'rpt:site': link(site) }), describedby: link(openapi),
      ...(selectedPort && { 'rpt:ports': link(portCollection), 'rpt:rig-control-options': link(options) }),
    } },
    [openapi]: { paths },
    [site]: { configuration: { name: 'Repeater' }, _links: siteLinks },
    ...(selectedPort && {
      [portCollection]: { _links: { item: [link(portPath)] } },
      [portPath]: { id: port, configuration: { name: rig.name }, _links: links },
      [options]: { backends: { hamlib: { model_capabilities: {
        [rig.model]: { frequency: true, mode: rig.mode, modes: rig.modes, offset: true,
          ctcss_encode: true, ctcss_decode: true, power: false, scan: false, ptt: false },
      } } } },
    }),
  };
  const timing = { status_snapshot_interval_ms: 50, tune_duration_ms: 500,
    scan_fast_ms: 60, scan_medium_ms: 120, scan_slow_ms: 300 };
  const entries = [146.52, 446].map(frequency => ({
    frequency, mode: 'FM', offset: { enabled: false, direction: 'plus', frequency: 0 },
    tx_ctcss: { enabled: false, frequency: 100 }, rx_ctcss: { enabled: false, frequency: 100 },
  }));
  if (readOnlyMemories) {
    entries[0].offset = { enabled: true, direction: 'plus', frequency: 0.6 };
    entries[1].offset = { enabled: true, direction: 'minus', frequency: 5 };
  }
  const memorySchema = object({ entries: { ...radio.properties.memories, ...memoryLimits?.bounds } });
  if (memoryLimits?.required) memorySchema.required = ['entries'];
  const sections = {
    ...(selectedPort && { control: [radio.properties.control, { enabled: true, backend: 'hamlib',
      hamlib: { model: rig.model, device: '/dev/ttyUSB0' },
    }] }),
    limits: [radio.properties.limits, {
      rx_ranges_mhz: [[144, 148]], tx_ranges_mhz: [], ...(selectedPort && { modes: ['FM', 'USB'] }),
    }],
    radio: [radio, { offset_magnitude_mhz: 0.6, startup_memory: 1, timing }],
    power: [radio.properties.power, { max_w: 25 }],
    memories: [memorySchema, emptyMemories ? {} : { entries }],
    'scan-lists': [radio.properties.scan_lists, { local: { selector: 1, members: [1] } }],
  };
  for (const [key, [schema, config]] of Object.entries(sections)) {
    const target = owner + key + '/';
    const profile = api + 'profiles/' + key + '/';
    const schemaPath = api + 'schemas/' + key + '/';
    const effectivePath = target.replace('/configuration/', '/effective/');
    const meta = { configuration_revision: 'rig-initial' };
    links['rpt:' + key] = link(target);
    const readOnly = (readOnlyMemories && key === 'memories') || (readOnlyScans && key === 'scan-lists');
    paths[target] = { get: {}, ...(!readOnly && { patch: {
      parameters: [{ in: 'header', name: 'If-Match', required: true }],
      requestBody: { content: { 'application/json-patch+json': { schema: { type: 'array' } } } },
    } }) };
    resources[target] = { configuration: config, meta,
      _links: { self: link(target), profile: link(profile), 'rpt:effective': link(effectivePath) } };
    resources[profile] = { profile: key, _links: { describedby: link(schemaPath) } };
    resources[schemaPath] = { ...object({ configuration: schema }), $defs: { scanList, memory, memoryOffset, memoryCtcss,
      frequencyRangeMHz: $defs.frequencyRangeMHz } };
    resources[effectivePath] = { effective: config, meta };
  }
  await installFixture(page, { resources });
  const calls = [];
  for (const key of ['radio', 'power', 'memories', 'scan-lists', ...(selectedPort ? ['control'] : [])]) {
    const target = owner + key + '/';
    await page.route('**' + target, route => {
      if (route.request().method() === 'PATCH') {
        const patch = route.request().postDataJSON();
        calls.push({ key, patch });
        const settings = resources[target].configuration;
        for (const { op, path, value } of patch) {
          const tokens = path.split('/').slice(2);
          const owner = tokens.slice(0, -1).reduce((parent, key) => parent[key], settings);
          const token = tokens.at(-1);
          if (op !== 'remove') owner[token] = value;
          else if (Array.isArray(owner)) owner.splice(Number(token), 1);
          else delete owner[token];
        }
        return route.fulfill({ status: 202, json: { desired_revision: 'rig-initial' } });
      }
      return route.fulfill({ headers: { ETag: '"' + key + '-draft"' }, json: resources[target] });
    });
  }
  return calls;
}

const disclosure = (panel, title) => panel.locator('details:has(> summary:text-is("' + title + '"))');

test('Rig Settings, Memories and Scanning group the advertised settings without leaking sibling fields', async ({ page }) => {
  const calls = await rigFixture(page);
  await page.goto('/?view=configuration&task=power');
  const panel = page.getByRole('main').locator('.workspace-page');
  await expect(page.getByRole('main').getByRole('heading', { level: 1, name: /Rig Settings$/ })).toBeVisible();
  const groups = panel.locator('.port-settings-content details > summary:visible');
  await expect(groups).toHaveText(['Frequency and mode limits', 'Offset and Timing', 'Transmit power']);
  await expect(disclosure(panel, 'Frequency and mode limits')).toHaveJSProperty('open', true);
  for (const title of ['Offset and Timing', 'Transmit power']) {
    const section = disclosure(panel, title);
    await expect(section).toHaveJSProperty('open', false);
    await section.locator('summary').press('Enter');
    await expect(section).toHaveJSProperty('open', true);
  }
  await expect(panel.getByRole('spinbutton', { name: 'Startup memory' })).toHaveCount(0);
  await expect(panel.getByRole('spinbutton', { name: 'Scan fast (ms)' })).toHaveCount(0);
  await panel.getByRole('spinbutton', { name: 'Offset magnitude (MHz)' }).fill('0.7');
  const power = disclosure(panel, 'Transmit power');
  await power.getByRole('spinbutton', { name: 'Max (W)', exact: true }).fill('30');
  const save = panel.getByRole('button', { name: 'Save', exact: true });
  await expect(save).toHaveCount(1);
  await save.click();
  await expect.poll(() => calls).toEqual([
    { key: 'power', patch: [{ op: 'replace', path: '/configuration/max_w', value: 30 }] },
    { key: 'radio', patch: [{ op: 'replace', path: '/configuration/offset_magnitude_mhz', value: 0.7 }] },
  ]);

  await page.goto('/?view=configuration&task=memories');
  await expect(groups).toHaveText(['Memories', 'Memory Settings']);
  const memories = disclosure(panel, 'Memories');
  for (const name of ['Settings', 'Configuration', 'Entries']) {
    await expect(memories.getByRole('group', { name, exact: true })).toHaveCount(0);
  }
  const table = memories.getByRole('table', { name: 'Memories', exact: true });
  await expect(table.getByRole('columnheader')).toHaveText([
    'Memory', 'Frequency (MHz)', 'Operating mode', 'Offset (MHz)', 'Actions',
  ]);
  const frequencies = table.locator('tbody tr td:first-of-type');
  await expect(frequencies).toHaveText(['146.52', '446']);
  const actions = number => table.getByRole('row').nth(number).getByRole('button', { name: /^Actions for/ });
  await actions(2).press('Enter');
  await table.getByRole('menuitem', { name: 'Move up', exact: true }).press('Enter');
  await expect(frequencies).toHaveText(['446', '146.52']);
  await expect(actions(1)).toBeFocused();
  expect(calls.at(-1)).toEqual({ key: 'memories', patch: [
    { op: 'replace', path: '/configuration/entries/0/frequency', value: 446 },
    { op: 'replace', path: '/configuration/entries/1/frequency', value: 146.52 },
  ] });

  const add = memories.getByRole('button', { name: 'Add memory', exact: true });
  await add.press('Enter');
  const dialog = page.getByRole('dialog');
  await expect(dialog).toHaveAccessibleName('Add memory');
  await dialog.getByRole('spinbutton', { name: 'Memory frequency (MHz)', exact: true }).fill('444.5');
  await dialog.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(dialog).toHaveCount(0);
  await expect(frequencies).toHaveText(['446', '146.52', '444.5']);
  await expect(add).toBeFocused();

  await actions(3).press('Enter');
  await table.getByRole('menuitem', { name: 'Edit', exact: true }).press('Enter');
  await dialog.getByRole('spinbutton', { name: 'Memory frequency (MHz)', exact: true }).fill('445.5');
  await dialog.getByRole('button', { name: 'Discard', exact: true }).press('Enter');
  await expect(frequencies).toHaveText(['446', '146.52', '444.5']);
  await expect(actions(3)).toBeFocused();
  expect(calls).toHaveLength(4);

  await actions(3).press('Enter');
  await table.getByRole('menuitem', { name: 'Remove', exact: true }).press('Enter');
  await dialog.getByRole('button', { name: 'Remove', exact: true }).press('Enter');
  await expect(frequencies).toHaveText(['446', '146.52']);
  expect(calls.at(-1)).toEqual({ key: 'memories', patch: [
    { op: 'remove', path: '/configuration/entries/2' },
  ] });
  await disclosure(panel, 'Memory Settings').locator('summary').press('Enter');
  await expect(panel.getByRole('spinbutton', { name: 'Startup memory' })).toHaveValue('1');
  await expect(panel.getByRole('spinbutton', { name: 'Offset magnitude (MHz)' })).toHaveCount(0);
  await expect(panel.getByRole('spinbutton', { name: 'Scan fast (ms)' })).toHaveCount(0);

  await page.goto('/?view=configuration&task=scanning');
  await expect(groups).toHaveText(['Scan lists', 'Scan Speed']);
  const lists = disclosure(panel, 'Scan lists');
  for (const name of ['Settings', 'Configuration']) {
    await expect(lists.getByRole('group', { name, exact: true })).toHaveCount(0);
  }
  const scanTable = lists.getByRole('table', { name: 'Scan Lists', exact: true });
  await expect(scanTable.getByRole('rowheader', { name: 'local', exact: true })).toBeVisible();
  await expect(lists.getByRole('button', { name: 'Add scan list', exact: true })).toBeVisible();
  const speed = disclosure(panel, 'Scan Speed');
  await expect(speed).toHaveJSProperty('open', false);
  await speed.locator('summary').press('Enter');
  await expect(panel.getByRole('spinbutton', { name: 'Scan fast (ms)' })).toHaveValue('60');
  await expect(panel.getByRole('spinbutton', { name: 'Scan medium (ms)' })).toHaveValue('120');
  await expect(panel.getByRole('spinbutton', { name: 'Scan slow (ms)' })).toHaveValue('300');
  await expect(panel.getByRole('spinbutton', { name: 'Startup memory' })).toHaveCount(0);
});

test('adding a memory defaults to a mode supported by the selected rig', async ({ page }) => {
  const calls = await rigFixture(page, true, {
    rig: { model: 'RIG_MODEL_IC9700', modes: ['USB', 'LSB'], mode: true, name: 'Icom port' },
  });
  await page.goto('/?view=configuration&task=memories&port=' + port);
  const table = page.getByRole('table', { name: 'Memories', exact: true });
  await table.getByRole('button', { name: /Actions for.*Memory.*1/u }).press('Enter');
  await table.getByRole('menuitem', { name: 'Edit', exact: true }).press('Enter');
  const existing = page.getByRole('dialog', { name: /Edit memory.*1/i });
  const existingMode = existing.getByRole('combobox', { name: 'Operating mode', exact: true });
  await expect(existingMode.locator('option:checked')).toHaveText('FM');
  await existingMode.selectOption('current');
  await expect(existingMode.locator('option:checked')).toHaveText('FM');
  await existing.getByRole('button', { name: 'Discard', exact: true }).press('Enter');
  expect(calls).toHaveLength(0);
  await page.getByRole('button', { name: 'Add memory', exact: true }).press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Add memory', exact: true });
  const mode = dialog.getByRole('combobox', { name: 'Operating mode', exact: true });
  await expect(mode.locator('option:checked')).toHaveText('USB');
  await expect(mode.getByRole('option', { name: 'FM', exact: true })).toHaveCount(0);
  await dialog.getByRole('spinbutton', { name: 'Memory frequency (MHz)', exact: true }).fill('144.25');
  await dialog.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(dialog).toHaveCount(0);
  const memory = table.getByRole('row').filter({ hasText: '144.25' });
  await expect(memory.getByRole('cell', { name: 'USB', exact: true })).toBeVisible();
  expect(calls).toEqual([{ key: 'memories', patch: [
    { op: 'add', path: '/configuration/entries/2', value: expect.objectContaining({ frequency: 144.25, mode: 'USB' }) },
  ] }]);
});

test('port memories stay readable but block changes without advertised site defaults', async ({ page }) => {
  const calls = await rigFixture(page, true, { siteVisible: false });
  const siteReads = [];
  page.on('request', request => {
    if (new URL(request.url()).pathname.startsWith('/api/v1/configuration/site/')) siteReads.push(request.url());
  });
  await page.goto('/?view=configuration&task=memories&port=' + port);
  const main = page.getByRole('main');
  const table = main.getByRole('table', { name: 'Memories', exact: true });
  const add = main.getByRole('button', { name: 'Add memory', exact: true });
  await expect(table.getByRole('cell', { name: '146.52', exact: true })).toBeVisible();
  await expect(main.getByRole('alert')).toContainText('Site defaults could not be read');
  await expect(add).toBeDisabled();
  await main.getByRole('button', { name: 'Read current settings', exact: true }).press('Enter');
  await expect(main.getByRole('alert')).toContainText('the current values could not be read');
  await expect(add).toBeDisabled();
  await expect(table.getByRole('cell', { name: '146.52', exact: true })).toBeVisible();
  expect(siteReads).toEqual([]);
  expect(calls).toHaveLength(0);
});

test('the first memory can be saved when the controller has no entries', async ({ page }) => {
  const calls = await rigFixture(page, false, { emptyMemories: true });
  await page.goto('/?view=configuration&task=memories');
  const memories = disclosure(page.getByRole('main'), 'Memories');
  const table = memories.getByRole('table', { name: 'Memories', exact: true });
  const rows = table.getByRole('rowheader');
  await expect(table).toBeVisible();
  await expect(rows).toHaveCount(0);

  await memories.getByRole('button', { name: 'Add memory', exact: true }).press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Add memory', exact: true });
  await dialog.getByRole('spinbutton', { name: 'Memory frequency (MHz)', exact: true }).fill('145.23');
  await dialog.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(dialog).toHaveCount(0);
  await expect(rows).toHaveText(['1']);
  await expect(table.getByRole('cell', { name: '145.23', exact: true })).toBeVisible();
  expect(calls).toEqual([{ key: 'memories', patch: [
    { op: 'add', path: '/configuration/entries', value: [{ frequency: 145.23, mode: 'FM',
      offset: { enabled: false, direction: 'plus', frequency: 0 },
      tx_ctcss: { enabled: false, frequency: 100 }, rx_ctcss: { enabled: false, frequency: 100 } }] },
  ] }]);
});

for (const required of [true, false]) {
  test('memory counts follow the controller limits for a ' + (required ? 'required' : 'optional') + ' list', async ({ page }) => {
    const calls = await rigFixture(page, false, { memoryLimits: { bounds: { minItems: 1, maxItems: 2 }, required } });
    await page.goto('/?view=configuration&task=memories');
    const memories = disclosure(page.getByRole('main'), 'Memories');
    const table = memories.getByRole('table', { name: 'Memories', exact: true });
    const rows = table.getByRole('rowheader');
    const add = memories.getByRole('button', { name: 'Add memory', exact: true });
    const remove = table.getByRole('menuitem', { name: 'Remove', exact: true });
    const openActions = number => table.getByRole('row').filter({
      has: page.getByRole('rowheader', { name: String(number), exact: true }),
    }).getByRole('button', { name: /^Actions for/ }).press('Enter');
    const confirmRemove = async () => {
      await remove.press('Enter');
      const dialog = page.getByRole('dialog', { name: /Remove/ });
      await dialog.getByRole('button', { name: 'Remove', exact: true }).press('Enter');
      await expect(dialog).toHaveCount(0);
    };
    await expect(add).toBeDisabled();
    await openActions(2);
    await confirmRemove();
    await expect(rows).toHaveCount(1);
    await expect(add).toBeEnabled();
    await openActions(1);
    if (required) {
      await expect(remove).toBeDisabled();
      await remove.press('Enter');
      await expect(page.getByRole('dialog')).toHaveCount(0);
      expect(calls).toHaveLength(1);
      return;
    }
    await confirmRemove();
    await expect(rows).toHaveCount(0);
    await expect(add).toBeEnabled();
    expect(calls.at(-1)).toEqual({
      key: 'memories', patch: [{ op: 'remove', path: '/configuration/entries' }],
    });
  });
}

test('a pending memory reorder ignores a repeat press and respects changed focus', async ({ page }) => {
  const calls = await rigFixture(page);
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  await page.route('**/configuration/site/memories/', async route => {
    if (route.request().method() === 'PATCH') {
      started.resolve();
      await release.promise;
    }
    await route.fallback();
  });
  await page.goto('/?view=configuration&task=memories');
  const main = page.getByRole('main');
  const memories = disclosure(main, 'Memories');
  const table = memories.getByRole('table', { name: 'Memories', exact: true });
  const frequencies = table.locator('tbody tr td:first-of-type');
  await expect(frequencies).toHaveText(['146.52', '446']);
  const back = main.getByRole('button', { name: 'Back', exact: true });
  const trigger = table.getByRole('row').nth(1).getByRole('button', { name: /^Actions for/ });
  try {
    await trigger.press('Enter');
    await table.getByRole('menuitem', { name: 'Move down', exact: true }).press('Enter');
    await started.promise;
    await expect(trigger).toBeDisabled();
    await trigger.scrollIntoViewIfNeeded();
    const bounds = await trigger.boundingBox();
    await page.mouse.click(bounds.x + 5, bounds.y + bounds.height / 2);
    await expect(trigger).toHaveAttribute('aria-expanded', 'false');
    await back.focus();
    await expect(back).toBeFocused();
    expect(calls).toHaveLength(0);
  } finally {
    release.resolve();
  }
  await expect(frequencies).toHaveText(['446', '146.52']);
  await expect(back).toBeFocused();
  expect(calls).toEqual([{ key: 'memories', patch: [
    { op: 'replace', path: '/configuration/entries/0/frequency', value: 446 },
    { op: 'replace', path: '/configuration/entries/1/frequency', value: 146.52 },
  ] }]);
});

test('a rejected memory reorder keeps the saved order until an explicit retry', async ({ page }) => {
  const calls = await rigFixture(page);
  let rejected = 0;
  await page.route('**/configuration/site/memories/', route => {
    if (route.request().method() !== 'PATCH' || rejected) return route.fallback();
    rejected++;
    return route.fulfill({ status: 422, json: { error: 'invalid_configuration' } });
  });
  await page.goto('/?view=configuration&task=memories');
  const memories = disclosure(page.getByRole('main'), 'Memories');
  const table = memories.getByRole('table', { name: 'Memories', exact: true });
  const frequencies = table.locator('tbody tr td:first-of-type');
  const action = table.getByRole('row').nth(1).getByRole('button', { name: /^Actions for/ });
  const reorder = async () => {
    await action.press('Enter');
    await table.getByRole('menuitem', { name: 'Move down', exact: true }).press('Enter');
  };
  await reorder();
  const rejection = 'The controller could not accept this request.';
  const alerts = memories.getByRole('alert').filter({ hasText: rejection });
  await expect(alerts).toHaveCount(1);
  await expect(alerts.getByText(rejection, { exact: false })).toBeFocused();
  await expect(frequencies).toHaveText(['146.52', '446']);
  expect(calls).toHaveLength(0);

  await reorder();
  await expect(alerts).toHaveCount(0);
  await expect(frequencies).toHaveText(['446', '146.52']);
  expect(rejected).toBe(1);
  expect(calls).toHaveLength(1);
});

test('saving Rig Control refreshes the next settings screen without live status', async ({ page }) => {
  const calls = await rigFixture(page, true);
  const models = ['RIG_MODEL_SA818U', 'RIG_MODEL_IC9700'];
  await page.route('**/api/v1/rig-control/options/', route => route.fulfill({ json: { backends: { hamlib: {
    devices: ['/dev/ttyUSB0'], models, serial_models: models,
    model_capabilities: {
      RIG_MODEL_SA818U: { frequency: true, mode: false, modes: ['FM'], power: false, scan: false },
      RIG_MODEL_IC9700: { frequency: true, mode: true, modes: ['FM', 'USB'], power: true, scan: true },
    },
  } } } }));
  await page.goto('/?view=configuration&task=scanning&port=' + port);
  await expect(page.getByText('This rig does not support scanning.', { exact: true })).toBeVisible();

  const control = await openConfigurationTask(page, 'Radio & Audio', 'Rig Control');
  const model = control.getByRole('combobox', { name: 'Model', exact: true });
  await expect(model.locator('option:checked')).toHaveText('NiceRF SA818-U (UHF)');
  await model.selectOption({ label: 'Icom IC-9700' });
  const save = control.getByRole('button', { name: 'Save', exact: true });
  await save.press('Enter');
  await expect.poll(() => calls).toEqual([{ key: 'control', patch: [
    { op: 'replace', path: '/configuration/hamlib/model', value: 'RIG_MODEL_IC9700' },
  ] }]);
  await expect(save).toBeDisabled();
  await expect(model).toBeEnabled();
  await expect(model.locator('option:checked')).toHaveText('Icom IC-9700');

  const scanning = await openConfigurationTask(page, 'Radio & Audio', 'Scanning');
  await expect(scanning.getByRole('button', { name: 'Add scan list', exact: true })).toBeVisible();
  await expect(scanning.getByText('This rig does not support scanning.', { exact: true })).toHaveCount(0);
});

test('a fixed FM rig keeps programmable frequency and tones and hides unsupported settings', async ({ page }) => {
  const calls = await rigFixture(page, true);
  const query = task => '/?view=configuration&task=' + task + '&port=' + port;
  const panel = page.getByRole('main').locator('.workspace-page');
  await page.goto(query('rig-settings'));
  const frequency = disclosure(panel, 'Frequency limits');
  await expect(frequency.getByText('RX ranges (MHz)', { exact: true })).toBeVisible();
  await expect(panel.getByText('Modes', { exact: true })).toHaveCount(0);
  await expect(disclosure(panel, 'Transmit power')).toHaveCount(0);
  await disclosure(panel, 'Offset and Timing').locator('summary').press('Enter');
  await expect(panel.getByRole('spinbutton', { name: 'Offset magnitude (MHz)' })).toHaveValue('0.6');

  await page.goto(query('memories'));
  await panel.getByRole('button', { name: 'Add memory', exact: true }).press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Add memory', exact: true });
  await expect(dialog.getByRole('combobox', { name: 'Operating mode', exact: true })).toHaveCount(0);
  await expect(dialog.getByRole('group', { name: 'Transmit CTCSS', exact: true })).toBeVisible();
  await expect(dialog.getByRole('group', { name: 'Receive CTCSS', exact: true })).toBeVisible();
  await dialog.getByRole('spinbutton', { name: 'Memory frequency (MHz)', exact: true }).fill('445.975');
  await dialog.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(dialog).toHaveCount(0);
  expect(calls.at(-1)).toEqual({
    key: 'memories',
    patch: [{ op: 'add', path: '/configuration/entries/2', value: {
      frequency: 445.975, mode: 'FM', offset: { enabled: false, direction: 'plus', frequency: 0 },
      tx_ctcss: { enabled: false, frequency: 100 }, rx_ctcss: { enabled: false, frequency: 100 },
    } }],
  });

  await page.goto(query('scanning'));
  await expect(panel.getByText('This rig does not support scanning.', { exact: true })).toBeVisible();
  await expect(panel.getByRole('button', { name: 'Add scan list', exact: true })).toHaveCount(0);
  await expect(disclosure(panel, 'Scan Speed')).toHaveCount(0);
});

test('a fixed-channel parallel selector does not offer programmable frequency or scan settings', async ({ page }) => {
  const calls = await rigFixture(page, true);
  const configuration = { enabled: true, backend: 'parallel',
    parallel: { device: '/dev/parport0', model: '16-channel' },
  };
  await page.route('**/api/v1/effective/ports/' + port + '/control/', route => route.fulfill({
    json: { effective: configuration },
  }));
  await page.route('**/api/v1/rig-control/options/', route => route.fulfill({ json: { backends: { parallel: {
    model_capabilities: { '16-channel': { frequency: false, mode: false, power: false, scan: false } },
  } } } }));
  await page.goto('/?view=configuration&task=memories&port=' + port);
  const main = page.getByRole('main');
  await expect(main.getByText('This rig does not support programmable memories.', { exact: true })).toBeVisible();
  await expect(main.getByRole('button', { name: 'Add memory', exact: true })).toHaveCount(0);

  const limits = await openConfigurationTask(page, 'Radio & Audio', 'Rig Settings');
  await expect(disclosure(limits, 'Frequency limits')).toHaveCount(0);
  await expect(disclosure(limits, 'Transmit power')).toHaveCount(0);
  const scanning = await openConfigurationTask(page, 'Radio & Audio', 'Scanning');
  await expect(scanning.getByText('This rig does not support scanning.', { exact: true })).toBeVisible();
  expect(calls).toHaveLength(0);
});

test('read-only memories display signed offsets and offer viewing without write controls', async ({ page }) => {
  const calls = await rigFixture(page, false, { readOnlyMemories: true });
  await page.goto('/?view=configuration&task=memories');
  const table = page.getByRole('table', { name: 'Memories', exact: true });
  const first = table.getByRole('row').filter({ has: page.getByRole('rowheader', { name: '1', exact: true }) });
  const second = table.getByRole('row').filter({ has: page.getByRole('rowheader', { name: '2', exact: true }) });
  await expect(first.getByRole('cell', { name: '0.6', exact: true })).toBeVisible();
  await expect(second.getByRole('cell', { name: '-5', exact: true })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Add memory', exact: true })).toHaveCount(0);
  const view = second.getByRole('button', { name: 'View', exact: true });
  await view.press('Enter');
  const dialog = page.getByRole('dialog', { name: /^View memory .*2/ });
  await expect(dialog).toBeVisible();
  await expect(dialog.getByText('446', { exact: true })).toBeVisible();
  await expect(dialog.getByRole('button', { name: 'Save', exact: true })).toHaveCount(0);
  await dialog.getByRole('button', { name: 'Close', exact: true }).press('Enter');
  await expect(dialog).toHaveCount(0);
  await expect(view).toBeFocused();
  expect(calls).toHaveLength(0);
});

test('read-only scan lists allow viewing without claiming write access', async ({ page }) => {
  const calls = await rigFixture(page, false, { readOnlyScans: true });
  await page.goto('/?view=configuration&task=scanning');
  const panel = page.getByRole('main');
  const lists = disclosure(panel, 'Scan lists');
  const table = lists.getByRole('table', { name: 'Scan Lists', exact: true });
  await expect(lists.getByRole('button', { name: 'Add scan list', exact: true })).toHaveCount(0);
  const row = table.getByRole('row').filter({ has: page.getByRole('rowheader', { name: 'local', exact: true }) });
  const actions = row.getByRole('button', { name: /^Actions for .*local/ });
  await actions.press('Enter');
  await expect(table.getByRole('menuitem', { name: 'Remove', exact: true })).toBeDisabled();
  await table.getByRole('menuitem', { name: 'View', exact: true }).press('Enter');
  const dialog = page.getByRole('dialog', { name: /^View .*local/ });
  const name = dialog.getByRole('textbox', { name: 'Scan list name', exact: true });
  await expect(name).toHaveValue('local');
  await expect(name).not.toBeEditable();
  await expect(dialog.getByRole('button', { name: 'Save', exact: true })).toHaveCount(0);
  await name.evaluate(input => input.form.requestSubmit());
  await expect(dialog).toBeVisible();
  await dialog.getByRole('button', { name: 'Close', exact: true }).press('Enter');
  await expect(dialog).toHaveCount(0);
  await expect(actions).toBeFocused();
  expect(calls).toHaveLength(0);
});

test('a read-only scan resource without a field schema leaves scan speed available', async ({ page }) => {
  const calls = await rigFixture(page, false, { readOnlyScans: true });
  await page.route('**/api/v1/schemas/scan-lists/', route => route.fulfill({
    json: { title: 'scan-lists', type: 'object', readOnly: true },
  }));
  await page.goto('/?view=configuration&task=scanning');
  const main = page.getByRole('main');
  const lists = disclosure(main, 'Scan lists');
  await expect(lists.getByRole('alert')).toHaveText('This action or resource is unavailable.');
  await expect(lists.getByRole('button', { name: 'Add scan list', exact: true })).toHaveCount(0);
  const speed = disclosure(main, 'Scan Speed');
  await speed.locator('summary').press('Enter');
  await expect(speed.getByRole('spinbutton', { name: 'Scan fast (ms)', exact: true })).toHaveValue('60');
  expect(calls).toHaveLength(0);
});

test('a rejected memory save keeps its edited frequency until the operator retries', async ({ page }) => {
  const calls = await rigFixture(page);
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  let rejected = 0;
  await page.route('**/configuration/site/memories/', async route => {
    if (route.request().method() !== 'PATCH' || rejected > 0) return route.fallback();
    rejected++;
    started.resolve();
    await release.promise;
    return route.fulfill({ status: 422, json: { error: 'invalid_configuration' } });
  });
  await page.goto('/?view=configuration&task=memories');
  const add = page.getByRole('button', { name: 'Add memory', exact: true });
  await add.press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Add memory', exact: true });
  const frequency = dialog.getByRole('spinbutton', { name: 'Memory frequency (MHz)', exact: true });
  const save = dialog.getByRole('button', { name: 'Save', exact: true });
  await frequency.fill('');
  await save.press('Enter');
  const feedback = dialog.getByRole('alert');
  await expect(feedback).toContainText('Correct the marked settings and try again.');
  await feedback.getByRole('button', { name: 'Memory frequency (MHz)', exact: true }).press('Enter');
  await expect(frequency).toBeFocused();
  expect(rejected).toBe(0);
  expect(calls).toHaveLength(0);

  await frequency.fill('444.5');
  await expect(feedback).toHaveCount(0);
  try {
    await save.press('Enter');
    await started.promise;
    await expect(save).toBeDisabled();
    await save.evaluate(button => button.form.requestSubmit());
    await page.keyboard.press('Escape');
    await expect(dialog).toBeVisible();
  } finally {
    release.resolve();
  }
  await expect(dialog.getByRole('alert')).toBeVisible();
  await expect(frequency).toHaveValue('444.5');
  expect(rejected).toBe(1);
  expect(calls).toHaveLength(0);
  await save.press('Enter');
  await expect(dialog).toHaveCount(0);
  await expect(page.getByRole('table', { name: 'Memories', exact: true })
    .getByRole('cell', { name: '444.5', exact: true })).toBeVisible();
  expect(calls).toHaveLength(1);
  expect(calls[0].patch[0]).toMatchObject({ path: '/configuration/entries/2', value: { frequency: 444.5 } });
});
