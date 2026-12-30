/** Use an optional approved ingress link that supplies browser-only ICE credentials. */
export function browserIceServers(api, href) {
  if (!href) return undefined;
  return async ({ scope, signal }) => {
    const { body } = await api.get(href, { signal, variables: { port: scope } });
    const invalid = () => new Error("Invalid browser ICE configuration");
    if (!Array.isArray(body?.iceServers)) throw invalid();
    return body.iceServers.map((server) => {
      const { urls, username, credential } = server ?? {};
      const entries = Array.isArray(urls) ? urls : [urls];
      if (entries.length === 0 || entries.some((entry) =>
        typeof entry !== "string" || !/^(?:stun|stuns|turn|turns):[^\s@]+$/i.test(entry))) throw invalid();
      const needsCredentials = entries.some((entry) => /^turns?:/i.test(entry));
      if (needsCredentials) {
        if (typeof username !== "string" || !username || typeof credential !== "string" || !credential) throw invalid();
        return { urls, username, credential };
      }
      return { urls };
    });
  };
}
