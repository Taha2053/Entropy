// Post-build: pin every inline executable <script> in out/**/*.html by SHA-256
// and inject a <meta> CSP as the first child of <head>. The vercel.json header
// policy cannot know these hashes; both policies apply, so the stricter wins.
import { createHash } from "node:crypto";
import { readdir, readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";

const OUT = new URL("../out/", import.meta.url).pathname;
const INLINE = /<script(?![^>]*\bsrc=)([^>]*)>([\s\S]*?)<\/script>/g;
const DATA_TYPE = /\btype=["']?application\/(ld\+)?json/;

async function* htmlFiles(dir) {
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) yield* htmlFiles(path);
    else if (entry.name.endsWith(".html")) yield path;
  }
}

let files = 0;
for await (const file of htmlFiles(OUT)) {
  const html = await readFile(file, "utf8");
  if (html.includes('http-equiv="Content-Security-Policy"')) throw new Error(`${file}: CSP already present`);
  const hashes = new Set();
  for (const [, attrs, body] of html.matchAll(INLINE)) {
    if (DATA_TYPE.test(attrs) || body.length === 0) continue;
    hashes.add(`'sha256-${createHash("sha256").update(body, "utf8").digest("base64")}'`);
  }
  const policy = `script-src 'self' ${[...hashes].join(" ")}; object-src 'none'; base-uri 'none'`;
  const meta = `<meta http-equiv="Content-Security-Policy" content="${policy}">`;
  if (!html.includes("<head>")) throw new Error(`${file}: no <head>`);
  await writeFile(file, html.replace("<head>", `<head>${meta}`));
  files += 1;
}
console.log(`csp: pinned inline scripts in ${files} HTML files`);
