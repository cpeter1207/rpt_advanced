import { readFileSync } from 'node:fs';
import { expect, test } from './runner.js';
import { installFixture, openConfigurationTask, port } from './fixture.js';

const { $defs } = JSON.parse(readFileSync(new URL('../../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
const api = '/api/v1/';
const site = api + 'configuration/site/';
const ports = api + 'configuration/ports/';
const portPath = ports + port + '/';
const rigOptions = api + 'rig-control/options/';
const link = href => ({ href });
const object = properties => ({ type: 'object', properties });

async function profileFixture(page, { name, section, properties, definitions, configuration,
  effective = configuration, onPort = false, siteDefaults, sources, rigChoices, rigInterface }) {
  const siteTarget = site + section + '/';
  const target = onPort ? portPath + section + '/' : siteTarget;
  const profile = api + 'profiles/' + name + '/';
  const schema = api + 'schemas/' + name + '/';
  const effectivePath = target.replace('/configuration/', '/effective/');
  const siteEffectivePath = siteTarget.replace('/configuration/', '/effective/');
  const revision = { configuration_revision: 'profile-revision' };
  const openapi = api + 'openapi.json';
  const interfacePath = portPath + 'interface/';
  const interfaceEffective = interfacePath.replace('/configuration/', '/effective/');
  const interfaceProfile = api + 'profiles/interface/';
  const interfaceSchema = api + 'schemas/interface/';
  const patch = {
    parameters: [{ in: 'header', name: 'If-Match', required: true }],
    requestBody: { content: { 'application/json-patch+json': { schema: { type: 'array' } } } },
  };
  const calls = [];
  await installFixture(page, { resources: {
    [api]: { _links: { 'rpt:site': link(site), describedby: link(openapi),
      ...(onPort && { 'rpt:ports': link(ports) }),
      ...(rigChoices && { 'rpt:rig-control-options': link(rigOptions) }),
    } },
    ...(rigChoices && { [rigOptions]: rigChoices }),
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
        _links: { ['rpt:' + name]: link(target), ...(rigInterface && { 'rpt:interface': link(interfacePath) }) } },
    }),
    [profile]: { profile: name, _links: { describedby: link(schema) } },
    [schema]: { ...object({ configuration: object(properties) }), $defs: definitions },
    [effectivePath]: { effective, meta: { ...revision, sources } },
    ...(rigInterface && {
      [interfaceProfile]: { profile: 'interface', _links: { describedby: link(interfaceSchema) } },
      [interfaceSchema]: object({ configuration: object({ parallel: object({ device: { type: 'string' } }) }) }),
    }),
    [openapi]: { paths: {
      [target]: { get: {}, patch },
      ...(rigInterface && { [interfacePath]: { get: {}, patch } }),
    } },
  } });
  if (rigInterface) {
    await page.route('**' + effectivePath, route =>
      route.fulfill({ json: { effective, meta: { ...revision, sources } } }));
    await page.route('**' + interfaceEffective, route =>
      route.fulfill({ json: { effective: rigInterface, meta: revision } }));
    await page.route('**' + interfacePath, route => {
      const request = route.request();
      if (request.method() === 'PATCH') {
        rigInterface = { parallel: { device: request.postDataJSON()[0].value } };
        revision.configuration_revision = 'interface-next';
        return route.fulfill({ status: 202, json: { desired_revision: 'interface-next' } });
      }
      return route.fulfill({
        headers: { ETag: '"interface-draft"' },
        json: { configuration: rigInterface, meta: revision, _links: {
          profile: link(interfaceProfile), 'rpt:effective': link(interfaceEffective), self: link(interfacePath),
        } },
      });
    });
  }
  await page.route('**' + target, route => {
    const request = route.request();
    if (request.method() === 'PATCH') {
      calls.push({ etag: request.headers()['if-match'], body: request.postDataJSON() });
      return route.fulfill({ status: 202, json: { desired_revision: 'next' } });
    }
    const etag = revision.configuration_revision === 'interface-next' ? '"profile-interface"' : '"profile-draft"';
    return route.fulfill({ headers: { ETag: etag }, json: { configuration, meta: revision, _links: {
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
  await expect(ptt.getByRole('spinbutton', { name: 'Settle (ms)', exact: true })).toHaveValue('500');
  await expect(ptt.getByText('Built-in default', { exact: true })).toHaveCount(0);
  const general = await openConfigurationTask(page, 'General Settings', 'Port settings');
  await expect(general.getByRole('spinbutton', { name: 'PTT hangtime (ms)', exact: true })).toHaveValue('200');
  const hang = general.getByRole('spinbutton', { name: 'CTCSS encode hangtime (ms)', exact: true });
  await expect(hang).toHaveValue('100');
  await hang.fill('125');
  await hang.fill('100');
  expect(calls).toHaveLength(0);
  await general.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls).toEqual([{
    etag: '"profile-draft"', body: [{ op: 'add', path: '/configuration/ctcss', value: siteCtcss }],
  }]);
});

test('TX signaling allows an inherited settle grace to be disabled for a port', async ({ page }) => {
  const calls = await profileFixture(page, {
    name: 'tx-signaling', section: 'tx/signaling', onPort: true,
    properties: { ptt: object({ timing: $defs.ptt.properties.timing }) },
    configuration: { ptt: { timing: { settle_ms: 500 } } },
    effective: { ptt: { timing: { settle_ms: 500, settle_grace_ms: 10000 } } },
    sources: { '/ptt/timing/settle_grace_ms': { kind: 'built-in' } },
  });
  await page.goto('/?view=configuration&port=' + port);
  const panel = await openConfigurationTask(page, 'Radio & Audio', 'TX signaling');
  const ptt = panel.getByRole('group', { name: 'Push-to-talk', exact: true });
  const grace = ptt.getByRole('spinbutton', { name: 'Settle grace period (ms)', exact: true });
  await expect(grace).toHaveValue('10000');
  await expect(grace).toHaveAccessibleDescription(/Set to 0 to apply the settle delay after every key-up/);
  await grace.fill('0');
  await panel.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls).toEqual([{
    etag: '"profile-draft"',
    body: [{ op: 'add', path: '/configuration/ptt/timing/settle_grace_ms', value: 0 }],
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
  await page.getByRole('button', { name: 'Save' }).click();
  await expect(inactive).toHaveAttribute('aria-invalid', 'true');
  const pinError = page.getByRole('alert').getByRole('button', { name: 'Carrier detect pin', exact: true });
  await expect(pinError).toBeVisible();
  expect(calls).toHaveLength(0);
  await source.selectOption({ label: 'Parallel' });
  await expect(pin.locator('option:checked')).toHaveText('10');
  await expect(pinError).toHaveCount(0);

  await source.selectOption({ label: 'Radio interface GPIO' });
  await expect(pins.getByRole('spinbutton', { name: /^Row.*1/ })).toHaveValue('10');
  await expect(pins.getByRole('button', { name: /Add a row to/ })).toBeDisabled();

  await source.selectOption({ label: 'Serial port' });
  await expect(pin.locator('option:not([disabled])')).toHaveText(['CTS', 'DSR', 'DCD', 'RI']);
  await page.getByRole('button', { name: 'Save' }).click();
  await expect(pin).toHaveAttribute('aria-invalid', 'true');
  expect(calls).toHaveLength(0);
  await pin.selectOption({ label: 'CTS' });
  expect(calls).toHaveLength(0);
  await page.getByRole('button', { name: 'Save' }).click();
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
  await panel.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls.length).toBe(1);
  expect(calls).toEqual([{ etag: '"profile-draft"', body: [
    { op: 'add', path: '/configuration/ctcss/tones_hz', value: [100] },
  ] }]);
});

test('a port can inherit the operating CTCSS frequency alongside its explicit tone list', async ({ page }) => {
  const siteTone = site + 'rx/signaling/';
  const siteCtcss = { source: 'dsp', enabled: true, frequency_hz: 100 };
  const local = { frequency_hz: 123, tones_hz: [100, 123] };
  const calls = await profileFixture(page, {
    name: 'rx-signaling', section: 'rx/signaling', onPort: true,
    properties: { ctcss: { $ref: '#/$defs/rxCtcss' } },
    definitions: { rxCtcss: $defs.rxCtcss, ctcssTone: $defs.ctcssTone, ctcssTones: $defs.ctcssTones,
      serialInputPin: $defs.serialInputPin },
    configuration: { ctcss: local },
    effective: { ctcss: { ...siteCtcss, ...local } },
    siteDefaults: {
      configuration: { ctcss: siteCtcss },
      effective: { ctcss: { ...siteCtcss, tones_hz: [100] } },
      sources: {
        '/ctcss/frequency_hz': { kind: 'resource', href: siteTone },
        '/ctcss/tones_hz': { kind: 'derived', sources: [link(siteTone)] },
      },
    },
  });
  await page.goto('/?view=configuration&port=' + port);
  const panel = await openConfigurationTask(page, 'Radio & Audio', 'RX signaling');
  const operating = panel.getByRole('spinbutton', { name: 'Receive CTCSS tone (Hz)', exact: true });
  const tones = panel.getByRole('group', { name: 'Tone frequencies (Hz)', exact: true });
  await expect(operating).toHaveValue('123');
  await operating.fill('100');
  await expect(tones.locator('option:checked')).toHaveText(['100', '123']);
  await panel.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"profile-draft"', body: [
    { op: 'remove', path: '/configuration/ctcss/frequency_hz' },
  ] }]);
});

test('Rig Control keeps connection options in Basic and timing in Advanced', async ({ page }) => {
  const serial = '/dev/serial/by-id/USB_Rig';
  const detached = '/dev/ttyUSB3';
  const calls = await profileFixture(page, {
    name: 'control', section: 'control', onPort: true, properties: $defs.radio.properties.control.properties,
    configuration: { retries: 2, backend: 'hamlib', hamlib: { model: 'RIG_MODEL_RETIRED', device: detached, options: {} } },
    rigChoices: { backends: { hamlib: { models: ['RIG_MODEL_IC7300', 'RIG_MODEL_DUMMY'],
      serial_models: ['RIG_MODEL_IC7300'], devices: [serial, '/dev/ttyACM0'],
      serial_settings: { RIG_MODEL_IC7300: { baud_rates: [9600, 19200], framing: true, xcat: false,
        defaults: { serial_speed: '9600', serial_parity: 'None', stop_bits: '1', data_bits: '8' } } } } } },
  });
  let reads = 0;
  page.on('request', request => { if (new URL(request.url()).pathname === rigOptions) reads += 1; });
  await page.goto('/?view=configuration&port=' + port);
  const panel = await openConfigurationTask(page, 'Radio & Audio', 'Rig Control');
  const basic = panel.getByText('Basic options', { exact: true }).locator('..');
  const advanced = panel.getByText('Advanced options', { exact: true }).locator('..');
  await expect(basic).toHaveJSProperty('open', true);
  await expect(advanced).toHaveJSProperty('open', false);
  const model = basic.getByRole('combobox', { name: 'Model', exact: true });
  const device = basic.getByRole('combobox', { name: 'Device', exact: true });
  await expect(model.locator('option:checked')).toHaveText(/Currently configured:.*RETIRED/);
  await expect(device.locator('option:checked')).toHaveText(/Currently configured:.*ttyUSB3/);
  await model.selectOption({ label: 'Icom IC-7300' });
  await device.selectOption({ label: 'Custom device' });
  await expect(panel.getByRole('textbox', { name: 'Device address or path', exact: true })).toHaveValue(detached);
  await panel.getByRole('textbox', { name: 'Device address or path', exact: true }).fill('radio.local:4532');
  await expect(basic.getByRole('combobox', { name: 'Baud rate', exact: true })).toHaveCount(0);
  await device.selectOption({ label: serial });
  await expect(panel.getByRole('textbox', { name: 'Device address or path', exact: true })).toHaveCount(0);
  const baud = basic.getByRole('combobox', { name: 'Baud rate', exact: true });
  const parity = basic.getByRole('combobox', { name: 'Parity', exact: true });
  await expect(baud.getByRole('option')).toHaveText([/^Model default \(.*9600.*\)$/, '9600', '19200']);
  await expect(parity.locator('option:checked')).toHaveText(/^Model default \(.*None.*\)$/);
  await expect(basic.getByRole('combobox', { name: 'Data bits', exact: true })).toBeVisible();
  await expect(basic.getByRole('combobox', { name: 'Stop bits', exact: true })).toBeVisible();
  await expect(basic.getByRole('combobox', { name: 'Flow control', exact: true })).toBeVisible();
  await expect(basic.getByRole('textbox', { name: 'Option name', exact: true })).toHaveCount(0);
  await expect(basic.getByRole('button', { name: 'Add option', exact: true })).toHaveCount(0);
  await expect(advanced.getByRole('spinbutton', { name: 'Retries', exact: true })).toHaveCount(0);
  await advanced.getByText('Advanced options', { exact: true }).click();
  for (const name of ['Retries', 'Timeout retries', 'Timeout (ms)', 'Poll interval (ms)']) {
    await expect(advanced.getByRole('spinbutton', { name, exact: true })).toBeVisible();
  }
  const retries = advanced.getByRole('spinbutton', { name: 'Retries', exact: true });
  await retries.fill('11');
  await advanced.getByText('Advanced options', { exact: true }).click();
  await panel.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(advanced).toHaveJSProperty('open', true);
  await expect(retries).toHaveAttribute('aria-invalid', 'true');
  await retries.fill('2');
  await advanced.getByText('Advanced options', { exact: true }).click();
  await baud.selectOption('19200');
  await parity.selectOption('Even');

  expect(calls).toHaveLength(0);
  await panel.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls.length).toBe(1);
  expect(calls).toEqual([{ etag: '"profile-draft"', body: [
    { op: 'replace', path: '/configuration/hamlib/device', value: serial },
    { op: 'replace', path: '/configuration/hamlib/model', value: 'RIG_MODEL_IC7300' },
    { op: 'add', path: '/configuration/hamlib/options/serial_parity', value: 'Even' },
    { op: 'add', path: '/configuration/hamlib/options/serial_speed', value: '19200' },
  ] }]);
  expect(reads).toBe(1);
});

