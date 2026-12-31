import { useCallback, useEffect, useRef, useState } from 'react';
import { HalError } from '../hal/client.js';
import { configurationConflict } from './resource.jsx';

const readInterval = 400;
const requestTimeout = () => AbortSignal.timeout(8000);
const retired = failure => [404, 410].includes(failure.status);

export function savedPortReceipt(api, session) {
  const saved = session?.body.saved;
  if (!saved?.created) return undefined;
  const receipt = { body: saved, url: session.url };
  const [self] = api.links(receipt, 'self');
  return { ...receipt, location: saved.location ? api.resolve(saved.location, { base: session.url }) : self };
}

async function releaseSession(api, entry, url, signal) {
  for (let attempt = 0; ; attempt++) {
    try {
      const current = await api.get(url, { signal });
      if (!current.body.saved) await api.write(entry, current, 'DELETE', { etag: current.etag, signal });
      return;
    } catch (failure) {
      if (retired(failure)) return;
      if (failure.status !== 412 || attempt > 0) throw failure;
    }
  }
}

/** Serialize commands. The controller owns the lease, even when browser cleanup fails. */
export function useCommissioningSession(api, entry, collection) {
  const [session, setSession] = useState();
  const [activity, setActivity] = useState();
  const [error, setError] = useState();
  const current = useRef();
  const pending = useRef();
  const mounted = useRef(false);
  const revision = useRef(0);
  const renewed = useRef(0);
  const publish = useCallback(resource => {
    current.current = resource;
    if (mounted.current) setSession(resource);
    return resource;
  }, []);

  useEffect(() => {
    mounted.current = true;
    const leave = () => {
      const resource = current.current;
      if (resource && !resource.body.saved) void releaseSession(api, entry, resource.url, requestTimeout()).catch(() => {});
    };
    globalThis.addEventListener('pagehide', leave);
    return () => {
      mounted.current = false;
      globalThis.removeEventListener('pagehide', leave);
      leave();
    };
  }, [api, entry]);

  const run = useCallback(async (operation, background = false) => {
    const previous = pending.current;
    if (previous && (background || !previous.background)) return undefined;
    // A foreground control can queue behind a heartbeat without racing its response.
    const job = { background };
    pending.current = job;
    revision.current++;
    setActivity(background ? 'background' : 'foreground');
    job.done = (async () => {
      try {
        if (previous) await previous.done;
        if (!mounted.current) return undefined;
        setError(undefined);
        return await operation(requestTimeout());
      } catch (failure) {
        if (mounted.current && pending.current === job) setError(failure);
        return undefined;
      } finally {
        if (pending.current === job) {
          pending.current = undefined;
          if (mounted.current) setActivity(undefined);
        }
      }
    })();
    return job.done;
  }, []);

  const command = useCallback(async (body, signal) => {
    const resource = current.current;
    try {
      const result = await api.write(entry, resource, 'POST', { body, etag: resource?.etag, signal });
      if (body.action === 'save') return result;
      const adjustingTransmit = body.action === 'settings' && resource.body.observations?.ptt_requested;
      if (body.action === 'test' || body.action === 'keepalive' || adjustingTransmit) renewed.current = Date.now();
      const useReceipt = adjustingTransmit || body.action === 'program_sa818' || body.action === 'keepalive';
      const fresh = publish(useReceipt && result.etag && result.body?.observations ? result : await api.get(resource.url, { signal }));
      if (document.hidden && fresh.body.observations?.ptt_requested) {
        await api.write(entry, fresh, 'POST', { body: { action: 'stop' }, etag: fresh.etag, signal });
        return publish(await api.get(resource.url, { signal }));
      }
      return fresh;
    } catch (failure) {
      if (failure.status === 412) {
        const fresh = await api.get(resource.url, { signal });
        publish(fresh);
      } else if (resource && body.action === 'program_sa818') {
        const fresh = await api.get(resource.url, { signal }).catch(() => undefined);
        if (fresh) publish(fresh);
      }
      throw failure;
    }
  }, [api, entry, publish]);

  const url = session?.url;
  useEffect(() => {
    if (!url) return;
    const controller = new AbortController();
    let timer;
    async function read() {
      const before = revision.current;
      const resource = current.current;
      if (!controller.signal.aborted && resource?.url === url && !resource.body.saved && !pending.current) {
        try {
          const now = Date.now();
          const duration = resource.body.observations?.ptt_requested && resource.body.reference_heartbeat_seconds || resource.body.lease_seconds;
          const keepalive = duration * 1000 / 3;
          if (!document.hidden && Number.isFinite(keepalive) && keepalive > 0 && now - renewed.current >= keepalive) {
            renewed.current = now;
            await run(signal => command({ action: 'keepalive' }, signal), true);
          } else {
            const fresh = await api.get(url, { signal: controller.signal });
            if (before === revision.current && !controller.signal.aborted) publish(fresh);
          }
        } catch (failure) {
          if (!controller.signal.aborted && before === revision.current) {
            setError(currentError => currentError ?? failure);
            if (retired(failure)) publish(undefined);
          }
        }
      }
      if (!controller.signal.aborted) timer = setTimeout(read, readInterval);
    }
    timer = setTimeout(read, readInterval);
    const hide = () => {
      if (document.hidden && !pending.current && current.current?.body.observations?.ptt_requested) {
        void run(signal => command({ action: 'stop' }, signal));
      }
    };
    document.addEventListener('visibilitychange', hide);
    return () => {
      controller.abort();
      clearTimeout(timer);
      document.removeEventListener('visibilitychange', hide);
    };
  }, [url, api, command, publish, run]);

  return { session, busy: Boolean(activity), foregroundBusy: activity === 'foreground', error, run, command,
    noteSaved() {
      // The review can keep its readings while the accepted save activates.
      current.current = undefined;
    },
    async acquire(body, signal) {
      if (current.current) await releaseSession(api, entry, current.current.url, signal);
      publish(undefined);
      const opened = await api.write(entry, collection, 'POST', { body, signal }).catch(async failure => {
        throw await configurationConflict(api, entry, failure, signal);
      });
      const [self] = api.links(opened, 'self');
      const target = opened.location ?? self;
      if (!target || target === collection.url) throw new HalError('invalid_response', opened.status);
      if (!mounted.current) {
        await releaseSession(api, entry, target, requestTimeout());
        return undefined;
      }
      current.current = { ...opened, url: target };
      renewed.current = Date.now();
      return publish(await api.get(target, { signal }));
    },
    async refresh(signal) {
      if (current.current) return publish(await api.get(current.current.url, { signal }));
    },
    async release(signal) {
      if (current.current && !current.current.body.saved) await releaseSession(api, entry, current.current.url, signal);
      publish(undefined);
      return true;
    },
  };
}
