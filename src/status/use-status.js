import { useEffect, useReducer, useRef, useState } from 'react';
import { loadSnapshot, selectStatusUrl, statusSelection, statusStream } from './wire.js';

const empty = { cut: null, phase: 'unavailable', lastEvent: null };

/** Replace the entire feed when the account, visible view, or selected scope changes. */
export function useStatus({
  snapshotHref, streamHref, portId, portIds, view, accountKey, onUnauthorized,
}) {
  const selectionKey = JSON.stringify(statusSelection({ portId, portIds, view }));
  const key = JSON.stringify([accountKey, view, selectionKey, snapshotHref, streamHref]);
  const [generation, restart] = useReducer((value) => value + 1, 0);
  const [state, setState] = useState(empty);
  const unauthorized = useRef(onUnauthorized);
  unauthorized.current = onUnauthorized;

  useEffect(() => {
    if (selectionKey === 'null' || !snapshotHref) return;
    const selection = JSON.parse(selectionKey);
    const base = window.location.href;
    const controller = new AbortController();
    let timer;
    let socket;

    function update(next) {
      if (!controller.signal.aborted) {
        setState((current) => ({
          ...(current.key === key ? current : empty), ...next, key,
        }));
      }
    }

    function closeSocket() {
      if (!socket) return;
      socket.onmessage = socket.onclose = socket.onerror = null;
      socket.close();
      socket = null;
    }

    function endSession() {
      update({ phase: 'unauthorized', cut: null, lastEvent: null });
      unauthorized.current?.();
    }

    function retry() {
      update({ phase: 'stale', lastEvent: null });
      timer = setTimeout(connect, 1_500);
    }

    function subscribe(href, source) {
      const url = selectStatusUrl(href, source, selection, true);
      url.protocol = url.protocol === 'https:' ? 'wss:' : 'ws:';
      const connection = new WebSocket(url, 'rptadv.status.v1');
      socket = connection;
      const consume = statusStream(selection);
      const lost = (event) => {
        if (socket !== connection || controller.signal.aborted) return;
        closeSocket();
        if (event?.code === 1008 && event.reason === 'authorization_expired') endSession();
        else retry();
      };
      connection.onclose = lost;
      // A socket failure also triggers close, which carries any server reason.
      connection.onmessage = ({ data }) => {
        if (socket !== connection || controller.signal.aborted) return;
        let next;
        try {
          next = consume(JSON.parse(data));
        } catch {
          lost();
          return;
        }
        if (!next) return;
        const { cut, event } = next;
        const removed = portId && event?.kind === 'port.removed' && event.scope.port_id === portId
          && !cut.status.ports?.[portId];
        update({ cut, phase: removed ? 'removed' : 'live', ...(event ? { lastEvent: event } : {}) });
        if (removed) closeSocket();
      };
    }

    async function connect() {
      try {
        const source = selectStatusUrl(snapshotHref, base, selection);
        const cut = await loadSnapshot(source, selection, { signal: controller.signal });
        if (controller.signal.aborted) return;
        update({ phase: 'snapshot', cut, lastEvent: null });
        const target = streamHref === false ? null : streamHref ?? cut._links?.['rpt:status-stream']?.href;
        if (target) subscribe(target, source);
      } catch (error) {
        if (controller.signal.aborted) return;
        if (error.status === 401) endSession();
        else if (error.status === 403) update({ phase: 'denied', cut: null, lastEvent: null });
        else if (error.status === 404 && portId) update({ phase: 'removed' });
        else retry();
      }
    }

    update({ phase: 'loading', lastEvent: null });
    connect();
    return () => {
      controller.abort();
      clearTimeout(timer);
      closeSocket();
    };
  }, [generation, key, selectionKey, snapshotHref, streamHref, portId]);

  const enabled = selectionKey !== 'null' && snapshotHref;
  const scoped = state.key === key && enabled ? state : { ...empty, phase: enabled ? 'loading' : 'unavailable' };
  function refresh() {
    if (!enabled) return;
    setState((current) => ({ ...current, phase: 'loading' }));
    restart();
  }
  return { ...scoped, refresh };
}
