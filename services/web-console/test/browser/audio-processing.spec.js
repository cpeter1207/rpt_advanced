import { readFileSync } from 'node:fs';
import { expect, test } from './runner.js';
import { openConfigurationTask, port } from './fixture.js';

const { $defs } = JSON.parse(readFileSync(new URL('../../contracts/repeater-management.schema.json', import.meta.url)));
const mount = '/api/v1';
const site = mount + '/configuration/site/';
const ports = mount + '/configuration/ports/';
const owner = ports + port + '/';
const link = href => ({ href });
const effective = path => path.replace('/configuration/', '/effective/');
const baseOrder = ['expander', 'equalizer', 'compressor', 'deesser', 'multiband_limiter', 'agc'];

const profiles = [
  ['rx-audio', 'rx/audio/', 'receiveAudio', 'Radio & Audio', 'RX audio'],
  ['tx-audio', 'tx/audio/', 'transmitAudio', 'Radio & Audio', 'TX audio'],
  ['peer-audio', 'peer-audio/', 'linkProcessing', 'Links and Phone Patch', 'Audio'],
];

const inlineStages = {
  'rx-audio': [
    ['De-emphasis', [/Corner \(Hz\)/]],
    ['Bandpass', [/Highpass \(Hz\)/, /Lowpass \(Hz\)/]],
    ['CTCSS filter', [/Highpass \(Hz\)/]],
    ['RNNoise', []],
  ],
  'tx-audio': [
    ['Pre-emphasis', [/Corner \(Hz\)/]],
    ['TX bandpass filter', [/Highpass \(Hz\)/, /Lowpass \(Hz\)/]],
  ],
  'peer-audio': [],
};

async function installProcessing(page, [profile, suffix, definition], order, localConfiguration = {}, siteDefaults = {},
  schemaDefinitions = $defs) {
  const authored = owner + suffix;
  const inherited = site + suffix;
  const profileUrl = mount + '/profiles/' + profile + '/';
  const schemaUrl = mount + '/schemas/' + profile + '/';
  const changes = mount + '/changes/';
  const relation = { ['rpt:' + profile]: link(suffix), 'rpt:sections': [link(suffix)] };
  const edits = [];
  const scoped = processing => definition === 'linkProcessing' ? processing : { processing };
  const siteConfiguration = order ? scoped({ stage_order: order, agc: { enabled: false, target_lufs: -18 } }) : siteDefaults;
  const local = { ...localConfiguration };
  let revision = 1;
  const configured = (path, configuration) => ({ configuration, _links: {
    self: link(path), profile: link(profileUrl), 'rpt:effective': link(effective(path)),
  } });
  const responses = {
    [mount + '/']: () => ({ _links: { 'rpt:site': link(site), 'rpt:ports': link(ports), describedby: link('openapi.json') } }),
    [mount + '/openapi.json']: () => ({ servers: [{ url: mount }], paths: {
      ['/configuration/ports/{port}/' + suffix]: { get: {}, patch: {
        parameters: [{ in: 'header', name: 'If-Match', required: true }],
        requestBody: { content: { 'application/json-patch+json': {} } },
      } },
    } }),
    [site]: () => ({ configuration: { name: 'Site' }, _links: { self: link(site), ...relation } }),
    [ports]: () => ({ _links: { item: [link(owner)] } }),
    [owner]: () => ({ id: port, configuration: { name: 'Radio port' }, _links: { self: link(owner), ...relation } }),
    [authored]: () => configured(authored, local),
    [inherited]: () => configured(inherited, siteConfiguration),
    [effective(inherited)]: () => ({ effective: siteConfiguration }),
    [effective(authored)]: () => {
      const a = siteConfiguration.processing ?? siteConfiguration;
      const b = local.processing ?? local;
      const effective = order ? scoped({ ...a, ...b, agc: { ...a.agc, ...b.agc } }) : { ...siteConfiguration, ...local };
      return { effective };
    },
    [profileUrl]: () => ({ profile, _links: { describedby: link(schemaUrl) } }),
    [schemaUrl]: () => ({
      title: profile, type: 'object', $defs: schemaDefinitions, required: ['configuration'],
      properties: { configuration: { $ref: '#/$defs/' + definition } },
    }),
    [changes]: () => ({ status: { active_revision: 'audio-' + revision, desired_revision: 'audio-' + revision,
      storage: 'ready', historical_activation: 'confirmed' } }),
  };
  await page.route('**/api/v1/**', async route => {
    const request = route.request();
    const { pathname } = new URL(request.url());
    if (request.method() === 'PATCH' && pathname === authored) {
      expect(request.headers()['if-match']).toBe('"audio-' + revision + '"');
      const patch = request.postDataJSON();
      edits.push(patch);
      for (const { op, path, value } of patch) {
        const fields = path.split('/').slice(2);
        const target = fields.slice(0, -1).reduce((object, key) => object[key], local);
        if (op === 'remove') delete target[fields.at(-1)];
        else target[fields.at(-1)] = value;
      }
      revision++;
      return route.fulfill({ status: 202, json: { desired_revision: 'audio-' + revision,
        _links: { self: link(authored), 'rpt:changes': link(changes) } } });
    }
    const response = responses[pathname]?.();
    return route.fulfill({ status: response ? 200 : 404, headers: { ETag: '"audio-' + revision + '"' },
      json: { ...response, meta: { configuration_revision: 'audio-' + revision } } });
  });
  return { edits, processing: () => local.processing ?? local };
}