test('a local-only Xcat rig rejects a network address and accepts a serial path when discovery is empty', async ({ page }) => {
  const savedDevice = '/dev/ttyUSB3';
  const chosenPath = '/dev/serial/by-id/RadioControl';
  const calls = await profileFixture(page, {
    name: 'control', section: 'control', onPort: true, properties: $defs.radio.properties.control.properties,
    configuration: { enabled: true, backend: 'hamlib', hamlib: {
      model: 'RIG_MODEL_XCAT', device: savedDevice, options: { xcat_band: '2m' },
    } },
    rigChoices: { backends: { hamlib: {
      models: ['RIG_MODEL_XCAT'], serial_models: ['RIG_MODEL_XCAT'], devices: [],
      serial_settings: { RIG_MODEL_XCAT: { baud_rates: [19200], framing: false, xcat: true,
        defaults: { serial_speed: '19200' } } },
    } } },
  });
  await page.goto('/?view=configuration&port=' + port);
  const panel = await openConfigurationTask(page, 'Radio & Audio', 'Rig Control');
  await expect(panel.getByText('No rig control devices reported.', { exact: true })).toBeVisible();
  const model = panel.getByRole('combobox', { name: 'Model', exact: true });
  await expect(model.locator('option:checked')).toHaveText('Motorola Syntor X (Xcat)');
  const device = panel.getByRole('combobox', { name: 'Device', exact: true });
  const address = panel.getByRole('textbox', { name: 'Device address or path', exact: true });
  await device.selectOption({ label: 'Custom device' });
  await expect(address).toHaveValue(savedDevice);
  await address.fill('rig.local:4532');
  const save = panel.getByRole('button', { name: 'Save', exact: true });
  await save.press('Enter');
  await expect(model).toHaveAccessibleDescription('Select a local serial device for this model.');
  expect(calls).toHaveLength(0);

  await address.fill(chosenPath);
  await expect(model.locator('option:checked')).toHaveText('Motorola Syntor X (Xcat)');
  await save.press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"profile-draft"', body: [
    { op: 'replace', path: '/configuration/hamlib/device', value: chosenPath },
  ] }]);
});

