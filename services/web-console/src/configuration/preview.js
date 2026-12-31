import { HalError, strongValidator } from '../hal/client.js';
import { setField } from './authoring.js';

const queues = new WeakMap();
const debounce = 250;
const requestDeadline = 8000;
const interfaceGainKeys = ['input_gain_db', 'output_a_gain_db', 'output_b_gain_db'];

/** Preview gain adjustments while retaining the saved audio device and routing. */
export function interfaceLevelPreview(saved, draft) {
  if (interfaceGainKeys.every(key => saved.audio?.[key] === draft.audio?.[key])) return saved;
  const audio = { ...saved.audio };
  for (const key of interfaceGainKeys) {
    if (draft.audio?.[key] === undefined) delete audio[key];
    else audio[key] = draft.audio[key];
  }
  return setField(saved, ['audio'], Object.keys(audio).length ? audio : undefined);
}

export function previewCollection(api, section) {
  const [href] = api.links(section, 'rpt:preview');
  if (!href || typeof globalThis.crypto?.randomUUID !== 'function') return;
  const collection = new URL(href);
  if (collection.pathname.endsWith('/') && !collection.search) return href;
}

function serial(api, work) {
  const next = (queues.get(api) ?? Promise.resolve()).then(work);
  queues.set(api, next.catch(() => {}));
  return next;
}

const gone = error => error?.status === 404 || error?.status === 410;

function warning(error) {
  if (gone(error)) return 'config-preview-expired';
  if (error?.status === 409) return 'config-preview-busy';
  if (error?.status === 412) return 'config-preview-stale';
  return 'config-preview-failed';
}

/** Each editor gets one private preview member and serializes its changes and retirement. */
export function createSettingsPreview({ api, entry, collection, report, canApply }) {
  let member, etag, timer;
  let uncertain = false;
  let version = 0;

  function forget() {
    etag = undefined;
    uncertain = false;
  }

  function accept(resource, restoring = false) {
    const phase = resource.body?.phase;
    if ((phase !== 'applied' && !(restoring && phase === 'restoring'))
        || !strongValidator.test(resource.etag ?? '')) {
      throw new HalError('invalid_response', resource.status);
    }
    etag = resource.etag;
    uncertain = false;
  }

  async function recoverMember(restoring) {
    if (!uncertain) return;
    try {
      accept(await api.get(member, { signal: AbortSignal.timeout(requestDeadline) }), restoring);
    } catch (error) {
      if (!gone(error)) throw error;
      forget();
    }
  }

  async function removeMember() {
    if (!etag) return;
    uncertain = true;
    await api.write(entry, member, 'DELETE', { etag, signal: AbortSignal.timeout(requestDeadline) });
  }

  async function restore() {
    try {
      await recoverMember(true);
      try {
        await removeMember();
      } catch (error) {
        if (error?.status !== 412) throw error;
        await recoverMember(true);
        await removeMember();
      }
    } catch (error) {
      if (!gone(error)) return 'config-preview-restore-failed';
    }
    forget();
    return null;
  }

  function invalidate() {
    clearTimeout(timer);
    return ++version;
  }

  function clear() {
    const current = invalidate();
    return serial(api, async () => {
      const message = await restore();
      if (current === version) report(message);
    });
  }

  function update(body) {
    if (!body) return clear();
    const current = invalidate();
    const apply = () => serial(api, async () => {
      if (current !== version) return;
      if (!canApply()) {
        const message = await restore();
        if (current === version) report(message);
        return;
      }
      try {
        member ??= new URL(globalThis.crypto.randomUUID() + '/', collection).href;
        await recoverMember();
        if (current !== version) return;
        uncertain = true;
        const result = await api.write(entry, member, 'PUT', {
          body, etag, create: !etag, signal: AbortSignal.timeout(requestDeadline),
        });
        accept(result);
        if (current !== version) return;
        const seconds = result.body.lease_seconds;
        if (!Number.isFinite(seconds) || seconds <= 0) throw new HalError('invalid_response', result.status);
        report('config-preview-active');
        timer = setTimeout(apply, Math.min(2 ** 31 - 1, seconds * 500));
      } catch (error) {
        if (gone(error)) forget();
        if (current === version) report(warning(error));
      }
    });
    timer = setTimeout(apply, debounce);
  }

  function save(write) {
    const current = invalidate();
    return serial(api, async () => {
      try {
        // The durable endpoint restores the saved runtime before accepting the configuration.
        const accepted = await write();
        forget();
        if (current === version) report(null);
        return accepted;
      } catch (error) {
        const message = await restore();
        if (current === version) report(message);
        throw error;
      }
    });
  }

  return { update, clear, save };
}
