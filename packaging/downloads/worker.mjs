// The Cloudflare Worker that KiCad downloads the plugin from.
//
// KiCad cannot sign in anywhere, so the address holds a secret key instead:
//   GET /<key>/repository.json   the address to add in KiCad
//   GET /<key>/packages-<version>.json   what repository.json points to
//   GET /<key>/kicad-mcp-plugin-<version>.zip
// Each person can have their own key: LINK_KEY and every variable whose name
// starts with LINK_KEY_, such as LINK_KEY_ANNA, holds one.
// The Release workflow uploads with the identity token GitHub gives each run,
// so there is no upload password to store or renew:
//   PUT /upload/kicad-mcp-plugin-<version>.zip
//   PUT /upload/release-<version>.json   written by packaging/build_release.py
//
// The files are in the KV namespace FILES. KV can return an old value for a
// minute after a write, so no key ever changes: every release has its own, and
// the newest is looked up on each request. README.md tells how to deploy this.

const ISSUER = "https://token.actions.githubusercontent.com";
const AUDIENCE = "kicad-mcp-downloads";
const REPOSITORY_ID = "1506091257"; // Davey5506/kicad-mcp; survives a rename
const ZIP = /^kicad-mcp-plugin-(\d+\.\d+\.\d+)\.zip$/;
const RELEASE = /^release-(\d+\.\d+\.\d+)\.json$/;
const PACKAGES = /^packages-(\d+\.\d+\.\d+)\.json$/;
// Versions kept. A KiCad left open still asks for the one it saw at its start.
const KEEP = 30;

const text = (body, status) => new Response(body + "\n", { status });

export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    const [folder, name, ...rest] = url.pathname.slice(1).split("/");
    if (!name || rest.length) return text("Not found", 404);
    if (request.method === "PUT" && folder === "upload") return upload(request, env, name);
    const reading = request.method === "GET" || request.method === "HEAD";
    if (!reading || !isKey(env, folder)) return text("Not found", 404);
    return download(env, name, `${url.origin}/${folder}`);
  },
};

/** Whether someone was given this key. An empty variable is nobody's key. */
function isKey(env, key) {
  const names = Object.keys(env).filter((name) => name === "LINK_KEY" || name.startsWith("LINK_KEY_"));
  return key !== "" && names.some((name) => env[name] === key);
}

async function download(env, name, base) {
  if (ZIP.test(name)) {
    const zip = await env.FILES.get(name, "stream");
    return zip ? new Response(zip, { headers: { "content-type": "application/zip" } }) : text("Not found", 404);
  }
  if (name === "repository.json") {
    const [newest] = await versions(env);
    if (!newest) return text("Not found", 404);
    const { package: plugin, timestamp } = await env.FILES.get(`release-${newest}.json`, "json");
    return Response.json({
      $schema: "https://go.kicad.org/pcm/schemas/v1#/definitions/Repository",
      name: plugin.name,
      maintainer: plugin.author,
      // KiCad reads the packages again when the timestamp changes.
      packages: { url: `${base}/packages-${newest}.json`, update_timestamp: timestamp },
    });
  }
  const version = PACKAGES.exec(name)?.[1];
  const release = version && (await env.FILES.get(`release-${version}.json`, "json"));
  if (!release) return text("Not found", 404);
  release.package.versions[0].download_url = `${base}/${zipName(version)}`;
  return Response.json({ packages: [release.package] });
}

async function upload(request, env, name) {
  const refusal = await refuse(request.headers.get("authorization"));
  if (refusal) return text(refusal, 403);

  if (!ZIP.test(name) && !RELEASE.test(name)) return text("Not found", 404);
  await env.FILES.put(name, request.body);
  if (RELEASE.test(name)) {
    for (const old of (await versions(env)).slice(KEEP)) {
      await env.FILES.delete(`release-${old}.json`);
      await env.FILES.delete(zipName(old));
    }
  }
  return text(`Stored ${name}`, 200);
}

/** The versions KiCad can be offered, newest first. */
async function versions(env) {
  const { keys } = await env.FILES.list({ prefix: "release-" });
  return keys.map((key) => RELEASE.exec(key.name)[1]).sort(compare).reverse();
}

const zipName = (version) => `kicad-mcp-plugin-${version}.zip`;

function compare(a, b) {
  const [x, y] = [a, b].map((v) => v.split(".").map(Number));
  return x[0] - y[0] || x[1] - y[1] || x[2] - y[2];
}

/** Why the upload is not from a release run of the repository, or null if it is. */
async function refuse(authorization) {
  try {
    const parts = authorization.replace(/^Bearer /, "").split(".");
    const [header, claims] = parts.slice(0, 2).map((p) => JSON.parse(new TextDecoder().decode(bytes(p))));
    const { keys } = await (await fetch(`${ISSUER}/.well-known/jwks`)).json();
    const jwk = keys.find((key) => key.kid === header.kid);
    const rsa = { name: "RSASSA-PKCS1-v1_5", hash: "SHA-256" };
    const key = await crypto.subtle.importKey("jwk", jwk, rsa, false, ["verify"]);
    const signed = new TextEncoder().encode(`${parts[0]}.${parts[1]}`);
    if (!(await crypto.subtle.verify(rsa, key, bytes(parts[2]), signed))) return "Bad signature";

    const now = Date.now() / 1000;
    if (claims.iss !== ISSUER || claims.aud !== AUDIENCE) return "Token is for something else";
    if (!(claims.exp > now) || claims.nbf > now + 60) return "Token is out of date";
    if (claims.repository_id !== REPOSITORY_ID) return "Token is from another repository";
    const released = claims.ref === "refs/heads/main" || claims.ref.startsWith("refs/tags/v");
    if (claims.event_name !== "push" || !released) return "Only pushes to main and version tags release";
    return null;
  } catch {
    return "No valid GitHub Actions token";
  }
}

const bytes = (base64url) =>
  Uint8Array.from(atob(base64url.replace(/-/g, "+").replace(/_/g, "/")), (c) => c.charCodeAt(0));
