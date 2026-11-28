import { readFileSync } from 'node:fs';
import { expect, test } from './runner.js';
import { installFixture, openConfigurationTask, port } from './fixture.js';

const { $defs } = JSON.parse(readFileSync(new URL('../../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
const api = '/api/v1/';
const site = api + 'configuration/site/';
const ports = api + 'configuration/ports/';
const portPath = ports + port + '/';
const link = href => ({ href });
const object = properties => ({ type: 'object', properties });

async function profileFixture(page, { name, section, properties, definitions, configuration,
  effective = configuration, onPort = false, siteDefaults, sources }) {
  const siteTarget = site + section + '/';
  const target = onPort ? portPath + section + '/' : siteTarget;
  const profile = api + 'profiles/' + name + '/';
  const schema = api + 'schemas/' + name + '/';
  const effectivePath = target.replace('/configuration/', '/effective/');
  const siteEffectivePath = siteTarget.replace('/configuration/', '/effective/');
  const revision = { configuration_revision: 'profile-revision' };
  const openapi = api + 'openapi.json';
  const calls = [];
  await installFixture(page, { resources: {
    [api]: { _links: { 'rpt:site': link(site), describedby: link(openapi),
      ...(onPort && { 'rpt:ports': link(ports) }),
    } },
    [site]: { configuration: { name: 'Fixture station' }, _links: !onPort || siteDefaults ? {
      'rpt:sections': [link(siteTarget)], ['rpt:' + name]: link(siteTarget),
    } : {} },
    ...(siteDefaults && {
      [siteTarget]: { configuration: siteDefaults.configuration, meta: revision,
        _links: { 'rpt:effective': link(siteEffectivePath) } },
      [siteEffectivePath]: { effective: siteDefaults.effective,
        meta: { ...revision, sources: siteDefaults.sources, deferred_relationships: siteDefaults.deferredRelationships } },
    }),
    ...(onPort && {
      [ports]: { _links: { item: [link(portPath)] } },
      [portPath]: { id: port, key: 'fixture-port', configuration: { name: 'Fixture port' },
        _links: { ['rpt:' + name]: link(target) } },
    }),
    [profile]: { profile: name, _links: { describedby: link(schema) } },
    [schema]: { ...object({ configuration: object(properties) }), $defs: definitions },
    [effectivePath]: { effective, meta: { ...revision, sources } },
    [openapi]: { paths: { [target]: { get: {}, patch: {
      parameters: [{ in: 'header', name: 'If-Match', required: true }],
      requestBody: { content: { 'application/json-patch+json': { schema: { type: 'array' } } } },
    } } } },
  } });
  await page.route('**' + target, route => {
    const request = route.request();
    if (request.method() === 'PATCH') {
      calls.push({ etag: request.headers()['if-match'], body: request.postDataJSON() });
      return route.fulfill({ status: 202, json: { desired_revision: 'next' } });
    }
    return route.fulfill({ headers: { ETag: '"profile-draft"' }, json: { configuration, meta: revision, _links: {
      profile: link(profile), 'rpt:effective': link(effectivePath), self: link(target),
    } } });
  });
  return calls;
}

test('a port saves an explicit CTCSS hang when the matching site duration is deferred', async ({ page }) => {
  const siteCtcss = { timing: { hang_ms: 100 } };
  const configuration = { ptt: { timing: { hang_ms: 200 } } };
  const calls = await profileFixture(page, {
    name: 'tx-signaling', section: 'tx/signaling', onPort: true,
    properties: {
      ptt: { type: 'object', properties: { timing: $defs.ptt.properties.timing } },
      ctcss: { type: 'object', properties: { timing: $defs.txCtcss.properties.timing } },
    },
    configuration,
    effective: { ctcss: siteCtcss, ptt: { timing: { hang_ms: 200, settle_ms: 500 } } },
    sources: { '/ptt/timing/settle_ms': { kind: 'built-in' } },
    siteDefaults: { configuration: { ctcss: siteCtcss }, effective: { ctcss: siteCtcss, ptt: { timing: { hang_ms: 0 } } },
      deferredRelationships: ['hang_ms'] },
  });
  await page.goto('/?view=configuration&port=' + port);
  const panel = await openConfigurationTask(page, 'Radio & Audio', 'TX signaling');
  const ptt = panel.getByRole('group', { name: 'Push-to-talk', exact: true });
  await expect(ptt.getByRole('spinbutton', { name: 'Hang (ms)', exact: true })).toHaveValue('200');
  await expect(ptt.getByRole('spinbutton', { name: 'Settle (ms)', exact: true })).toHaveValue('500');
  await expect(ptt.getByText('Built-in default', { exact: true })).toBeVisible();
  const ctcss = panel.getByRole('group', { name: 'CTCSS tone', exact: true });
  const hang = ctcss.getByRole('spinbutton', { name: 'Hang (ms)', exact: true });
  await expect(hang).toHaveValue('100');
  await hang.fill('125');
  await hang.fill('100');
  expect(calls).toHaveLength(0);
  await panel.getByRole('button', { name: 'Save changes', exact: true }).press('Enter');
  await expect.poll(() => calls).toEqual([{
    etag: '"profile-draft"', body: [{ op: 'add', path: '/configuration/ctcss', value: siteCtcss }],
  }]);
});

test('carrier pin controls follow the advertised source domain', async ({ page }) => {
  const calls = await profileFixture(page, {
    name: 'rx-signaling', section: 'rx/signaling', properties: { squelch: { $ref: '#/$defs/squelch' } },
    onPort: true,
    definitions: { squelch: $defs.squelch, serialInputPin: $defs.serialInputPin },
    configuration: { squelch: { pin: [10] } }, effective: { squelch: { source: 'parallel', pin: [10] } },
  });
  await page.goto('/?view=configuration&port=' + port);
  await openConfigurationTask(page, 'Radio & Audio', 'RX signaling');
  const pins = page.getByRole('group', { name: 'Carrier detect pin', exact: true });
  const pin = pins.getByRole('combobox', { name: /^Row.*1/ });
  await expect(pin.locator('option')).toHaveText(['10', '12', '13', '15']);
  const source = page.getByRole('combobox', { name: 'Source', exact: true });
  await source.selectOption({ label: 'DSP' });
  const inactive = page.getByRole('combobox', { name: 'Carrier detect pin', exact: true });
  await expect(inactive.locator('option:checked')).toHaveText(/Carrier detect pin.*unavailable for the selected source/);
  await expect(pin).toHaveCount(0);
  await page.getByRole('button', { name: 'Save changes' }).click();
  await expect(inactive).toHaveAttribute('aria-invalid', 'true');
  const pinError = page.getByRole('alert').getByRole('link', { name: 'Carrier detect pin', exact: true });
  await expect(pinError).toBeVisible();
  expect(calls).toHaveLength(0);
  await source.selectOption({ label: 'Parallel' });
  await expect(pin.locator('option:checked')).toHaveText('10');
  await expect(pinError).toHaveCount(0);

  await source.selectOption({ label: 'Sound chip GPIO' });
  await expect(pins.getByRole('spinbutton', { name: /^Row.*1/ })).toHaveValue('10');
  await expect(pins.getByRole('button', { name: /Add a row to/ })).toBeDisabled();

  await source.selectOption({ label: 'Serial port' });
  await expect(pin.locator('option:not([disabled])')).toHaveText(['CTS', 'DSR', 'DCD', 'RI']);
  await page.getByRole('button', { name: 'Save changes' }).click();
  await expect(pin).toHaveAttribute('aria-invalid', 'true');
  expect(calls).toHaveLength(0);
  await pin.selectOption({ label: 'CTS' });
  expect(calls).toHaveLength(0);
  await page.getByRole('button', { name: 'Save changes' }).click();
  await expect.poll(() => calls.length).toBe(1);
  expect(calls).toEqual([{ etag: '"profile-draft"', body: [
    { op: 'replace', path: '/configuration/squelch/pin/0', value: 'CTS' },
    { op: 'add', path: '/configuration/squelch/source', value: 'serial' },
  ] }]);
});

test('a port CTCSS list matching the site-derived value still needs a local override', async ({ page }) => {
  const siteTone = site + 'rx/signaling/';
  const portTone = portPath + 'rx/signaling/';
  const tone = frequency_hz => ({ source: 'dsp', enabled: true, frequency_hz });
  const derived = href => ({ '/ctcss/tones_hz': { kind: 'derived', sources: [link(href)] } });
  const calls = await profileFixture(page, {
    name: 'rx-signaling', section: 'rx/signaling', onPort: true,
    properties: { ctcss: { $ref: '#/$defs/rxCtcss' } },
    definitions: { rxCtcss: $defs.rxCtcss, ctcssTone: $defs.ctcssTone, ctcssTones: $defs.ctcssTones,
      serialInputPin: $defs.serialInputPin },
    configuration: { ctcss: { frequency_hz: 123 } },
    effective: { ctcss: { ...tone(123), tones_hz: [123] } },
    sources: derived(portTone),
    siteDefaults: {
      configuration: { ctcss: tone(100) },
      effective: { ctcss: { ...tone(100), tones_hz: [100] } },
      sources: derived(siteTone),
    },
  });
  await page.goto('/?view=configuration&port=' + port);
  const panel = await openConfigurationTask(page, 'Radio & Audio', 'RX signaling');
  const tones = panel.getByRole('group', { name: 'Tone frequencies (Hz)', exact: true });
  const first = tones.getByRole('combobox', { name: /^Row.*1/ });
  const operating = panel.getByRole('spinbutton', { name: 'Receive CTCSS tone (Hz)', exact: true });
  await expect(first.locator('option:checked')).toHaveText('123');
  await expect(panel.getByText(/Derived from configuration/)).toBeVisible();

  await first.selectOption({ label: '100' });
  await expect(operating).toHaveValue('123');
  expect(calls).toHaveLength(0);
  await panel.getByRole('button', { name: 'Save changes', exact: true }).press('Enter');
  await expect.poll(() => calls.length).toBe(1);
  expect(calls).toEqual([{ etag: '"profile-draft"', body: [
    { op: 'add', path: '/configuration/ctcss/tones_hz', value: [100] },
  ] }]);
});

test('Hamlib options exclude controller-owned keys and preserve valid option values as text', async ({ page }) => {
  const calls = await profileFixture(page, {
    name: 'control', section: 'control', onPort: true, properties: $defs.radio.properties.control.properties,
    configuration: { backend: 'hamlib', hamlib: { options: {} } },
  });
  await page.goto('/?view=configuration&port=' + port);
  const panel = await openConfigurationTask(page, 'Radio & Audio', 'Rig control');
  const options = panel.getByRole('group', { name: 'Options', exact: true });
  const key = options.getByRole('textbox', { name: 'New member key', exact: true });
  const add = options.getByRole('button', { name: 'Add named member', exact: true });
  const reason = 'This key is reserved. Enter a different key.';
  const error = options.getByText(reason, { exact: true });

  for (const reserved of ['timeout', 'retry', 'timeout_retry', 'rig_pathname']) {
    await key.fill(reserved);
    await expect(add).toBeDisabled();
    await expect(key).toHaveAttribute('aria-invalid', 'true');
    await expect(key).toHaveAccessibleDescription(reason);
    await expect(error).toBeVisible();
  }
  await key.fill('serial_speed');
  await expect(add).toBeEnabled();
  await expect(key).not.toHaveAttribute('aria-invalid', 'true');
  await expect(key).toHaveAccessibleDescription('');
  await expect(error).toHaveCount(0);
  await add.press('Enter');
  await options.getByRole('textbox', { name: 'serial_speed', exact: true }).fill('19200');

  expect(calls).toHaveLength(0);
  await panel.getByRole('button', { name: 'Save changes', exact: true }).press('Enter');
  await expect.poll(() => calls.length).toBe(1);
  expect(calls).toEqual([{ etag: '"profile-draft"', body: [
    { op: 'add', path: '/configuration/hamlib/options/serial_speed', value: '19200' },
  ] }]);
});

test('memory offset accepts disabled zero and requires a positive MHz value when enabled', async ({ page }) => {
  const calls = await profileFixture(page, {
    name: 'memories', section: 'memories', properties: { entries: $defs.radio.properties.memories },
    definitions: { memory: $defs.memory, memoryOffset: $defs.memoryOffset, memoryCtcss: $defs.memoryCtcss },
    configuration: { entries: [{ frequency: 146.52, mode: 'FM', offset: { enabled: false, direction: 'plus', frequency: 0 },
      tx_ctcss: { enabled: false, frequency: 100 }, rx_ctcss: { enabled: false, frequency: 100 } }] },
  });
  await page.goto('/?view=configuration');
  await openConfigurationTask(page, 'Memories & Scans', 'Memories');
  const offset = page.getByRole('group', { name: 'Offset', exact: true });
  const enabled = offset.getByRole('checkbox', { name: 'Enabled', exact: true });
  const frequency = offset.getByRole('spinbutton', { name: 'Offset magnitude (MHz)', exact: true });
  const base = page.getByRole('spinbutton', { name: 'Memory frequency (MHz)', exact: true });
  await expect(base).toHaveValue('146.52');
  await expect(base).toHaveAttribute('step', '0.000001');
  await expect(frequency).toHaveValue('0');
  expect(await frequency.evaluate(field => field.validity.valid)).toBe(true);
  await enabled.check();
  await expect(frequency).toHaveAttribute('min', '0.000001');
  await page.getByRole('button', { name: 'Save changes' }).click();
  await expect(frequency).toHaveAccessibleDescription('Enter a number within the allowed range.');
  expect(calls).toHaveLength(0);

  await enabled.uncheck();
  await expect(frequency).toHaveAttribute('min', '0');
  await expect(page.getByRole('alert')).toHaveCount(0);
  expect(await frequency.evaluate(field => field.validity.valid)).toBe(true);
  await enabled.check();
  await frequency.fill('0.0000015');
  await page.getByRole('button', { name: 'Save changes' }).click();
  await expect(frequency).toHaveAccessibleDescription(/Enter a number in increments of .*0\.000001\b/);
  expect(calls).toHaveLength(0);
  await frequency.fill('0.000001');
  await base.fill('146.5200015');
  await page.getByRole('button', { name: 'Save changes' }).click();
  await expect(base).toHaveAccessibleDescription(/Enter a number in increments of .*0\.000001\b/);
  expect(calls).toHaveLength(0);

  await base.fill('146.520001');
  await expect(page.getByRole('alert')).toHaveCount(0);
  await page.getByRole('button', { name: 'Save changes' }).click();
  await expect.poll(() => calls.length).toBe(1);
  expect(calls).toEqual([{ etag: '"profile-draft"', body: [
    { op: 'replace', path: '/configuration/entries/0/frequency', value: 146.520001 },
    { op: 'replace', path: '/configuration/entries/0/offset/enabled', value: true },
    { op: 'replace', path: '/configuration/entries/0/offset/frequency', value: 0.000001 },
  ] }]);
});

test('disabling an offset saves the entered zero when it becomes valid', async ({ page }) => {
  const calls = await profileFixture(page, {
    name: 'memories', section: 'memories', properties: { entries: $defs.radio.properties.memories },
    definitions: { memory: $defs.memory, memoryOffset: $defs.memoryOffset, memoryCtcss: $defs.memoryCtcss },
    configuration: { entries: [{ frequency: 146.52, mode: 'FM', offset: { enabled: true, direction: 'plus', frequency: 0.6 },
      tx_ctcss: { enabled: false, frequency: 100 }, rx_ctcss: { enabled: false, frequency: 100 } }] },
  });
  await page.goto('/?view=configuration');
  await openConfigurationTask(page, 'Memories & Scans', 'Memories');
  const offset = page.getByRole('group', { name: 'Offset', exact: true });
  const enabled = offset.getByRole('checkbox', { name: 'Enabled', exact: true });
  const frequency = offset.getByRole('spinbutton', { name: 'Offset magnitude (MHz)', exact: true });
  const save = page.getByRole('button', { name: 'Save changes', exact: true });
  await expect(frequency).toHaveValue('0.6');
  await frequency.fill('0.625');
  await expect(save).toBeEnabled();
  await frequency.fill('0');
  await save.click();
  await expect(frequency).toHaveAccessibleDescription('Enter a number within the allowed range.');
  expect(calls).toHaveLength(0);

  await enabled.uncheck();
  await expect(frequency).toHaveValue('0');
  await expect(page.getByRole('alert')).toHaveCount(0);
  expect(calls).toHaveLength(0);
  await page.getByRole('button', { name: 'Save changes', exact: true }).click();
  await expect.poll(() => calls.length).toBe(1);
  expect(calls).toEqual([{ etag: '"profile-draft"', body: [
    { op: 'replace', path: '/configuration/entries/0/offset/enabled', value: false },
    { op: 'replace', path: '/configuration/entries/0/offset/frequency', value: 0 },
  ] }]);
});

test('frequency limit ranges require ordered MHz endpoints for the conditional write', async ({ page }) => {
  const calls = await profileFixture(page, {
    name: 'limits', section: 'limits', properties: $defs.radio.properties.limits.properties,
    definitions: { frequencyRangeMHz: $defs.frequencyRangeMHz },
    configuration: { modes: ['FM'], rx_ranges_mhz: [[144, 148]], tx_ranges_mhz: [] },
  });
  await page.goto('/?view=configuration');
  const panel = await openConfigurationTask(page, 'Radio & Audio', 'Frequency and mode limits');
  const rx = panel.getByRole('group', { name: 'RX ranges (MHz)', exact: true });
  await expect(rx.getByRole('spinbutton', { name: 'Lower frequency (MHz)', exact: true })).toHaveValue('144');
  await expect(rx.getByRole('spinbutton', { name: 'Upper frequency (MHz)', exact: true })).toHaveValue('148');

  const tx = panel.getByRole('group', { name: 'TX ranges (MHz)', exact: true });
  await tx.getByRole('button', { name: /Add a row to.*TX ranges/ }).click();
  const lower = tx.getByRole('spinbutton', { name: 'Lower frequency (MHz)', exact: true });
  const upper = tx.getByRole('spinbutton', { name: 'Upper frequency (MHz)', exact: true });
  await expect(lower).toHaveValue('');
  await expect(upper).toHaveValue('');
  await upper.fill('144');
  const save = panel.getByRole('button', { name: 'Save changes', exact: true });
  await save.click();
  const missingLower = panel.getByRole('alert').getByRole('link', { name: 'Lower frequency (MHz)', exact: true });
  await expect(missingLower).toBeVisible();
  await missingLower.press('Enter');
  await expect(lower).toBeFocused();
  await expect(lower).toHaveAccessibleDescription('Provide a value for this field.');
  await expect(upper).toHaveValue('144');
  expect(calls).toHaveLength(0);

  await lower.fill('144.000001');
  await save.click();
  const error = panel.getByRole('alert').getByRole('link', { name: 'Upper frequency (MHz)', exact: true });
  await expect(error).toBeVisible();
  await error.click();
  await expect(upper).toBeFocused();
  await expect(upper).toHaveAccessibleDescription('Enter a number within the allowed range.');
  expect(calls).toHaveLength(0);

  await upper.fill('145.000002');
  expect(calls).toHaveLength(0);
  await panel.getByRole('button', { name: 'Save changes', exact: true }).click();
  await expect.poll(() => calls).toEqual([{ etag: '"profile-draft"', body: [
    { op: 'add', path: '/configuration/tx_ranges_mhz/0', value: [144.000001, 145.000002] },
  ] }]);
});

test('an unusable source link leaves the effective gain readable and editable without writing', async ({ page }) => {
  const gain = { type: 'number', minimum: -30, maximum: 30 };
  const calls = await profileFixture(page, {
    name: 'rx-audio', section: 'rx/audio', onPort: true,
    properties: { input_gain_db: gain, output_gain_db: gain },
    configuration: { input_gain_db: 4 }, effective: { input_gain_db: 4, output_gain_db: 2 },
    sources: {
      '/input_gain_db': { kind: 'resource', href: '#unusable' },
      '/output_gain_db': { kind: 'built-in' },
    },
    siteDefaults: { configuration: {}, effective: { input_gain_db: 0, output_gain_db: 2 } },
  });
  await page.goto('/?view=configuration&port=' + port);
  const panel = await openConfigurationTask(page, 'Radio & Audio', 'RX audio');
  const input = panel.getByRole('spinbutton', { name: 'Receive input gain (dB)', exact: true });
  await expect(input).toHaveValue('4');
  await expect(panel.getByRole('spinbutton', { name: 'Receive output gain (dB)', exact: true })).toHaveValue('2');
  await expect(panel.getByText('Built-in default', { exact: true })).toBeVisible();
  await expect(panel.getByText(/^Effective value/u)).toHaveCount(0);
  await input.fill('3.75');
  await input.press('Tab');
  await expect(input).toHaveValue('3.75');
  await expect(panel.getByRole('button', { name: 'Save changes', exact: true })).toBeEnabled();
  expect(calls).toHaveLength(0);
});