test('Rig Control without an advertised inventory leaves an inactive model untouched', async ({ page }) => {
  const calls = await profileFixture(page, {
    name: 'control', section: 'control', onPort: true, properties: $defs.radio.properties.control.properties,
    configuration: { enabled: false }, rigChoices: { backends: { hamlib: {} } },
  });
  await page.goto('/?view=configuration&port=' + port);
  const panel = await openConfigurationTask(page, 'Radio & Audio', 'Rig Control');
  await expect(panel.getByText('No rig control devices reported.', { exact: true })).toBeVisible();
  await expect(panel.getByText('No rig models reported.', { exact: true })).toBeVisible();
  await expect(panel.getByRole('combobox', { name: 'Model', exact: true })).toBeDisabled();
  const device = panel.getByRole('combobox', { name: 'Device', exact: true });
  await device.selectOption({ label: 'Custom device' });
  const address = panel.getByRole('textbox', { name: 'Device address or path', exact: true });
  await expect(address).toBeEmpty();
  await device.selectOption('');
  await expect(address).toHaveCount(0);
  expect(calls).toHaveLength(0);
});

test('Xcat replaces incompatible overrides and offers its radio defaults', async ({ page }) => {
  const serial = '/dev/ttyUSB0';
  const calls = await profileFixture(page, {
    name: 'control', section: 'control', onPort: true, properties: $defs.radio.properties.control.properties,
    configuration: { enabled: true, backend: 'hamlib', hamlib: { model: 'RIG_MODEL_RETIRED', device: serial,
      options: { serial_parity: 'Even', civaddr: '0x20' } } },
    rigChoices: { backends: { hamlib: {
      models: ['RIG_MODEL_XCAT'], serial_models: ['RIG_MODEL_XCAT'], devices: ['/dev/ttyUSB1'],
      serial_settings: { RIG_MODEL_XCAT: { baud_rates: [9600, 19200], framing: false, xcat: true,
        defaults: { serial_speed: '19200' } } },
    } } },
  });
  await page.goto('/?view=configuration&port=' + port);
  const panel = await openConfigurationTask(page, 'Radio & Audio', 'Rig Control');
  const basic = panel.getByText('Basic options', { exact: true }).locator('..');
  const device = basic.getByRole('combobox', { name: 'Device', exact: true });
  const customDevice = basic.getByRole('textbox', { name: 'Device address or path', exact: true });
  await expect(device.locator('option:checked')).toHaveText(/Currently configured.*\/dev\/ttyUSB0/u);
  await device.selectOption({ label: 'Custom device' });
  await expect(customDevice).toHaveValue(serial);
  await device.selectOption('current');
  await expect(customDevice).toHaveCount(0);
  await expect(basic.getByRole('combobox', { name: 'Model', exact: true })).toHaveValue('current');

  await basic.getByRole('combobox', { name: 'Model', exact: true }).selectOption({ label: 'Motorola Syntor X (Xcat)' });
  await expect(basic.getByRole('combobox', { name: 'Baud rate', exact: true }).locator('option:checked'))
    .toHaveText(/^Model default \(.*19200.*\)$/);
  await expect(basic.getByRole('combobox', { name: 'Parity', exact: true })).toHaveCount(0);
  const band = basic.getByRole('combobox', { name: 'Radio band', exact: true });
  await expect(band).toHaveAttribute('required', '');
  await band.selectOption('2m');
  const address = basic.getByRole('textbox', { name: 'CI-V address', exact: true });
  await expect(address).toHaveValue('0x20');
  const save = panel.getByRole('button', { name: 'Save', exact: true });
  await address.fill('0xE0');
  await save.press('Enter');
  await expect(address).toHaveAttribute('aria-invalid', 'true');
  expect(calls).toHaveLength(0);
  await address.fill('0x27');
  await save.press('Enter');
  await expect.poll(() => calls.length).toBe(1);
  expect(calls[0].body).toHaveLength(4);
  expect(calls[0].body).toEqual(expect.arrayContaining([
    { op: 'replace', path: '/configuration/hamlib/model', value: 'RIG_MODEL_XCAT' },
    { op: 'remove', path: '/configuration/hamlib/options/serial_parity' },
    { op: 'add', path: '/configuration/hamlib/options/xcat_band', value: '2m' },
    { op: 'replace', path: '/configuration/hamlib/options/civaddr', value: '0x27' },
  ]));
});

