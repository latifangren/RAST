// Browser tests: bundle each `tests/browser/*.browser.ts` with esbuild, open it
// from a local file in headless Chrome or Chromium (no server, no network) and
// read the result the page writes into `<pre id="rast-test-result">`.
//
// A browser is looked up in RAST_CHROME, then the usual install paths. With
// none found the run says so and passes, unless RAST_BROWSER_TESTS=1 asks
// for the browser tests to be required.
import { build } from "esbuild";
import { existsSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const browser = [
  process.env.RAST_CHROME,
  "/usr/bin/google-chrome",
  "/usr/bin/chromium",
  "/usr/bin/chromium-browser",
  "/snap/bin/chromium",
].find((path) => path && existsSync(path));
if (!browser) {
  const required = process.env.RAST_BROWSER_TESTS === "1";
  console[required ? "error" : "log"]("browser tests: Chrome/Chromium was looked for and is absent here; set RAST_CHROME to run them");
  process.exit(required ? 1 : 0);
}

const tests = readdirSync(here).filter((name) => name.endsWith(".browser.ts"));
const out = mkdtempSync(join(tmpdir(), "rast-browser-tests-"));
let failed = 0;
try {
  for (const name of tests) {
    const script = join(out, name.replace(/\.ts$/, ".js"));
    await build({ entryPoints: [join(here, name)], bundle: true, format: "iife", target: "es2022", outfile: script, logLevel: "warning" });
    const page = join(out, name.replace(/\.ts$/, ".html"));
    writeFileSync(page, `<!doctype html><meta charset="utf-8"><title>${name}</title><body><script src="${pathToFileURL(script).href}"></script></body>`);
    const args = [
      "--headless=new",
      "--disable-gpu",
      "--no-first-run",
      "--no-default-browser-check",
      "--allow-file-access-from-files",
      `--user-data-dir=${join(out, "profile")}`,
      "--virtual-time-budget=10000",
      "--dump-dom",
      pathToFileURL(page).href,
    ];
    if (process.getuid?.() === 0) args.unshift("--no-sandbox");
    const run = spawnSync(browser, args, { encoding: "utf8", timeout: 60_000 });
    const match = /<pre id="rast-test-result">([\s\S]*?)<\/pre>/.exec(run.stdout ?? "");
    if (!match) {
      failed++;
      console.error(`not ok - ${name}: no result (exit ${run.status})\n${(run.stderr ?? "").slice(-2000)}`);
      continue;
    }
    const text = match[1].replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&quot;/g, '"').replace(/&amp;/g, "&");
    const results = JSON.parse(text);
    for (const result of results) {
      if (result.ok) console.log(`ok - ${name}: ${result.name}`);
      else {
        failed++;
        console.error(`not ok - ${name}: ${result.name}${result.detail ? `\n  ${result.detail}` : ""}`);
      }
    }
  }
} finally {
  rmSync(out, { recursive: true, force: true });
}
console.log(failed ? `browser tests: ${failed} failed` : "browser tests: all passed");
process.exitCode = failed ? 1 : 0;
