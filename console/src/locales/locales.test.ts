import { readFileSync, readdirSync } from "node:fs";
import { expect, test } from "vitest";
import en from "./en.json";
import es from "./es.json";

function flat(o: object, prefix = ""): Record<string, string> {
  return Object.fromEntries(
    Object.entries(o).flatMap(([k, v]) =>
      typeof v === "string" ? [[prefix + k, v]] : Object.entries(flat(v, `${prefix}${k}.`)),
    ),
  );
}
const placeholders = (s: string) => (s.match(/{{\w+}}/g) ?? []).sort();

test("both languages have the same texts and placeholders", () => {
  const [a, b] = [flat(en), flat(es)];
  expect(Object.keys(b).sort()).toEqual(Object.keys(a).sort());
  for (const key in a) expect(placeholders(b[key]!), key).toEqual(placeholders(a[key]!));
});

test("every action the server records has a text", () => {
  const dir = "../crates/rustmesh-server/src/";
  const source = readdirSync(dir).map((f) => readFileSync(dir + f, "utf8")).join("\n");
  const actions = new Set(source.match(/"(admin|project|player|data|room|script|server)\.[a-z_]+"/g));
  expect(actions.size).toBeGreaterThan(10);
  const known = flat(en.actions);
  for (const a of actions) expect(known).toHaveProperty([a.slice(1, -1)]);
});
