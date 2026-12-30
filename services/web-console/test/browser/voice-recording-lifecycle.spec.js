import { expect, test } from './runner.js';
import { installFixture, openNavigationPage } from './fixture.js';

const api = '/api/v1/';
const site = api + 'configuration/site/';
const announcements = site + 'telemetry/announcements/';
const recorded = '/voice-messaging/announcements/';
const schema = api + 'schemas/recorded-announcement/';
const link = href => ({ href });

async function announcementFixture(page) {
  const saves = [];
  await installFixture(page, { resources: {
    [api]: { _links: {
      'rpt:site': link(site), 'rpt:recorded-announcements': link(api.slice(0, -1) + recorded),
      describedby: link('openapi.json'),
    } },
    [site]: { configuration: { name: 'Fixture station' }, _links: { 'rpt:announcements': link(announcements) } },
    [announcements]: { configuration: { members: [] }, _links: { item: [] } },
    [api + 'openapi.json']: { servers: [{ url: api }], paths: {
      [announcements.slice(api.length - 1)]: { get: {} },
      [recorded]: { post: { requestBody: { content: { 'application/hal+json': { schema: { $ref: schema } } } } } },
    } },
    [schema]: { type: 'object', properties: { pcm_s16le_48000: { type: 'string' } } },
  } });
  await page.route('**' + api.slice(0, -1) + recorded, route => {
    saves.push(route.request().postDataJSON());
    return route.fulfill({ status: 400 });
  });
  await page.addInitScript(() => {
    const probe = window.recordingProbe = { requests: 0 };
    Object.defineProperty(navigator.mediaDevices, 'getUserMedia', { value: () => {
      probe.requests++;
      return new Promise((resolve, reject) => {
        probe.grant = () => {
          const context = probe.context = new AudioContext();
          const stream = context.createMediaStreamDestination().stream;
          probe.track = stream.getAudioTracks()[0];
          probe.grantedState = probe.track.readyState;
          resolve(stream);
        };
        probe.empty = () => resolve(new MediaStream());
        probe.deny = () => reject(new DOMException('Microphone unavailable', 'NotAllowedError'));
      });
    } });
  });
  await page.goto('/');
  const panel = await openNavigationPage(page, 'Station', 'Periodic Announcements');
  const add = panel.getByRole('button', { name: 'Add announcement', exact: true });
  await add.press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Add announcement', exact: true });
  return { add, dialog, saves, record: dialog.getByRole('button', { name: 'Record', exact: true }) };
}

test('leaving the announcement editor before capture preparation finishes avoids prompting for the microphone', async ({ page }) => {
  const { record, dialog, saves } = await announcementFixture(page);
  const requested = Promise.withResolvers();
  const release = Promise.withResolvers();
  await page.route('**' + schema, async route => {
    requested.resolve();
    await release.promise;
    return route.fallback();
  });
  try {
    await record.press('Enter');
    await requested.promise;
    await expect(record).toBeDisabled();
    await page.goBack();
    await expect(dialog).toHaveCount(0);
    const completed = page.waitForResponse(response => new URL(response.url()).pathname === schema);
    release.resolve();
    await (await completed).finished();
  } finally {
    release.resolve();
  }
  await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  expect(await page.evaluate(() => window.recordingProbe.requests)).toBe(0);
  expect(saves).toHaveLength(0);
});

for (const decision of ['grant', 'deny']) {
  test(`a microphone decision arriving after leaving the announcement editor is ignored (${decision})`, async ({ page }) => {
    const { record, dialog, saves } = await announcementFixture(page);
    await record.press('Enter');
    await expect.poll(() => page.evaluate(() => window.recordingProbe.requests)).toBe(1);
    await page.goBack();
    await expect(dialog).toHaveCount(0);
    await page.evaluate(choice => window.recordingProbe[choice](), decision);
    if (decision === 'grant') {
      await expect.poll(() => page.evaluate(() => window.recordingProbe.track.readyState)).toBe('ended');
      expect(await page.evaluate(() => window.recordingProbe.grantedState)).toBe('live');
      await page.evaluate(() => window.recordingProbe.context.close());
    }
    await expect(page.getByText('The microphone could not start recording.')).toHaveCount(0);
    expect(saves).toHaveLength(0);
  });
}

test('an empty microphone stream reports a failure and leaves the recording unsent', async ({ page }) => {
  const { record, dialog, add, saves } = await announcementFixture(page);
  const save = dialog.getByRole('button', { name: 'Save', exact: true });
  await expect(save).toBeDisabled();
  await record.press('Enter');
  await expect.poll(() => page.evaluate(() => window.recordingProbe.requests)).toBe(1);
  await page.keyboard.press('Escape');
  await expect(dialog).toBeVisible();
  await page.evaluate(() => window.recordingProbe.empty());
  await expect(dialog.getByRole('alert')).toHaveText('The microphone could not start recording.');
  await expect(record).toBeEnabled();
  await expect(save).toBeDisabled();
  await page.keyboard.press('Escape');
  await expect(dialog).toHaveCount(0);
  await expect(add).toBeFocused();
  expect(saves).toHaveLength(0);
});