test('Rig Control resets local overrides and keeps the physical binding and Xcat band', async ({ page }) => {
  const device = '/dev/ttyUSB0';
  const calls = await profileFixture(page, {
    name: 'control', section: 'control', onPort: true, properties: $defs.radio.properties.control.properties,
    configuration: { enabled: true, backend: 'hamlib', hamlib: { model: 'RIG_MODEL_XCAT', device,
      options: { xcat_band: '2m', civaddr: '0x27', serial_speed: '9600' } } },
    rigChoices: { backends: { hamlib: {
      models: ['RIG_MODEL_XCAT'], serial_models: ['RIG_MODEL_XCAT'], devices: [device],
      serial_settings: { RIG_MODEL_XCAT: { baud_rates: [9600, 19200], framing: false, xcat: true,
        defaults: { serial_speed: '19200' } } },
    } } },
  });
  await page.goto('/?view=configuration&port=' + port);
  const panel = await openConfigurationTask(page, 'Radio & Audio', 'Rig Control');
  await expect(panel.getByRole('combobox', { name: 'Baud rate', exact: true })).toHaveValue('9600');
  await panel.getByRole('button', { name: 'Reset to Defaults', exact: true }).press('Enter');
  await expect(panel.getByRole('combobox', { name: 'Baud rate', exact: true }).locator('option:checked'))
    .toHaveText(/^Model default \(.*19200.*\)$/);
  await expect(panel.getByRole('textbox', { name: 'CI-V address', exact: true })).toHaveValue('');
  await expect(panel.getByRole('combobox', { name: 'Radio band', exact: true })).toHaveValue('2m');
  await panel.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls.length).toBe(1);
  expect(calls[0].body).toHaveLength(2);
  expect(calls[0].body).toEqual(expect.arrayContaining([
    { op: 'remove', path: '/configuration/hamlib/options/civaddr' },
    { op: 'remove', path: '/configuration/hamlib/options/serial_speed' },
  ]));
});

test('Choosing a rig model default overrides an inherited connection setting', async ({ page }) => {
  const device = '/dev/ttyUSB0';
  const configuration = { backend: 'hamlib', hamlib: { model: 'RIG_MODEL_IC7300', device } };
  const calls = await profileFixture(page, {
    name: 'control', section: 'control', onPort: true, properties: $defs.radio.properties.control.properties,
    configuration,
    effective: { ...configuration, hamlib: { ...configuration.hamlib, options: { serial_speed: '19200' } } },
    rigChoices: { backends: { hamlib: {
      models: ['RIG_MODEL_IC7300'], serial_models: ['RIG_MODEL_IC7300'], devices: [device],
      serial_settings: { RIG_MODEL_IC7300: { baud_rates: [9600, 19200], framing: true, xcat: false,
        defaults: { serial_speed: '9600' } } },
    } } },
  });
  await page.goto('/?view=configuration&port=' + port);
  const panel = await openConfigurationTask(page, 'Radio & Audio', 'Rig Control');
  const baud = panel.getByRole('combobox', { name: 'Baud rate', exact: true });
  await expect(baud).toHaveValue('19200');
  await baud.selectOption('');
  await panel.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls.length).toBe(1);
  expect(calls[0].body).toEqual([
    { op: 'add', path: '/configuration/hamlib/options', value: { serial_speed: '9600' } },
  ]);
});