for (const profile of profiles) {
  const [name, , , family, pageName] = profile;
  test(name + ' orders, enables and configures stages in the audio chain', async ({ page }) => {
    if (name === 'rx-audio') await page.setViewportSize({ width: 320, height: 800 });
    const initial = name === 'peer-audio' ? baseOrder.slice(0, 2) : baseOrder;
    const { edits, processing } = await installProcessing(page, profile, initial);
    await page.goto('/?view=configuration&port=' + port);
    await openConfigurationTask(page, family, pageName);
    const chain = page.getByRole('table', { name: 'Audio processing chain' });
    await expect(chain.getByRole('columnheader')).toHaveText(['Stage', 'Controls']);
    const ordered = name === 'peer-audio'
      ? ['Expander', 'Equalizer', 'AGC', 'De-esser', 'Compressor', 'Multiband limiter']
      : ['Expander', 'Equalizer', 'Compressor', 'De-esser', 'Multiband limiter', 'AGC'];
    const prefix = name === 'rx-audio'
      ? ['De-emphasis', 'Input gain (dB)', 'Bandpass', 'CTCSS filter', 'RNNoise', 'Processing stages']
      : ['Input gain (dB)'].concat(name === 'tx-audio' ? 'Processing stages' : []);
    const suffix = {
      'rx-audio': ['Peak limiter', 'Output gain (dB)'],
      'tx-audio': ['Pre-emphasis', 'Output gain (dB)', 'TX bandpass filter', 'Peak limiter'],
      'peer-audio': ['Peak limiter', 'Output gain (dB)'],
    }[name];
    await expect(chain.getByRole('rowheader')).toHaveText([...prefix, ...ordered, ...suffix]);
    const row = stage => chain.getByRole('row').filter({ has: page.getByRole('rowheader', { name: stage, exact: true }) });
    for (const [stage, numericLabels] of inlineStages[name]) {
      const controls = row(stage);
      await expect(controls.getByRole('button', { name: /Configure/ })).toHaveCount(0);
      await expect(controls.getByRole('button', { name: /^(Enable|Disable) / })).toHaveCount(1);
      await expect(controls.getByRole('checkbox')).toHaveCount(0);
      await expect(controls.getByRole('spinbutton')).toHaveCount(numericLabels.length);
      for (const label of numericLabels) {
        await expect(controls.getByRole('spinbutton', { name: label })).toBeEditable();
      }
    }
    for (const stage of ['Input gain (dB)', 'Output gain (dB)']) {
      const controls = row(stage);
      await expect(controls.getByRole('button', { name: /Configure/ })).toHaveCount(0);
      await expect(controls.getByRole('spinbutton', { name: stage, exact: true })).toBeEditable();
      await expect(controls.getByRole('slider')).toHaveCount(1);
    }
    const save = page.getByRole('button', { name: 'Save', exact: true });
    if (name === 'rx-audio') {
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(320);
      const filter = row('CTCSS filter');
      const mode = filter.getByRole('combobox', { name: /Operating mode/ });
      await expect(mode.locator('option')).toHaveText(['Disabled', 'Notch', 'Highpass']);
      await mode.selectOption({ label: 'Notch' });
      await filter.getByRole('button', { name: 'Disable CTCSS filter', exact: true }).press('Enter');
      await expect(mode.locator('option:checked')).toHaveText('Disabled');
      await filter.getByRole('button', { name: 'Enable CTCSS filter', exact: true }).press('Enter');
      await expect(mode.locator('option:checked')).toHaveText('Notch');
      await page.getByRole('button', { name: 'Discard draft', exact: true }).press('Enter');
      await expect(mode.locator('option:checked')).toHaveText('Highpass');
    }
    const compressor = row('Compressor');
    const agc = row('AGC');
    await expect(compressor.getByRole('button', { name: /Move up/ })).toBeEnabled();
    await expect(row('Peak limiter').getByRole('button', { name: /Move/ })).toHaveCount(0);
    const configure = agc.getByRole('button', { name: /Configure/ });
    const dialog = page.getByRole('dialog', { name: /Configure.*AGC/ });
    const target = page.getByRole('spinbutton', { name: 'Target loudness (LUFS)', exact: true });
    const close = dialog.getByRole('button', { name: 'Close', exact: true });

    await expect(save).toBeDisabled();
    await expect(target).toHaveCount(0);
    await configure.press('Enter');
    await expect(dialog).toBeVisible();
    await expect(target).toHaveValue('-18');
    await page.keyboard.press('Escape');
    await expect(configure).toBeFocused();
    await expect(save).toBeDisabled();
    if (name !== 'peer-audio') {
      await compressor.getByRole('button', { name: /Move up/ }).press('Enter');
      await expect(chain.getByRole('rowheader', { name: /^(Expander|Equalizer|Compressor)$/ })).toHaveText([
        'Expander', 'Compressor', 'Equalizer',
      ]);
    }
    await agc.getByRole('button', { name: /Enable/ }).press('Enter');
    await agc.getByRole('button', { name: /Disable/ }).press('Enter');
    await agc.getByRole('button', { name: /Enable/ }).press('Enter');
    await expect(agc.getByRole('button', { name: /Disable/ })).toBeEnabled();
    await configure.press('Enter');
    await target.fill('1');
    await close.press('Enter');
    await expect(target).toBeFocused();
    await target.fill('-20');
    await target.press('Enter');
    await expect(dialog).toBeVisible();
    expect(edits).toHaveLength(0);
    await close.press('Enter');
    await expect(dialog).toBeHidden();
    await expect(configure).toBeFocused();
    expect(edits).toHaveLength(0);
    await save.press('Enter');
    await expect(page.getByText(/Active revision.*audio-2/)).toBeVisible();
    expect(processing()).toMatchObject({
      stage_order: name === 'peer-audio'
        ? ['expander', 'equalizer', 'agc', 'deesser', 'compressor', 'multiband_limiter']
        : ['expander', 'compressor', 'equalizer', 'deesser', 'multiband_limiter', 'agc'],
      agc: { enabled: true, target_lufs: -20 },
    });
    await expect(agc.getByRole('button', { name: /Disable/ })).toBeEnabled();
  });
}


