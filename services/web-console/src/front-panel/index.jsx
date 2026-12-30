import { useId } from "react";
import { useClock } from "../status/display.jsx";
import { meterQuality, meterReading, physicalAudioReading, readingAge } from "../status/levels.js";
import "./panel.css";

const receiveMeters = [
  { label: "local-receive-output", chain: "local_rx", stage: "station_input" },
  { label: "link-output", chain: "local_tx", stage: "link_mix_input" },
];
const transmitMeters = [
  { label: "voice-telemetry-output", chain: "local_tx", stage: "programme" },
];

const impairment = new Set(["stale", "fault", "warming"]);

function indicator(value, quality, stale) {
  if (stale) return "stale";
  if (impairment.has(quality)) return quality;
  if (value === true) return "on";
  if (value === false) return "off";
  return "unavailable";
}

function receiveIndicators(port, stale) {
  const native = port?.radio?.receiver_signaling;
  const source = port?.radio_signals?.source;
  const ctcss = native?.ctcss_decode_index;
  // A valid receiver record reports null for an idle tone decoder. Zero is a tone index.
  const tonePresent = Number.isInteger(ctcss) ? ctcss >= 0 : ctcss === null ? false : undefined;
  const vad = indicator(source?.vad?.speech, source?.quality, stale);
  return [
    ["cos", indicator(native?.carrier_detected, source?.quality, stale)],
    ["ctcss", indicator(tonePresent, source?.quality, stale)],
    ["dcs", indicator(native?.dcs_valid, source?.quality, stale)],
    ["vad", source?.vad?.mode === "disabled" && !stale && !impairment.has(source?.quality) ? "disabled" : vad],
  ];
}

function transmitIndicators(port, stale) {
  const radio = port?.radio;
  const {
    physical_ptt: observed = radio?.physical_ptt,
    serviced_ptt: serviced = radio?.feedback?.serviced_ptt,
    rendered_ptt: rendered = radio?.feedback?.rendered_ptt,
    quality: feedbackQuality = radio?.feedback?.quality,
  } = port?.radio_signals?.physical_transmit ?? {};
  const {
    transmit_key_requested: requested = radio?.transmit_key_requested,
    ctcss_requested: toneRequested,
    ctcss_encoded: encoded,
    quality: requestQuality = radio?.quality,
  } = port?.radio_signals?.transmit ?? {};

  // Explicit null expires the compact sample even if the stream retains its last edge.
  const softwareFeedback = radio?.feedback === null ? undefined : serviced ?? rendered;
  const ptt = indicator(observed ?? softwareFeedback, feedbackQuality, stale);
  // Older controllers report the encoder's policy bit even while their PTT request is idle.
  const tone = encoded ?? (toneRequested === true ? requested : toneRequested);
  return [
    ["ptt", ptt === "unavailable" ? indicator(requested, requestQuality, stale) : ptt],
    ["ctcss", indicator(tone, requestQuality, stale)],
  ];
}

const tuningRows = new Map([
  ["rx-audio", { meters: [
    { label: "input", chain: "local_rx", stage: "device_input", physical: "rx_input" },
    { label: "output", chain: "local_rx", stage: "provider_output", physical: "rx_output" },
  ] }],
  ["tx-audio", { meters: [
    { label: "input", chain: "local_tx", stage: "programme", physical: "tx_program" },
    { label: "output", chain: "local_tx", stage: "device_output", physical: "tx_output" },
  ] }],
  ["peer-audio", { meters: [{ label: "link", chain: "local_tx", stage: "link_mix_input" }] }],
  ["rx-signaling", { indicators: receiveIndicators }],
  ["tx-signaling", { indicators: transmitIndicators }],
]);

function Lamp({ state, t }) {
  return <span className="front-panel-lamp-reading">
    <span className="front-panel-lamp" data-state={state} aria-hidden="true" />
    <span>{t("front-panel-" + state)}</span>
  </span>;
}

function tableCaption(t, group, type, name) {
  const table = t("front-panel-" + group + "-" + type);
  return name ? t("front-panel-port-table", { name, table }) : table;
}

function IndicatorTable({ group, entries, t, name }) {
  return <table className="front-panel-table front-panel-indicators">
    <caption className="status-table-caption">{tableCaption(t, group, "indicators", name)}</caption>
    <thead><tr>
      <th scope="col">{t("front-panel-indicator")}</th>
      <th scope="col">{t("front-panel-state")}</th>
    </tr></thead>
    <tbody>{entries.map(([label, state]) => <tr key={label}>
      <th scope="row">{t("front-panel-" + label)}</th>
      <td><Lamp state={state} t={t} /></td>
    </tr>)}</tbody>
  </table>;
}

