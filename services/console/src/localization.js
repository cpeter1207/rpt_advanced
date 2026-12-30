import { FluentBundle, FluentResource } from "@fluent/bundle";

function matches(scope, profile, pointer) {
  if (scope === "*") return true;
  const [expectedProfile, path] = scope.split("#", 2);
  if (expectedProfile !== profile) return false;
  if (path === undefined) return true;
  const actual = (pointer ?? "").split("/");
  const expected = path.split("/");
  return actual.length === expected.length
    && expected.every((segment, index) => segment === "*" || segment === actual[index]);
}

/** Resolve Fluent UI copy separately from protocol values and operator-authored text. */
export function createLocalization({ locale = "en-US", catalog, localized, entries }) {
  const english = new FluentBundle("en-US");
  english.addResource(new FluentResource(catalog));
  const preferred = new FluentBundle(locale);
  if (localized) preferred.addResource(new FluentResource(localized));

  function t(id, args) {
    for (const bundle of [preferred, english]) {
      const pattern = bundle.getMessage(id)?.value;
      if (!pattern) continue;
      const errors = [];
      const result = bundle.formatPattern(pattern, args, errors);
      if (errors.length === 0) return result;
    }
    return id;
  }

  const indexed = new Map();
  for (const entry of entries) {
    const key = entry[2];
    const group = indexed.get(key) ?? [];
    group.push(entry);
    indexed.set(key, group);
  }

  function label({ profile, pointer, key, value }) {
    const candidates = [...(indexed.get(key) ?? []), ...(key === "*" ? [] : indexed.get("*") ?? [])];
    const found = value !== undefined
      ? candidates.find(([kind, scope, , option]) => kind === "option" && scope !== "*" && option === String(value) && matches(scope, profile, pointer))
        ?? candidates.find(([kind, scope, , option]) => kind === "option" && scope === "*" && option === String(value))
      : candidates.find(([kind, scope]) => kind === "override" && matches(scope, profile, pointer))
        ?? candidates.find(([kind]) => kind === "field");
    return found && t(found[4]);
  }

  return { t, label };
}