test('moving a processing stage to the end keeps focus on its remaining move control', async ({ page }) => {
  const profile = profiles.find(([key]) => key === 'rx-audio');
  const { edits, processing } = await installProcessing(page, profile, baseOrder);
  await page.goto('/?view=configuration&port=' + port);
  await openConfigurationTask(page, 'Radio & Audio', 'RX audio');
  const chain = page.getByRole('table', { name: 'Audio processing chain' });
  const limiter = chain.getByRole('row').filter({ has: page.getByRole('rowheader', { name: 'Multiband limiter', exact: true }) });
  const down = limiter.getByRole('button', { name: /^Move down/ });
  const up = limiter.getByRole('button', { name: /^Move up/ });
  const gain = chain.getByRole('spinbutton', { name: 'Input gain (dB)', exact: true });
  await gain.focus();
  // Assistive activation can invoke the action without focusing its button.
  await down.evaluate(button => button.click());
  await expect(down).toBeDisabled();
  await expect(gain).toBeFocused();
  await up.press('Enter');
  await down.press('Enter');
  await expect(down).toBeDisabled();
  await expect(up).toBeFocused();
  await expect(chain.getByRole('rowheader', { name: /^(AGC|Multiband limiter)$/ })).toHaveText(['AGC', 'Multiband limiter']);
  expect(edits).toHaveLength(0);
  await page.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(page.getByText(/Active revision.*audio-2/)).toBeVisible();
  expect(processing().stage_order).toEqual(['expander', 'equalizer', 'compressor', 'deesser', 'agc', 'multiband_limiter']);
});