function Level({ value, quality, number, t, lastBlock }) {
  const fresh = quality === "valid" || quality === "silence";
  const numeric = fresh && Number.isFinite(value);
  const label = numeric ? t("front-panel-level", { value: number.format(value) })
    : t("front-panel-" + (quality === "silence" ? "silence" : impairment.has(quality) ? quality : "unavailable"));
  return <>
    <meter aria-hidden="true" min={-60} max={0} value={numeric ? Math.max(-60, Math.min(0, value)) : -60} />
    <span>{lastBlock && fresh ? t("front-panel-last-block", { level: label }) : label}</span>
  </>;
}

function clippingState(peak, quality) {
  if (impairment.has(quality)) return quality;
  if (quality !== "valid" && quality !== "silence") return "unavailable";
  if (Number.isFinite(peak)) return peak >= 0 ? "clipping" : "clear";
  return quality === "silence" ? "clear" : "unavailable";
}

function MeterTable({ group, definition, cut, port, now, stale, number, t, name }) {
  return <table className="front-panel-table front-panel-meters">
    <caption className="status-table-caption">{tableCaption(t, group, "meters", name)}</caption>
    <thead><tr>
      <th scope="col">{t("front-panel-meter")}</th>
      <th scope="col">{t("front-panel-rms")}</th>
      <th scope="col">{t("front-panel-peak")}</th>
      <th scope="col">{t("front-panel-clipping")}</th>
    </tr></thead>
    <tbody>{definition.map(({ label, chain, stage, physical }) => {
      const reading = meterReading(port, chain, stage);
      const quality = meterQuality(reading, readingAge(cut, reading, now), stale);
      const peak = reading?.peak_hold_dbfs;
      const heldPeak = (quality === "valid" || quality === "silence") && Number.isFinite(peak);
      const raw = physical && !heldPeak && physicalAudioReading(port, cut, physical, now, stale);
      const latest = raw && (!reading || raw.quality === "valid" || raw.quality === "silence");
      // The held peak bounds this indicator to the producer's hold interval.
      const values = latest ? raw : { rms: reading?.rms_dbfs, peak, quality, clip: clippingState(peak, quality) };
      return <tr key={label}>
        <th scope="row">{t("front-panel-" + label)}</th>
        <td><Level value={values.rms} quality={values.quality} number={number} t={t} /></td>
        <td><Level value={values.peak} quality={values.quality} number={number} t={t} lastBlock={latest} /></td>
        <td><Lamp state={values.clip} t={t} /></td>
      </tr>;
    })}</tbody>
  </table>;
}

/** The compact, always-current observations above the shared port controls. */
export function FrontPanel({ status, portId, locale, t }) {
  const now = useClock(250);
  return <PortFrontPanel cut={status.latestCut} portId={portId} now={now} locale={locale} t={t}
    stale={status.phase === "stale" || status.phase === "loading"} />;
}

export function PortFrontPanel({ cut, portId, now, stale, locale, t, name }) {
  const title = useId();
  const port = cut?.status?.ports?.[portId];
  const number = new Intl.NumberFormat(locale, { maximumFractionDigits: 1 });
  const outdated = Boolean(port) && stale;
  const props = { cut, port, now, stale: outdated, number, t, name };
  return <section className="front-panel" aria-labelledby={title}>
    <h2 id={title}>{name ? t("front-panel-port-title", { name }) : t("front-panel-title")}</h2>
    <div className="front-panel-sections">
      <section>
        <h3>{t("front-panel-receive")}</h3>
        <MeterTable group="receive" definition={receiveMeters} {...props} />
        <IndicatorTable group="receive" entries={receiveIndicators(port, outdated)} t={t} name={name} />
      </section>
      <section>
        <h3>{t("front-panel-transmit")}</h3>
        <MeterTable group="transmit" definition={transmitMeters} {...props} />
        <IndicatorTable group="transmit" entries={transmitIndicators(port, outdated)} t={t} name={name} />
      </section>
    </div>
  </section>;
}

/** Live readings relevant to the open port settings task, using the shared subscription. */
export function PortTuningReadout({ status, portId, task, locale, t }) {
  const title = useId();
  const now = useClock(250);
  const rows = tuningRows.get(task);
  if (!rows) return null;
  const cut = status?.latestCut;
  const port = cut?.status?.ports?.[portId];
  const stale = Boolean(port) && (status.phase === "stale" || status.phase === "loading");
  const number = new Intl.NumberFormat(locale, { maximumFractionDigits: 1 });
  return <section className="front-panel" aria-labelledby={title}>
    <h3 id={title}>{t(rows.meters ? "front-panel-tuning-meters" : "front-panel-tuning-indicators")}</h3>
    {rows.meters
      ? <MeterTable group="tuning" definition={rows.meters} {...{ cut, port, now, stale, number, t }} />
      : <IndicatorTable group="tuning" entries={rows.indicators(port, stale)} t={t} />}
  </section>;
}