test('moving a network rig to a serial device requires a compatible model before saving', async ({ page }) => {
  const serial = '/dev/ttyUSB2';
  const calls = await profileFixture(page, {
    name: 'control', section: 'control', onPort: true, properties: $defs.radio.properties.control.properties,
    configuration: { enabled: true, backend: 'hamlib',
      hamlib: { model: 'RIG_MODEL_DUMMY', device: 'radio.local:4532' } },
    rigChoices: {
      models: ['RIG_MODEL_DUMMY', 'RIG_MODEL_IC7300'], serial_models: ['RIG_MODEL_IC7300'],
      devices: [serial],
    },
  });
  await page.goto('/?view=configuration&port=' + port);
  const panel = await openConfigurationTask(page, 'Radio & Audio', 'Rig Control');
  const device = panel.getByRole('combobox', { name: 'Device', exact: true });
  const model = panel.getByRole('combobox', { name: 'Model', exact: true });
  const save = panel.getByRole('button', { name: 'Save', exact: true });
  await expect(model.locator('option:checked')).toHaveText(/dummy/i);
  await expect(device.locator('option:checked')).toHaveText(/radio\.local:4532/);

  await device.selectOption({ label: serial });
  await expect(model).toHaveValue('');
  await expect(model.locator('option:not([value=""])')).toHaveText(['Icom IC-7300']);
  await save.press('Enter');
  await expect(model).toHaveAttribute('aria-invalid', 'true');
  expect(calls).toHaveLength(0);

  await model.selectOption({ label: 'Icom IC-7300' });
  await expect(model).not.toHaveAttribute('aria-invalid', 'true');
  await save.press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"profile-draft"', body: [
    { op: 'replace', path: '/configuration/hamlib/device', value: serial },
    { op: 'replace', path: '/configuration/hamlib/model', value: 'RIG_MODEL_IC7300' },
  ] }]);
});

test('moving a serial rig to rigctld drops serial overrides from the saved settings', async ({ page }) => {
  const serial = '/dev/ttyUSB2';
  const server = 'radio.local:4532';
  const calls = await profileFixture(page, {
    name: 'control', section: 'control', onPort: true, properties: $defs.radio.properties.control.properties,
    configuration: { enabled: true, backend: 'hamlib', hamlib: {
      model: 'RIG_MODEL_IC7300', device: serial, options: { serial_speed: '19200', serial_parity: 'Even' },
    } },
    rigChoices: { backends: { hamlib: {
      models: ['RIG_MODEL_IC7300', 'RIG_MODEL_NETRIGCTL'], serial_models: ['RIG_MODEL_IC7300'], devices: [serial],
      serial_settings: { RIG_MODEL_IC7300: { baud_rates: [9600, 19200], framing: true,
        defaults: { serial_speed: '9600' } } },
    } } },
  });
  await page.goto('/?view=configuration&port=' + port);
  const panel = await openConfigurationTask(page, 'Radio & Audio', 'Rig Control');
  const baud = panel.getByRole('combobox', { name: 'Baud rate', exact: true });
  await expect(baud).toHaveValue('19200');
  await panel.getByRole('combobox', { name: 'Device', exact: true }).selectOption({ label: 'Custom device' });
  await panel.getByRole('textbox', { name: 'Device address or path', exact: true }).fill(server);
  await panel.getByRole('combobox', { name: 'Model', exact: true }).selectOption({ label: 'Hamlib NET rigctl' });
  await expect(baud).toHaveCount(0);
  expect(calls).toHaveLength(0);

  await panel.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls).toHaveLength(1);
  expect(calls[0].body).toHaveLength(4);
  expect(calls[0].body).toEqual(expect.arrayContaining([
    { op: 'replace', path: '/configuration/hamlib/device', value: server },
    { op: 'replace', path: '/configuration/hamlib/model', value: 'RIG_MODEL_NETRIGCTL' },
    { op: 'remove', path: '/configuration/hamlib/options/serial_speed' },
    { op: 'remove', path: '/configuration/hamlib/options/serial_parity' },
  ]));
});

test('Rig Control sorts compatible models by display name and saves both in one draft', async ({ page }) => {
  const rigChoices = { backends: {
    hamlib: { models: ['RIG_MODEL_TMV71', 'RIG_MODEL_IC7300', 'RIG_MODEL_DUMMY', 'RIG_MODEL_NEW_SERIAL',
      'RIG_MODEL_SA818V', 'RIG_MODEL_SA818U'],
      serial_models: ['RIG_MODEL_TMV71', 'RIG_MODEL_IC7300', 'RIG_MODEL_NEW_SERIAL', 'RIG_MODEL_SA818V', 'RIG_MODEL_SA818U'],
      model_labels: { RIG_MODEL_IC7300: 'IC-7300', RIG_MODEL_NEW_SERIAL: 'A new serial rig' },
      serial_settings: {
        RIG_MODEL_SA818V: { framing: false, sa818: true }, RIG_MODEL_SA818U: { framing: false, sa818: true },
      },
      devices: ['/dev/ttyUSB1'] },
    parallel: { models: ['rbi-1', 'rtx', '16-channel'], devices: ['/dev/parport0', '/dev/parport1'] },
  } };
  const calls = await profileFixture(page, {
    name: 'control', section: 'control', onPort: true, properties: $defs.radio.properties.control.properties,
    configuration: { backend: 'hamlib', hamlib: { model: 'RIG_MODEL_IC7300', device: '/dev/ttyUSB1' } },
    rigChoices,
  });
  await page.goto('/?view=configuration&port=' + port);
  const panel = await openConfigurationTask(page, 'Radio & Audio', 'Rig Control');
  await expect(panel.getByRole('combobox', { name: 'Backend', exact: true })).toHaveCount(0);
  const device = panel.getByRole('combobox', { name: 'Device', exact: true });
  const model = panel.getByRole('combobox', { name: 'Model', exact: true });
  await expect(device.locator('option:checked')).toHaveText('/dev/ttyUSB1');
  await expect(model.locator('option:checked')).toHaveText('Icom IC-7300');
  await expect(model.locator('option:not([value=""])')).toHaveText([
    'A new serial rig', 'Icom IC-7300', 'Kenwood TM-V71A / TM-V71E', 'NiceRF SA818-U (UHF)', 'NiceRF SA818-V (VHF)',
  ]);
  await expect(model.getByRole('option', { name: 'Dummy', exact: false })).toHaveCount(0);
  await expect(panel.getByRole('group', { name: 'Audio filters', exact: true })).toHaveCount(0);
  await expect(panel.getByRole('combobox', { name: 'Tail tone', exact: true })).toHaveCount(0);

  await device.selectOption({ label: 'Custom device' });
  await panel.getByRole('textbox', { name: 'Device address or path', exact: true }).fill('radio.local:4532');
  await expect(model.getByRole('option', { name: /SA818/ })).toHaveCount(0);
  await device.selectOption({ label: '/dev/ttyUSB1' });

  await device.selectOption({ label: '/dev/parport1' });
  await expect(model.getByRole('option', { name: 'Icom IC-7300', exact: true })).toHaveCount(0);
  await expect(model.locator('option:not([value=""])')).toHaveText([
    '16-channel parallel selector', 'Doug Hall RBI-1', 'Ritron RTX',
  ]);
  await model.selectOption({ label: 'Ritron RTX' });

  await device.selectOption({ label: '/dev/ttyUSB1' });
  await expect(model.locator('option:checked')).toHaveText('Icom IC-7300');
  await device.selectOption({ label: '/dev/parport1' });
  await expect(model.locator('option:checked')).toHaveText('Ritron RTX');
  await expect(panel.getByRole('button', { name: 'Save', exact: true })).toHaveCount(1);
  expect(calls).toHaveLength(0);
  await panel.getByRole('button', { name: 'Save', exact: true }).click();
  await expect.poll(() => calls).toEqual([{ etag: '"profile-draft"', body: [
    { op: 'replace', path: '/configuration/backend', value: 'parallel' },
    { op: 'add', path: '/configuration/parallel', value: { device: '/dev/parport1', model: 'rtx' } },
  ] }]);
});

