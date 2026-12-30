import { useEffect, useReducer, useRef, useState } from 'react';
import { loadSnapshot, selectStatusUrl, statusSelection, statusStream } from './wire.js';

const empty = { cut: null, held: null, phase: 'unavailable', telemetryFault: null };

function visibleCut(cut, portIds) {
  const ports = cut?.status.ports;
  if (!ports || Object.keys(ports).every((id) => portIds.includes(id))) return cut;
  return { ...cut, status: { ...cut.status, ports: Object.fromEntries(
    Object.entries(ports).filter(([id]) => portIds.includes(id)),
  ) } };
}

/** Replace the entire feed when the account, visible view, or selected scope changes. */
export function useStatus({
  snapshotHref, streamHref, portId, portIds, allPorts, view, accountKey,
  onUnauthorized, onPortRemoved, isConfiguredPort, refreshPorts,
}) {
  const selection = statusSelection({ portId, portIds, allPorts, view });
  const selectionKey = JSON.stringify(selection);
  const key = JSON.stringify([accountKey, view, portId, snapshotHref, streamHref]);
  const [generation, restart] = useReducer((value) => value + 1, 0);
  const [state, setState] = useState(empty);
  const requestedRefresh = useRef(null);
  const recoveredSelection = useRef(null);
  const unauthorized = useRef(onUnauthorized);
  unauthorized.current = onUnauthorized;

  useEffect(() => {
    const request = requestedRefresh.current;
    let refreshPending = request?.key === key;
    requestedRefresh.current = null;
    if (recoveredSelection.current !== key) recoveredSelection.current = null;
    if (selectionKey === 'null' || !snapshotHref) return;
    const selection = JSON.parse(selectionKey);
    const retainSelected = (cut) => selection.all_ports ? cut : visibleCut(cut, selection.ports);
    const base = window.location.href;
    const controller = new AbortController();
    let timer;
    let socket;

    function update(next, refreshedAt) {
      if (controller.signal.aborted) return;
      setState((current) => {
        const scoped = current.key === key ? current : empty;
        let held = scoped.held;
        if (held) {
          const heldCut = retainSelected(held.cut);
          if (refreshedAt != null) held = { cut: next.cut, at: refreshedAt, stale: false };
          else if (heldCut !== held.cut) held = { ...held, cut: heldCut };
        }
        return {
          ...scoped, cut: retainSelected(scoped.cut), held, ...next, key,
          ...(refreshedAt != null && { refreshedAt }),
        };
      });
    }

    function closeSocket() {
      if (!socket) return;
      socket.onmessage = socket.onclose = socket.onerror = null;
      socket.close();
      socket = null;
    }

    function retire(phase) {
      update({ phase, cut: null, held: null, telemetryFault: null });
    }

    function endSession() {
      retire('unauthorized');
      unauthorized.current?.();
    }

    function retry(reconnect = connect) {
      update({ phase: 'stale', telemetryFault: null });
      clearTimeout(timer);
      timer = setTimeout(reconnect, 1_500);
    }

    function subscribe(href, source) {
      const url = selectStatusUrl(href, source, selection, true);
      url.protocol = url.protocol === 'https:' ? 'wss:' : 'ws:';
      const connection = new WebSocket(url, 'rptadv.status.v1');
      socket = connection;
      const consume = statusStream(selection);
      let latest;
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
        const eventPort = event?.subject.type === 'port' && event.subject.id === event.scope.port_id
          && (selection.all_ports || selection.ports.includes(event.subject.id)) ? event.subject.id : null;
        if (eventPort && event.kind === 'port.added' && event.operation === 'upsert'
            && !Object.hasOwn(latest.status.ports ?? {}, eventPort)) {
          // The identity upsert omits unchanged equipment and other surviving records.
          if (selection.all_ports) void refreshPorts(controller.signal).catch(() => undefined);
          update({ phase: 'loading', telemetryFault: null });
          closeSocket();
          connect();
          return;
        }
        latest = cut;
        update({ cut, phase: 'live', ...(event?.kind === 'telemetry.failed' ? { telemetryFault: event } : {}) });
        if (!eventPort || event.kind !== 'port.removed' || event.operation !== 'remove'
            || Object.hasOwn(cut.status.ports ?? {}, eventPort)) return;
        // A new runtime owner also retires the old status record for the same configured port.
        void isConfiguredPort(eventPort, controller.signal).then(configured => {
          if (controller.signal.aborted || socket !== connection
              || Object.hasOwn(latest.status.ports ?? {}, eventPort)) return;
          if (configured === undefined) {
            retry(() => {
              // A live successor can arrive while we wait to recheck an unavailable roster.
              if (socket !== connection || latest.status.ports?.[eventPort]) return;
              closeSocket();
              connect();
            });
            return;
          }
          if (configured) return;
          if (eventPort === portId) {
            retire('removed');
            closeSocket();
          } else onPortRemoved?.(eventPort);
        });
      };
    }

    function samePorts(ports) {
      return ports?.length === selection.ports.length && selection.ports.every(id => ports.includes(id));
    }

    async function connect() {
      // Only this effect's first request can complete the manual refresh.
      const refreshHeld = refreshPending;
      refreshPending = false;
      try {
        if (refreshHeld && request.readRoster) {
          // A changed roster starts a new effect. Let its snapshot finish this refresh.
          const handoff = { key };
          requestedRefresh.current = handoff;
          const ports = await refreshPorts(controller.signal).catch(() => undefined);
          if (controller.signal.aborted || (ports && !selection.all_ports && !samePorts(ports))) return;
          if (requestedRefresh.current === handoff) requestedRefresh.current = null;
        }
        const source = selectStatusUrl(snapshotHref, base, selection);
        const cut = await loadSnapshot(source, selection, { signal: controller.signal });
        if (controller.signal.aborted) return;
        recoveredSelection.current = null;
        update({ phase: 'snapshot', cut, telemetryFault: null }, refreshHeld ? performance.now() : undefined);
        const target = streamHref === false ? null : streamHref ?? cut._links?.['rpt:status-stream']?.href;
        if (target) subscribe(target, source);
      } catch (error) {
        if (controller.signal.aborted) return;
        if (error.status === 401) endSession();
        else if (error.status === 403) retire('denied');
        else if (error.status === 404 && portId) {
          const configured = await isConfiguredPort(portId, controller.signal);
          if (controller.signal.aborted) return;
          if (configured === false) retire('removed');
          else retry();
        } else if (error.status === 404 && selection.ports.length) {
          update({ phase: 'stale', telemetryFault: null });
          if (recoveredSelection.current === key) return;
          recoveredSelection.current = key;
          // A changed selection reconnects through the effect. Retry an unchanged one once.
          const ports = await refreshPorts?.(controller.signal).catch(() => undefined);
          if (!controller.signal.aborted && samePorts(ports)) await connect();
        } else retry();
      }
    }

    update({ phase: 'loading', telemetryFault: null });
    connect();
    return () => {
      controller.abort();
      clearTimeout(timer);
      closeSocket();
    };
  }, [generation, key, selectionKey, snapshotHref, streamHref, portId, onPortRemoved, isConfiguredPort, refreshPorts]);

  const enabled = selectionKey !== 'null' && snapshotHref;
  const scoped = state.key === key && enabled ? state : { ...empty, phase: enabled ? 'loading' : 'unavailable' };
  function refresh() {
    if (!enabled) return;
    requestedRefresh.current = { key, readRoster: !portId && view === 'overview' };
    recoveredSelection.current = null;
    setState((current) => ({ ...current, phase: 'loading' }));
    restart();
  }
  function togglePause() {
    if (!scoped.cut) return;
    const held = { cut: scoped.cut, at: performance.now(), stale: scoped.phase === 'stale' };
    setState((current) => current.key === key && current.cut
      ? { ...current, held: current.held ? null : held, telemetryFault: null }
      : current);
  }
  // Continue admitting the live transport while presenting a fixed cut for inspection.
  const { cut, held, telemetryFault, phase } = scoped;
  const visiblePorts = selection?.all_ports ? portIds ?? [] : selection?.ports ?? [];
  return {
    cut: visibleCut(held?.cut ?? cut, visiblePorts),
    latestCut: visibleCut(cut, visiblePorts), phase, telemetryFault, pausedAt: held?.at, refreshedAt: scoped.refreshedAt,
    stale: held?.stale ?? (phase === 'stale'), refresh, togglePause,
  };
}
