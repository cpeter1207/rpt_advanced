import { useEffect, useReducer, useRef, useState } from 'react';
import { loadSnapshot, selectStatusUrl, statusSelection, statusStream } from './wire.js';

const empty = { cut: null, held: null, phase: 'unavailable', lastEvent: null };

/** Replace the entire feed when the account, visible view, or selected scope changes. */
export function useStatus({
  snapshotHref, streamHref, portId, portIds, view, accountKey, onUnauthorized,
}) {
  const selectionKey = JSON.stringify(statusSelection({ portId, portIds, view }));
  const key = JSON.stringify([accountKey, view, portId, selectionKey, snapshotHref, streamHref]);
  const [generation, restart] = useReducer((value) => value + 1, 0);
  const [state, setState] = useState(empty);
  const requestedRefresh = useRef(null);
  const unauthorized = useRef(onUnauthorized);
  unauthorized.current = onUnauthorized;

  useEffect(() => {
    const refreshing = requestedRefresh.current === key;
    requestedRefresh.current = null;
    if (selectionKey === 'null' || !snapshotHref) return;
    const selection = JSON.parse(selectionKey);
    const base = window.location.href;
    const controller = new AbortController();
    let timer;
    let socket;

    function update(next, refreshedAt) {
      if (controller.signal.aborted) return;
      setState((current) => {
        const scoped = current.key === key ? current : empty;
        const held = refreshedAt != null && scoped.held
          ? { cut: next.cut, at: refreshedAt, stale: false } : scoped.held;
        return { ...scoped, held, ...next, key };
      });
    }

    function closeSocket() {
      if (!socket) return;
      socket.onmessage = socket.onclose = socket.onerror = null;
      socket.close();
      socket = null;
    }

    function retire(phase) {
      update({ phase, cut: null, held: null, lastEvent: null });
    }

    function endSession() {
      retire('unauthorized');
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
        if (removed) {
          retire('removed');
          closeSocket();
        } else {
          update({ cut, phase: 'live', ...(event ? { lastEvent: event } : {}) });
        }
      };
    }

    async function connect(refreshHeld = false) {
      try {
        const source = selectStatusUrl(snapshotHref, base, selection);
        const cut = await loadSnapshot(source, selection, { signal: controller.signal });
        if (controller.signal.aborted) return;
        update({ phase: 'snapshot', cut, lastEvent: null }, refreshHeld ? performance.now() : undefined);
        const target = streamHref === false ? null : streamHref ?? cut._links?.['rpt:status-stream']?.href;
        if (target) subscribe(target, source);
      } catch (error) {
        if (controller.signal.aborted) return;
        if (error.status === 401) endSession();
        else if (error.status === 403) retire('denied');
        else if (error.status === 404 && portId) retire('removed');
        else retry();
      }
    }

    update({ phase: 'loading', lastEvent: null });
    connect(refreshing);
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
    requestedRefresh.current = key;
    setState((current) => ({ ...current, phase: 'loading' }));
    restart();
  }
  function togglePause() {
    if (!scoped.cut) return;
    const held = { cut: scoped.cut, at: performance.now(), stale: scoped.phase === 'stale' };
    setState((current) => current.key === key && current.cut
      ? { ...current, held: current.held ? null : held, lastEvent: null }
      : current);
  }
  // Continue admitting the live transport while presenting a fixed cut for inspection.
  const { cut, held, lastEvent, phase } = scoped;
  return {
    cut: held?.cut ?? cut, phase, lastEvent: held ? null : lastEvent, pausedAt: held?.at,
    stale: held?.stale ?? (phase === 'stale'), refresh, togglePause,
  };
}
