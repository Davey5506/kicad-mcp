// node --test packaging/downloads/worker.test.mjs
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

import worker from "./worker.mjs";

const source = readFileSync(new URL("worker.mjs", import.meta.url), "utf8");
const REPOSITORY_ID = /REPOSITORY_ID = "(\d+)"/.exec(source)[1];

const rsa = { name: "RSASSA-PKCS1-v1_5", hash: "SHA-256" };
const pair = () =>
  crypto.subtle.generateKey({ ...rsa, modulusLength: 2048, publicExponent: new Uint8Array([1, 0, 1]) }, true, ["sign", "verify"]);
const github = await pair();
const jwk = { ...(await crypto.subtle.exportKey("jwk", github.publicKey)), kid: "1" };
globalThis.fetch = async () => Response.json({ keys: [jwk] });

const encode = (data) => Buffer.from(data).toString("base64url");
async function token(changes = {}, signer = github) {
  const claims = {
    iss: "https://token.actions.githubusercontent.com",
    aud: "kicad-mcp-downloads",
    exp: Date.now() / 1000 + 300,
    nbf: Date.now() / 1000 - 5,
    repository_id: REPOSITORY_ID,
    event_name: "push",
    ref: "refs/heads/main",
    ...changes,
  };
  const signed = `${encode('{"kid":"1","alg":"RS256"}')}.${encode(JSON.stringify(claims))}`;
  return `${signed}.${encode(await crypto.subtle.sign(rsa, signer.privateKey, Buffer.from(signed)))}`;
}

function setUp() {
  const files = new Map();
  const FILES = {
    put: async (name, body) => void files.set(name, await new Response(body).text()),
    get: async (name, type) => (files.has(name) ? (type === "json" ? JSON.parse(files.get(name)) : files.get(name)) : null),
    list: async ({ prefix }) => ({ keys: [...files.keys()].filter((k) => k.startsWith(prefix)).map((name) => ({ name })) }),
    delete: async (name) => void files.delete(name),
  };
  const call = (method, path, auth, body) =>
    worker.fetch(
      new Request(`https://example.com/${path}`, { method, body, headers: auth ? { authorization: `Bearer ${auth}` } : {} }),
      { FILES, LINK_KEY: "secret" },
    );
  const release = async (version) => {
    const auth = await token();
    const plugin = { name: "KiCad MCP", author: { name: "me" }, versions: [{ version }] };
    await call("PUT", `upload/kicad-mcp-plugin-${version}.zip`, auth, `zip ${version}`);
    return call("PUT", `upload/release-${version}.json`, auth, JSON.stringify({ timestamp: 5, package: plugin }));
  };
  return { files, call, release };
}

test("KiCad can follow the link to the uploaded zip", async () => {
  const { call, release } = setUp();
  assert.equal((await release("0.1.57")).status, 200);
  const path = (url) => new URL(url).pathname.slice(1);
  const repository = await (await call("GET", "secret/repository.json")).json();
  assert.equal(repository.packages.update_timestamp, 5);
  const { packages } = await (await call("GET", path(repository.packages.url))).json();
  const zip = await call("GET", path(packages[0].versions[0].download_url));
  assert.equal(await zip.text(), "zip 0.1.57");
});

test("nothing is served without the secret", async () => {
  const { call, release } = setUp();
  await release("0.1.57");
  for (const path of ["", "repository.json", "wrong/repository.json", "upload/repository.json", "undefined/repository.json"]) {
    assert.equal((await call("GET", path)).status, 404, path);
  }
});

test("only a release run of this repository can upload", async () => {
  const { files, call } = setUp();
  const refused = [
    undefined,
    "junk",
    await token({}, await pair()),
    await token({ repository_id: "1" }),
    await token({ aud: "other" }),
    await token({ exp: 1 }),
    await token({ exp: undefined }),
    await token({ event_name: "pull_request" }),
    await token({ ref: "refs/heads/other" }),
  ];
  for (const auth of refused) {
    assert.equal((await call("PUT", "upload/kicad-mcp-plugin-9.9.9.zip", auth, "x")).status, 403);
  }
  assert.equal(files.size, 0);
});

test("the highest version is offered, whichever run finishes last", async () => {
  const { call, release } = setUp();
  for (const version of ["0.1.9", "0.1.10", "0.1.8"]) await release(version);
  const repository = await (await call("GET", "secret/repository.json")).json();
  assert.equal(repository.packages.url, "https://example.com/secret/packages-0.1.10.json");
});

test("old versions are deleted", async () => {
  const { files, release } = setUp();
  for (let run = 1; run <= 32; run++) await release(`0.1.${run}`);
  assert.equal(files.size, 60);
  for (const run of [1, 2]) assert.ok(!files.has(`kicad-mcp-plugin-0.1.${run}.zip`));
});
