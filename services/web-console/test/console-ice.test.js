import assert from "node:assert/strict";
import { test } from "node:test";
import { browserIceServers } from "../src/ice-config.js";

test("uses the configured authenticated ingress link for per-browser ICE", async () => {
  const calls = [];
  const get = async (...args) => {
    calls.push(args);
    return { body: { iceServers: [
      { urls: "stun:discovery.example:3478" },
      { urls: ["stun:relay.example", "turns:relay.example:443"], username: "short", credential: "ephemeral", extra: "ignore" },
    ] } };
  };
  const signal = new AbortController().signal;
  const configure = browserIceServers({ get }, "/authorized/ice{?port}");
  assert.deepEqual(await configure({ scope: "port-id", signal }), [
    { urls: "stun:discovery.example:3478" },
    { urls: ["stun:relay.example", "turns:relay.example:443"], username: "short", credential: "ephemeral" },
  ]);
  assert.deepEqual(calls, [["/authorized/ice{?port}", { signal, variables: { port: "port-id" } }]]);
  assert.equal(browserIceServers({ get }, undefined), undefined);
});

test("rejects malformed ICE configuration with a value-free message", async () => {
  for (const iceServers of [{ urls: "stun:host" }, [null], [{ urls: "https://example.com" }], [{ urls: "turn:host" }]]) {
    const configure = browserIceServers({ get: async () => ({ body: { iceServers } }) }, "/ice");
    await assert.rejects(configure({ scope: "port-id" }), /^Error: Invalid browser ICE configuration$/);
  }
});