test('enabling a previously disabled CTCSS filter uses the advertised mode default', async ({ page }) => {
  const profile = profiles.find(([key]) => key === 'rx-audio');
  const { edits } = await installProcessing(page, profile, baseOrder, { processing: { ctcss_filter: { mode: 'disabled' } } });
  await page.goto('/?view=configuration&port=' + port);
  await openConfigurationTask(page, 'Radio & Audio', 'RX audio');
  const filter = page.getByRole('row').filter({ has: page.getByRole('rowheader', { name: 'CTCSS filter', exact: true }) });
  const mode = filter.getByRole('combobox', { name: /Operating mode/ });
  await expect(mode.locator('option:checked')).toHaveText('Disabled');
  await filter.getByRole('button', { name: 'Enable CTCSS filter', exact: true }).press('Enter');
  await expect(mode.locator('option:checked')).toHaveText('Highpass');
  await page.getByRole('button', { name: 'Discard draft', exact: true }).press('Enter');
  await expect(mode.locator('option:checked')).toHaveText('Disabled');
  expect(edits).toHaveLength(0);
});

test('TX bandpass follows movable processing stages before any processing override is saved', async ({ page }) => {
  const profile = profiles.find(([key]) => key === 'tx-audio');
  const { edits, processing } = await installProcessing(page, profile);
  await page.goto('/?view=configuration&port=' + port);
  await openConfigurationTask(page, 'Radio & Audio', 'TX audio');
  const chain = page.getByRole('table', { name: 'Audio processing chain' });
  const row = chain.getByRole('row').filter({ has: page.getByRole('rowheader', { name: 'TX bandpass filter' }) });
  await expect(chain.getByRole('rowheader')).toHaveText([
    'Input gain (dB)', 'Processing stages', 'Equalizer', 'Expander', 'AGC', 'De-esser', 'Compressor',
    'Multiband limiter', 'Pre-emphasis', 'Output gain (dB)', 'TX bandpass filter', 'Peak limiter',
  ]);
  await expect(row.getByRole('button', { name: /Move/ })).toHaveCount(0);
  await expect(row.getByRole('button', { name: /Configure/ })).toHaveCount(0);
  await expect(row.getByRole('spinbutton', { name: /Highpass/ })).toHaveValue('0');
  const lowpass = row.getByRole('spinbutton', { name: /Lowpass/ });
  await expect(lowpass).toHaveValue('8000');
  await lowpass.fill('5000');
  await row.getByRole('button', { name: 'Enable TX bandpass filter' }).press('Enter');
  await expect(row.getByRole('button', { name: 'Disable TX bandpass filter' })).toBeEnabled();
  await expect(lowpass).toHaveValue('5000');
  expect(edits).toHaveLength(0);
  await page.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(page.getByText(/Active revision.*audio-2/)).toBeVisible();
  expect(processing()).toEqual({ bandpass: { enabled: true, lowpass_hz: 5000 } });
});


test('RX keeps existing gain when a processing profile is first added', async ({ page }) => {
  const profile = profiles.find(([key]) => key === 'rx-audio');
  const baseline = { input_gain_db: -2, output_gain_db: 3 };
  const { processing } = await installProcessing(page, profile, undefined, baseline);
  await page.goto('/?view=configuration&port=' + port);
  await openConfigurationTask(page, 'Radio & Audio', 'RX audio');
  const chain = page.getByRole('table', { name: 'Audio processing chain' });
  await expect(chain.getByRole('rowheader', { name: /gain|Peak limiter/ })).toHaveText([
    'Receive input gain (dB)', 'Peak limiter', 'Receive output gain (dB)',
  ]);
  await chain.getByRole('button', { name: 'Enable AGC', exact: true }).press('Enter');
  await expect(chain.getByRole('rowheader', { name: /gain|Peak limiter/ })).toHaveText([
    'Input gain (dB)', 'Peak limiter', 'Output gain (dB)',
  ]);
  await page.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(page.getByText(/Active revision.*audio-2/)).toBeVisible();
  expect(processing()).toEqual({ ...baseline, agc: { enabled: true } });
});

