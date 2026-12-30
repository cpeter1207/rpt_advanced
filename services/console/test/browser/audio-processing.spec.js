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

async function installProcessing(page, [profile, suffix, definition], order) {
  const authored = owner + suffix;
  const inherited = site + suffix;
  const profileUrl = mount + '/profiles/' + profile + '/';
  const schemaUrl = mount + '/schemas/' + profile + '/';
  const changes = mount + '/changes/';
  const relation = { ['rpt:' + profile]: link(suffix), 'rpt:sections': [link(suffix)] };
  const edits = [];
  const scoped = processing => definition === 'linkProcessing' ? processing : { processing };
  const siteConfiguration = scoped({ stage_order: order, agc: { enabled: false, target_lufs: -18 } });
  let local = {};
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
      return { effective: scoped({ ...a, ...b, agc: { ...a.agc, ...b.agc } }) };
    },
    [profileUrl]: () => ({ profile, _links: { describedby: link(schemaUrl) } }),
    [schemaUrl]: () => ({
      title: profile, type: 'object', $defs, required: ['configuration'],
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
    const initial = name === 'peer-audio' ? baseOrder.slice(0, 2) : baseOrder;
    const { edits, processing } = await installProcessing(page, profile, initial);
    await page.goto('/?view=configuration&port=' + port);
    await openConfigurationTask(page, family, pageName);
    const chain = page.getByRole('table', { name: 'Audio processing chain' });
    await expect(chain.getByRole('columnheader')).toHaveText(['Stage', 'Actions']);
    const row = stage => chain.getByRole('row').filter({ has: page.getByRole('rowheader', { name: stage, exact: true }) });
    const compressor = row('Compressor');
    const agc = row('AGC');
    await expect(compressor.getByRole('button', { name: /Move up/ })).toBeEnabled();
    await expect(row('Peak limiter').getByRole('button', { name: /Move/ })).toHaveCount(0);
    const configure = agc.getByRole('button', { name: /Configure/ });
    const dialog = page.getByRole('dialog', { name: /Configure.*AGC/ });
    const target = page.getByRole('spinbutton', { name: 'Target loudness (LUFS)', exact: true });
    const close = dialog.getByRole('button', { name: 'Close', exact: true });
    const save = page.getByRole('button', { name: 'Save', exact: true });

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
