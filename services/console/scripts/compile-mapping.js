/** Compile and validate the approved exact-key and contextual Fluent mappings. */
export function compileMapping(tsv, schema) {
  const [header, ...lines] = tsv.replace(/^\uFEFF/, "").split(/\r?\n/);
  if (header !== "kind\tprofile_pointer\tkey\tvalue\tfluent_id\ten_US\tsource\tpresentation") {
    throw new Error("Invalid Fluent mapping header");
  }

  const ids = new Set();
  const routes = new Set();
  const fields = new Set();
  const catalog = [];
  const entries = [];

  for (const line of lines.filter(Boolean)) {
    const columns = line.split("\t");
    const [kind, scope, key, value, id, english] = columns;
    if (columns.length !== 8 || !["field", "override", "option"].includes(kind)
        || !scope || !key || !english || !/^[a-zA-Z][a-zA-Z0-9_-]*$/.test(id)) {
      throw new Error("Invalid Fluent mapping row");
    }
    const route = JSON.stringify([kind, scope, key, value]);
    if (ids.has(id) || routes.has(route)) throw new Error("Duplicate Fluent mapping " + id);
    ids.add(id);
    routes.add(route);
    if (kind === "field") fields.add(key);
    catalog.push(id + " = { " + JSON.stringify(english) + " }");
    entries.push([kind, scope, key, value, id]);
  }

  const missing = new Set();
  function checkProperties(value) {
    if (!value || typeof value !== "object") return;
    for (const key of Object.keys(value.properties ?? {})) {
      if (!fields.has(key)) missing.add(key);
    }
    for (const child of Object.values(value)) checkProperties(child);
  }
  checkProperties(schema);
  if (missing.size) throw new Error("Missing Fluent mappings: " + [...missing].sort().join(", "));
  return { catalog: catalog.join("\n") + "\n", entries };
}
