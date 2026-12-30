import { useEffect, useState } from 'react';
import { Activation, scopeResource, useRead } from './resource.jsx';
import { ConfigurationTasks, Progress } from './tasks.jsx';
export { PortHomeAction } from './tasks.jsx';

export function Configuration({ scope, ...props }) {
  return <ScopeConfiguration key={scope} scope={scope} {...props} />;
}

function ScopeConfiguration({ api, entry, scope, site, portResources, t, label, activity, statusLocale, task, part, visible, onParts, onMetadataReadback, onPortsReadback, singlePort }) {
  const [receipt, setReceipt] = useState(null);
  const result = useRead(signal => scopeResource(api, entry, scope, signal), [api, entry, scope]);
  useEffect(() => {
    if (result.data) onMetadataReadback?.(result.data);
  }, [result.data, onMetadataReadback]);
  return <>
    {receipt && <Activation api={api} receipt={receipt} t={t} />}
    {result.data ? <ConfigurationTasks api={api} entry={entry} owner={result.data} scope={scope} site={site} portResources={portResources}
      task={task} part={part} visible={visible} onParts={onParts} t={t} label={label} activity={activity} statusLocale={statusLocale} onSaved={setReceipt}
      onMetadataReadback={onMetadataReadback} onPortsReadback={onPortsReadback} singlePort={singlePort} />
      : <Progress result={result} t={t} />}
  </>;
}