async function sa818Fixture(page, options) {
  const model = 'RIG_MODEL_SA818U';
  const vhf = 'RIG_MODEL_SA818V';
  const device = '/dev/ttyUSB1';
  const calls = await profileFixture(page, {
    name: 'control', section: 'control', onPort: true, properties: $defs.radio.properties.control.properties,
    configuration: { backend: 'hamlib', hamlib: { model, device, options } },
    rigChoices: { backends: { hamlib: {
      models: [model, vhf], serial_models: [model, vhf], devices: [device],
      serial_settings: { [model]: { framing: false, sa818: true }, [vhf]: { framing: false, sa818: true } },
    } } },
  });
  await page.goto('/?view=configuration&task=control&port=' + port);
  return { calls, panel: page.getByRole('main') };
}

test('switching between SA818 models retains compatible filter settings and clears an invalid tail tone', async ({ page }) => {
  const { calls, panel } = await sa818Fixture(page, { sa818_filters: 'on,off,on', sa818_tail_tone: 'legacy-choice' });
  const tail = panel.getByRole('combobox', { name: 'Tail tone', exact: true });
  await expect(tail).toHaveValue('legacy-choice');
  await panel.getByRole('combobox', { name: 'Model', exact: true }).selectOption({ label: 'NiceRF SA818-V (VHF)' });
  const filters = panel.getByRole('group', { name: 'Audio filters', exact: true });
  await expect(filters.getByRole('combobox', { name: 'Emphasis', exact: true })).toHaveValue('on');
  await expect(filters.getByRole('combobox', { name: 'High-pass filter', exact: true })).toHaveValue('off');
  await expect(filters.getByRole('combobox', { name: 'Low-pass filter', exact: true })).toHaveValue('on');
  await expect(tail.locator('option:checked')).toHaveText('Use radio setting');
  await panel.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"profile-draft"', body: [
    { op: 'replace', path: '/configuration/hamlib/model', value: 'RIG_MODEL_SA818V' },
    { op: 'remove', path: '/configuration/hamlib/options/sa818_tail_tone' },
  ] }]);
});

test('SA818 sends an explicit three-filter tuple and keeps the radio default for tail tone', async ({ page }) => {
  const { calls, panel } = await sa818Fixture(page, { sa818_tail_tone: 'on' });
  const filters = panel.getByRole('group', { name: 'Audio filters', exact: true });
  const override = filters.getByRole('checkbox', { name: 'Override radio filters', exact: true });
  const tail = panel.getByRole('combobox', { name: 'Tail tone', exact: true });
  await expect(override).not.toBeChecked();
  await expect(tail).toHaveValue('on');
  await override.check();
  await filters.getByRole('combobox', { name: 'Emphasis', exact: true }).selectOption('off');
  const save = panel.getByRole('button', { name: 'Save', exact: true });
  await save.press('Enter');
  await expect(panel.getByRole('alert').filter({ hasText: /High-pass filter/ })).toBeVisible();
  expect(calls).toHaveLength(0);

  await filters.getByRole('combobox', { name: 'High-pass filter', exact: true }).selectOption('on');
  await filters.getByRole('combobox', { name: 'Low-pass filter', exact: true }).selectOption('off');
  await tail.selectOption({ label: 'Use radio setting' });
  await save.press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"profile-draft"', body: [
    { op: 'add', path: '/configuration/hamlib/options/sa818_filters', value: 'off,on,off' },
    { op: 'remove', path: '/configuration/hamlib/options/sa818_tail_tone' },
  ] }]);
});

test('SA818 can keep the current radio filters and set a tail tone independently', async ({ page }) => {
  const { calls, panel } = await sa818Fixture(page, { sa818_filters: 'on,off,on' });
  const filters = panel.getByRole('group', { name: 'Audio filters', exact: true });
  const tail = panel.getByRole('combobox', { name: 'Tail tone', exact: true });
  await expect(filters.getByRole('combobox', { name: 'Emphasis', exact: true })).toHaveValue('on');
  await expect(filters.getByRole('combobox', { name: 'High-pass filter', exact: true })).toHaveValue('off');
  await expect(filters.getByRole('combobox', { name: 'Low-pass filter', exact: true })).toHaveValue('on');
  await expect(tail.locator('option:checked')).toHaveText('Use radio setting');
  await tail.selectOption('on');
  await filters.getByRole('checkbox', { name: 'Override radio filters', exact: true }).uncheck();
  await expect(filters.getByRole('combobox')).toHaveCount(0);
  await panel.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"profile-draft"', body: [
    { op: 'remove', path: '/configuration/hamlib/options/sa818_filters' },
    { op: 'add', path: '/configuration/hamlib/options/sa818_tail_tone', value: 'on' },
  ] }]);
});