test('RX copies applicable site gains into the new processing profile without inventing a missing gain', async ({ page }) => {
  const profile = profiles.find(([key]) => key === 'rx-audio');
  const siteDefault = { input_gain_db: -2 };
  const { processing } = await installProcessing(page, profile, undefined, {}, siteDefault);
  await page.goto('/?view=configuration&port=' + port);
  await openConfigurationTask(page, 'Radio & Audio', 'RX audio');
  const chain = page.getByRole('table', { name: 'Audio processing chain' });
  await expect(chain.getByRole('spinbutton', { name: 'Receive input gain (dB)', exact: true })).toHaveValue('-2');
  await chain.getByRole('button', { name: 'Enable AGC', exact: true }).press('Enter');
  await page.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(page.getByText(/Active revision.*audio-2/)).toBeVisible();
  expect(processing()).toEqual({ ...siteDefault, agc: { enabled: true } });
});

test('TX pre-emphasis corner steps within its range and saves valid fractional hertz', async ({ page }) => {
  const profile = profiles.find(([key]) => key === 'tx-audio');
  const { edits } = await installProcessing(page, profile, undefined, {
    preemphasis: { enabled: true, corner_hz: 1 },
  });
  await page.goto('/?view=configuration&port=' + port);
  await openConfigurationTask(page, 'Radio & Audio', 'TX audio');
  const chain = page.getByRole('table', { name: 'Audio processing chain' });
  const row = chain.getByRole('row').filter({ has: page.getByRole('rowheader', { name: 'Pre-emphasis', exact: true }) });
  const corner = row.getByRole('spinbutton', { name: /Corner \(Hz\)/ });
  const save = page.getByRole('button', { name: 'Save', exact: true });
  await expect(corner).toHaveValue('1');
  await corner.press('ArrowDown');
  await expect(corner).toHaveValue('1');
  expect(await corner.evaluate(input => input.validity.valid)).toBe(true);
  await corner.fill('500');
  await corner.press('ArrowUp');
  await expect(corner).toHaveValue('500');
  for (const invalid of ['0', '501']) {
    await corner.fill(invalid);
    await save.press('Enter');
    const error = page.getByRole('alert').getByRole('button', { name: /Corner/ });
    await expect(error).toBeVisible();
    await error.press('Enter');
    await expect(corner).toBeFocused();
    expect(await corner.evaluate(input => input.validity.valid)).toBe(false);
    expect(edits).toHaveLength(0);
  }

  await corner.fill('0.5');
  await corner.press('ArrowDown');
  await expect(corner).toHaveValue('0.5');
  await save.press('Enter');
  await expect.poll(() => edits.length).toBe(1);
  expect(edits[0]).toEqual([{ op: 'replace', path: '/configuration/preemphasis/corner_hz', value: 0.5 }]);
});

test('the output gain slider clears an invalid typed level before saving', async ({ page }) => {
  const profile = profiles.find(([key]) => key === 'tx-audio');
  const transmitProcessing = structuredClone($defs.transmitProcessing);
  const gainSchema = transmitProcessing.properties.output_gain_db;
  const { minimum, maximum } = gainSchema;
  gainSchema.exclusiveMaximum = maximum;
  const { edits } = await installProcessing(page, profile, undefined, { processing: { output_gain_db: -2 } },
    {}, { ...$defs, transmitProcessing });
  await page.goto('/?view=configuration&port=' + port);
  await openConfigurationTask(page, 'Radio & Audio', 'TX audio');
  const chain = page.getByRole('table', { name: 'Audio processing chain' });
  const row = chain.getByRole('row').filter({ has: page.getByRole('rowheader', { name: 'Output gain (dB)', exact: true }) });
  const gain = row.getByRole('spinbutton', { name: 'Output gain (dB)', exact: true });
  const slider = row.getByRole('slider');
  const save = page.getByRole('button', { name: 'Save', exact: true });
  await expect(gain).toHaveValue('-2');
  await gain.fill('-5');
  await gain.fill(String(maximum + 1));
  await save.press('Enter');
  await expect(gain).toHaveAccessibleDescription('Enter a number within the allowed range.');
  expect(edits).toHaveLength(0);

  await slider.press('End');
  await expect(gain).toHaveValue(String(maximum));
  await expect(gain).toHaveAttribute('aria-invalid', 'true');
  await save.press('Enter');
  await expect(gain).toHaveAccessibleDescription('Enter a number within the allowed range.');
  expect(edits).toHaveLength(0);

  await slider.press('Home');
  await expect(gain).toHaveValue(String(minimum));
  await expect(gain).not.toHaveAttribute('aria-invalid', 'true');
  await save.press('Enter');
  await expect.poll(() => edits).toEqual([[
    { op: 'replace', path: '/configuration/processing/output_gain_db', value: minimum },
  ]]);
});
