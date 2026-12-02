// Mail draft HTML in a real browser: a stored draft's HTML goes through
// sanitizeDraft before the compose editor shows it, so nothing in it runs,
// loads or reaches outside the editor (security audit: compose.ts
// editor-innerHTML draft-html-from-shared-address).
import { sanitizeDraft, sanitizeDraftHtml } from "../../src/apps/mail/sanitize";
import { check, finish } from "./harness";

declare global {
  interface Window {
    hits: string[];
  }
}
window.hits = [];

const PAYLOADS: Record<string, string> = {
  srcdocFrame: `<iframe srcdoc="<script>parent.hits.push('srcdoc')</script>"></iframe>`,
  imgOnerror: `<img src="x:" onerror="hits.push('img')">`,
  svgOnload: `<svg><animate onbegin="hits.push('svg')" attributeName="x" dur="1s"></animate><image href="x:" onerror="hits.push('svgimg')"></image></svg>`,
  detailsToggle: `<details open ontoggle="hits.push('details')">x</details>`,
  script: `<script>hits.push('script')</script>`,
  mathMxss: `<math><mtext><table><mglyph><style><img src="x:" onerror="hits.push('mxss')">`,
  noscriptMxss: `<noscript><p title="</noscript><img src=x: onerror=hits.push('noscript')>">`,
  objectData: `<object data="data:text/html,<script>parent.hits.push('object')</script>"></object>`,
  formAction: `<form><button formaction="javascript:hits.push('form')">x</button></form>`,
  styleImport: `<style>@import url(x:)</style>`,
};

function settle(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function main(): Promise<void> {
  // Control: the raw payloads do run when put into the page as they are,
  // so a quiet result below means the sanitizer stopped them.
  const raw = document.createElement("div");
  raw.contentEditable = "true";
  document.body.append(raw);
  raw.innerHTML = PAYLOADS.imgOnerror + PAYLOADS.srcdocFrame;
  await settle(500);
  check("control: raw draft HTML runs in the page", window.hits.length > 0, `hits=${JSON.stringify(window.hits)}`);
  raw.remove();
  window.hits = [];

  // The compose editor's path: a contenteditable element that takes the
  // sanitized nodes.
  const editor = document.createElement("div");
  editor.contentEditable = "true";
  document.body.append(editor);
  for (const [name, html] of Object.entries(PAYLOADS)) {
    editor.replaceChildren(sanitizeDraft(html));
    const left = editor.querySelector("iframe, frame, script, style, object, embed, svg, math, form, button, details, [srcdoc], [onerror], [onload], [ontoggle], [onbegin], [formaction]");
    check(`${name}: nothing active is left`, !left, editor.innerHTML);
  }
  await settle(1000);
  check("no payload ran", window.hits.length === 0, `hits=${JSON.stringify(window.hits)}`);

  // URLs: links keep web and mail addresses only; pictures keep data
  // pictures, blobs, inline parts and the web.
  editor.replaceChildren(
    sanitizeDraft(
      `<a href="java\tscript:hits.push('a')">1</a><a href=" javascript:x">2</a><a href="data:text/html,x">3</a><a href="/api/auth/logout">4</a>` +
        `<a href="https://example.com/?a=1&amp;b=2">5</a><a href="mailto:sari@example.com">6</a>` +
        `<img src="/api/mail/threads/1"><img src="data:image/svg+xml,<svg/>"><img src="data:image/png;base64,iVBORw0KGgo=">`,
    ),
  );
  const hrefs = Array.from(editor.querySelectorAll("a")).map((a) => a.getAttribute("href"));
  check("links keep http(s) and mailto only", JSON.stringify(hrefs) === JSON.stringify([null, null, null, null, "https://example.com/?a=1&b=2", "mailto:sari@example.com"]), JSON.stringify(hrefs));
  const srcs = Array.from(editor.querySelectorAll("img")).map((img) => img.getAttribute("src"));
  check("pictures keep data:image (not svg) only", JSON.stringify(srcs) === JSON.stringify([null, null, "data:image/png;base64,iVBORw0KGgo="]), JSON.stringify(srcs));

  // DOM clobbering and look-alike chrome: ids, names and RAST's classes go.
  editor.replaceChildren(sanitizeDraft(`<a id="csrf" name="location" class="window-titlebar">x</a><img name="cookie"><span style="position:fixed;inset:0">cover</span><span style="background:url(/api/x)">bg</span>`));
  check("no id/name/class kept", !editor.querySelector("[id], [name], [class]"), editor.innerHTML);
  check("no position/url() styles kept", !editor.querySelector("[style]"), editor.innerHTML);
  check("document.cookie is not clobbered", typeof document.cookie === "string");

  // RAST's own editor output survives a save and a reopen unchanged.
  const own =
    `<div>Hello <b>bold</b> <i>it</i> <u>u</u> <a href="https://example.com">link</a></div><ul><li>one</li></ul>` +
    `<br><br><div class="rast-quote">On 1 Dec, Sari &lt;sari@example.com&gt; wrote:<blockquote style="margin: 0px 0px 0px 0.8ex; border-left: 2px solid rgb(204, 204, 204); padding-left: 1ex;">hi<br>there</blockquote></div>`;
  editor.innerHTML = own;
  const saved = sanitizeDraftHtml(editor.innerHTML);
  check("RAST's own formatting is kept", saved === editor.innerHTML, `${saved}\n  !=\n  ${editor.innerHTML}`);
  editor.replaceChildren(sanitizeDraft(saved));
  check("a reopened draft looks the same", editor.innerHTML === saved, editor.innerHTML);
  check("the reply quote is still found", !!editor.querySelector(".rast-quote blockquote"));

  finish();
}

void main().catch((error) => {
  check("browser test threw", false, error instanceof Error ? error.stack : error);
  finish();
});