async function editFirstMemory(page) {
  await page.goto('/?view=configuration&task=memories');
  const panel = page.getByRole('main').locator('.workspace-page');
  const table = panel.getByRole('table', { name: 'Memories', exact: true });
  await table.getByRole('button', { name: /^Actions for/ }).first().press('Enter');
  await table.getByRole('menuitem', { name: 'Edit', exact: true }).press('Enter');
  return page.getByRole('dialog');
}

test('memory offset accepts disabled zero and requires a positive MHz value when enabled', async ({ page }) => {
  const calls = await profileFixture(page, {
    name: 'memories', section: 'memories', properties: { entries: $defs.radio.properties.memories },
    definitions: { memory: $defs.memory, memoryOffset: $defs.memoryOffset, memoryCtcss: $defs.memoryCtcss },
    configuration: { entries: [{ frequency: 146.52, mode: 'FM', offset: { enabled: false, direction: 'plus', frequency: 0 },
      tx_ctcss: { enabled: false, frequency: 100 }, rx_ctcss: { enabled: false, frequency: 100 } }] },
  });
  const dialog = await editFirstMemory(page);
  const offset = dialog.getByRole('group', { name: 'Offset', exact: true });
  const enabled = offset.getByRole('checkbox', { name: /^\u2068?Offset\u2069? Enabled$/ });
  const frequency = offset.getByRole('spinbutton', { name: 'Offset magnitude (MHz)', exact: true });
  const base = dialog.getByRole('spinbutton', { name: 'Memory frequency (MHz)', exact: true });
  await expect(base).toHaveValue('146.52');
  await expect(base).toHaveAttribute('step', '0.000001');
  await expect(frequency).toHaveValue('0');
  expect(await frequency.evaluate(field => field.validity.valid)).toBe(true);
  await enabled.check();
  await expect(frequency).toHaveAttribute('min', '0.000001');
  await dialog.getByRole('button', { name: 'Save' }).click();
  await expect(frequency).toHaveAccessibleDescription('Enter a number within the allowed range.');
  expect(calls).toHaveLength(0);

  await enabled.uncheck();
  await expect(frequency).toHaveAttribute('min', '0');
  await expect(dialog.getByRole('alert')).toHaveCount(0);
  expect(await frequency.evaluate(field => field.validity.valid)).toBe(true);
  await enabled.check();
  await frequency.fill('0.0000015');
  await dialog.getByRole('button', { name: 'Save' }).click();
  await expect(frequency).toHaveAccessibleDescription(/Enter a number in increments of .*0\.000001\b/);
  expect(calls).toHaveLength(0);
  await frequency.fill('0.000001');
  await base.fill('146.5200015');
  await dialog.getByRole('button', { name: 'Save' }).click();
  await expect(base).toHaveAccessibleDescription(/Enter a number in increments of .*0\.000001\b/);
  expect(calls).toHaveLength(0);

  await base.fill('146.520001');
  await expect(dialog.getByRole('alert')).toHaveCount(0);
  await dialog.getByRole('button', { name: 'Save' }).click();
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
  const dialog = await editFirstMemory(page);
  const offset = dialog.getByRole('group', { name: 'Offset', exact: true });
  const enabled = offset.getByRole('checkbox', { name: /^\u2068?Offset\u2069? Enabled$/ });
  const frequency = offset.getByRole('spinbutton', { name: 'Offset magnitude (MHz)', exact: true });
  const save = dialog.getByRole('button', { name: 'Save', exact: true });
  await expect(frequency).toHaveValue('0.6');
  await frequency.fill('0.625');
  await expect(save).toBeEnabled();
  await frequency.fill('0');
  await save.click();
  await expect(frequency).toHaveAccessibleDescription('Enter a number within the allowed range.');
  expect(calls).toHaveLength(0);

  await enabled.uncheck();
  await expect(frequency).toHaveValue('0');
  await expect(dialog.getByRole('alert')).toHaveCount(0);
  expect(calls).toHaveLength(0);
  await dialog.getByRole('button', { name: 'Save', exact: true }).click();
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
  await page.goto('/?view=configuration&task=rig-settings');
  const panel = page.getByRole('main').locator('.workspace-page');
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
  const save = panel.getByRole('button', { name: 'Save', exact: true });
  await save.click();
  const missingLower = panel.getByRole('alert').getByRole('button', { name: 'Lower frequency (MHz)', exact: true });
  await expect(missingLower).toBeVisible();
  await missingLower.press('Enter');
  await expect(lower).toBeFocused();
  await expect(lower).toHaveAccessibleDescription('Provide a value for this field.');
  await expect(upper).toHaveValue('144');
  expect(calls).toHaveLength(0);

  await upper.fill('');
  await lower.fill('144.000001');
  await save.click();
  const missingUpper = panel.getByRole('alert').getByRole('button', { name: 'Upper frequency (MHz)', exact: true });
  await missingUpper.press('Enter');
  await expect(upper).toBeFocused();
  await expect(upper).toHaveAccessibleDescription('Provide a value for this field.');
  await expect(lower).toHaveValue('144.000001');
  expect(calls).toHaveLength(0);

  await upper.fill('144');
  await save.click();
  const error = panel.getByRole('alert').getByRole('button', { name: 'Upper frequency (MHz)', exact: true });
  await expect(error).toBeVisible();
  await error.click();
  await expect(upper).toBeFocused();
  await expect(upper).toHaveAccessibleDescription('Enter a number within the allowed range.');
  expect(calls).toHaveLength(0);

  await upper.clear();
  await lower.fill('144.000003');
  await save.click();
  await expect(upper).toHaveValue('');
  await expect(upper).toHaveAccessibleDescription('Provide a value for this field.');
  expect(calls).toHaveLength(0);

  await upper.fill('145.000002');
  expect(calls).toHaveLength(0);
  await save.click();
  await expect.poll(() => calls).toEqual([{ etag: '"profile-draft"', body: [
    { op: 'add', path: '/configuration/tx_ranges_mhz/0', value: [144.000003, 145.000002] },
  ] }]);
});

