import { useCallback, useEffect, useRef, useState } from 'react';

const pollMs = 30_000;

/** Read the signed-in account's count without opening a PIN-authenticated inbox. */
export function useUnreadMessages(api, entry) {
  const [result, setResult] = useState();
  const pollNow = useRef();
  const refresh = useCallback(() => pollNow.current?.(), []);
  const href = api.links(entry, 'rpt:voice-messaging')[0];

  useEffect(() => {
    if (!href) return undefined;
    let request;
    let timer;
    const stop = () => {
      clearTimeout(timer);
      request?.abort();
    };
    function poll() {
      stop();
      if (document.visibilityState !== 'visible') return;
      request = new AbortController();
      const { signal } = request;
      void api.get(href, { signal }).then(({ body }) => {
        if (signal.aborted) return;
        const value = body?.unread_count;
        setResult({ entry, count: Number.isSafeInteger(value) && value >= 0 ? value : 0 });
      }).catch(error => {
        if (!signal.aborted && [401, 403, 404].includes(error?.status)) {
          setResult({ entry, count: 0 });
        }
      }).finally(() => {
        if (!signal.aborted) timer = setTimeout(poll, pollMs);
      });
    }
    pollNow.current = poll;
    document.addEventListener('visibilitychange', poll);
    poll();
    return () => {
      pollNow.current = undefined;
      document.removeEventListener('visibilitychange', poll);
      stop();
    };
  }, [api, entry, href]);

  return { count: result && result.entry === entry ? result.count : 0, refresh };
}
