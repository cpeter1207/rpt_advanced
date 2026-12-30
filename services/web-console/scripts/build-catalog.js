import { mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { FluentResource } from "@fluent/bundle";
import { compileMapping } from "./compile-mapping.js";

const mapping = readFileSync(new URL("../contracts/controller-react-fluent-mapping.tsv", import.meta.url), "utf8");
const schema = JSON.parse(readFileSync(new URL("../contracts/repeater-management.schema.json", import.meta.url), "utf8"));
const compiled = compileMapping(mapping, schema);
const ids = new Set(new FluentResource(compiled.catalog).body.map(({ id }) => id));
if (compiled.entries.some((entry) => !ids.has(entry[4]))) throw new Error("A compiled Fluent label is invalid");

const source = new URL("../src/", import.meta.url);
const locations = [source, ...readdirSync(source, { withFileTypes: true })
  .filter((entry) => entry.isDirectory()).map((entry) => new URL(entry.name + "/", source))];
const translated = new Map([["en-US.ftl", ids]]);
for (const location of locations) {
  for (const name of readdirSync(location).filter((name) => name.endsWith(".ftl"))) {
    const seen = translated.get(name) ?? new Set();
    translated.set(name, seen);
    const text = readFileSync(new URL(name, location), "utf8");
    const expected = [...text.matchAll(/^(-?[a-zA-Z][a-zA-Z0-9_-]*)\s*=/gm)].map((match) => match[1]);
    const resource = new FluentResource(text);
    if (expected.length !== resource.body.length) throw new Error("Invalid Fluent message in " + name);
    for (const { id } of resource.body) {
      if (seen.has(id)) throw new Error("Duplicate Fluent message: " + id);
      seen.add(id);
    }
  }
}
if (!process.argv.includes("--check")) {
  const dir = new URL("../src/generated/", import.meta.url);
  mkdirSync(dir, { recursive: true });
  writeFileSync(new URL("mapping.js", dir), "export default " + JSON.stringify(compiled) + ";\n" +
    "export const ctcssTonePresets = " + JSON.stringify(schema.$defs.ctcssTone.enum) + ";\n");
}
console.log(compiled.entries.length + " approved Fluent mappings checked");
