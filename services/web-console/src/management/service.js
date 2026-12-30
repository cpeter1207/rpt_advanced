import { useEffect, useState } from 'react';
import { observeNavigationRead } from '../navigation.js';

// Keep unavailable providers independent. A failed package scan must not
// prevent a controller restart or a review of a previous receipt.
export function useDocument({ api, entry, onDenied }, relation, revision, page) {
  const [url] = api.links(entry, 'rpt:' + relation);
  const [read, setRead] = useState({});
  useEffect(() => {
    const request = new AbortController();
    const { signal } = request;
    setRead({});
    void observeNavigationRead(api.get(page || url, { signal }), signal,
      document => setRead({ document }), error => {
        if (error.status === 403) onDenied();
        else setRead({ error });
      });
    return () => request.abort();
  }, [api, url, page, revision, onDenied]);
  return read;
}

export function message(error) {
  switch (error.status) {
    case 409: return 'management-busy';
    case 410: return 'management-expired';
    case 412: return 'management-stale';
    case 422: return 'management-invalid';
    default: return 'management-read-failed';
  }
}

export function dateTime(seconds, locale) {
  return new Date(seconds * 1000).toLocaleString(locale);
}