test('a lower-first frequency range keeps its input focus when reordered', async ({ page }) => {
  const calls = await profileFixture(page, {
    name: 'limits', section: 'limits', properties: $defs.radio.properties.limits.properties,
    definitions: { frequencyRangeMHz: $defs.frequencyRangeMHz },
    configuration: { modes: ['FM'], rx_ranges_mhz: [[144, 148]], tx_ranges_mhz: [[432, 438]] },
  });
  await page.goto('/?view=configuration&task=rig-settings');
  const panel = page.getByRole('main').locator('.workspace-page');
  const tx = panel.getByRole('group', { name: 'TX ranges (MHz)', exact: true });
  const lower = tx.getByRole('spinbutton', { name: 'Lower frequency (MHz)', exact: true });
  const upper = tx.getByRole('spinbutton', { name: 'Upper frequency (MHz)', exact: true });
  const save = panel.getByRole('button', { name: 'Save', exact: true });
  await tx.getByRole('button', { name: /Add a row to.*TX ranges/ }).press('Enter');
  await expect(lower).toHaveCount(2);
  await lower.last().fill('146.52');
  await expect(upper.last()).toBeEmpty();
  await save.press('Enter');
  await panel.getByRole('alert').getByRole('button', { name: 'Upper frequency (MHz)', exact: true }).press('Enter');
  await expect(upper.last()).toBeFocused();
  await expect(upper.last()).toHaveAccessibleDescription('Provide a value for this field.');
  expect(calls).toEqual([]);

  await upper.last().fill('147');
  await tx.getByRole('button', { name: /Move row .*2.* up/ }).dispatchEvent('click');
  await expect(lower.first()).toHaveValue('146.52');
  await expect(upper.first()).toHaveValue('147');
  await expect(upper.first()).toBeFocused();
  await expect(lower.last()).toHaveValue('432');
  await expect(upper.last()).toHaveValue('438');
  await save.press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"profile-draft"', body: [
    { op: 'replace', path: '/configuration/tx_ranges_mhz/0/0', value: 146.52 },
    { op: 'replace', path: '/configuration/tx_ranges_mhz/0/1', value: 147 },
    { op: 'add', path: '/configuration/tx_ranges_mhz/1', value: [432, 438] },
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
  await expect(panel.getByText('Built-in default', { exact: true })).toHaveCount(0);
  await expect(panel.getByText(/^Effective value/u)).toHaveCount(0);
  await input.fill('3.75');
  await input.press('Tab');
  await expect(input).toHaveValue('3.75');
  await expect(panel.getByRole('button', { name: 'Save', exact: true })).toBeEnabled();
  expect(calls).toHaveLength(0);
});

for (const [before, enabled, pin] of [['dsp', true], ['dsp', false], ['parallel', true, [10]]]) {
  test(`standard USB CTCSS needs no pin when switching from ${before} with enabled=${enabled}`, async ({ page }) => {
    const ctcss = { source: before, frequency_hz: 100, enabled, ...(pin && { pin }) };
    const calls = await profileFixture(page, {
      name: 'rx-signaling', section: 'rx/signaling', onPort: true,
      properties: { ctcss: { $ref: '#/$defs/rxCtcss' } },
      definitions: { rxCtcss: $defs.rxCtcss, ctcssTone: $defs.ctcssTone, ctcssTones: $defs.ctcssTones,
        serialInputPin: $defs.serialInputPin },
      configuration: { ctcss }, effective: { ctcss },
    });
    await page.goto('/?view=configuration&port=' + port);
    const panel = await openConfigurationTask(page, 'Radio & Audio', 'RX signaling');
    const source = panel.getByRole('combobox', { name: 'Source', exact: true });
    await source.selectOption({ label: 'Standard USB CTCSS input' });
    await expect(source).toHaveAccessibleDescription(/Leave the pin override empty/);
    expect(calls).toHaveLength(0);
    await panel.getByRole('button', { name: 'Save', exact: true }).press('Enter');
    await expect.poll(() => calls).toEqual([{
      etag: '"profile-draft"', body: [
        ...(pin ? [{ op: 'remove', path: '/configuration/ctcss/pin' }] : []),
        { op: 'replace', path: '/configuration/ctcss/source', value: 'radio_interface_gpio' },
      ],
    }]);
  });
}

test('an existing USB CTCSS pin override can be cleared back to the standard input', async ({ page }) => {
  const ctcss = { source: 'radio_interface_gpio', pin: [2], enabled: true };
  const calls = await profileFixture(page, {
    name: 'rx-signaling', section: 'rx/signaling', onPort: true,
    properties: { ctcss: { $ref: '#/$defs/rxCtcss' } },
    definitions: { rxCtcss: $defs.rxCtcss, ctcssTone: $defs.ctcssTone, ctcssTones: $defs.ctcssTones,
      serialInputPin: $defs.serialInputPin },
    configuration: { ctcss }, effective: { ctcss },
  });
  await page.goto('/?view=configuration&port=' + port);
  const panel = await openConfigurationTask(page, 'Radio & Audio', 'RX signaling');
  const pins = panel.getByRole('group', { name: 'CTCSS pin override' });
  await expect(pins.getByRole('spinbutton', { name: /^Row.*1/ })).toHaveValue('2');
  await pins.getByRole('button', { name: /Remove row.*1/ }).press('Enter');
  await expect(pins.getByRole('button', { name: /Add a row/ })).toBeFocused();
  await panel.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls).toEqual([{
    etag: '"profile-draft"', body: [{ op: 'remove', path: '/configuration/ctcss/pin' }],
  }]);
});
