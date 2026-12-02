// Draft HTML for Mail's compose editor. The editor lives in RAST's own page
// (RAST's origin and session), so HTML from a stored draft or from a paste
// keeps only plain formatting: the elements, attributes and URL schemes below.
// Everything else is dropped; text inside unknown elements is kept. The server
// keeps a draft's HTML only when it passes the same lists
// (src/mail/safe_html.rs), so keep the two in step.

const TAGS = new Set([
  "a", "abbr", "address", "b", "bdi", "bdo", "big", "blockquote", "br", "caption", "center",
  "cite", "code", "col", "colgroup", "dd", "del", "dfn", "div", "dl", "dt", "em", "figcaption",
  "figure", "font", "h1", "h2", "h3", "h4", "h5", "h6", "hr", "i", "img", "ins", "kbd", "li",
  "mark", "ol", "p", "pre", "q", "rp", "rt", "ruby", "s", "samp", "small", "span", "strike",
  "strong", "sub", "sup", "table", "tbody", "td", "tfoot", "th", "thead", "time", "tr", "tt", "u",
  "ul", "var", "wbr",
]);

/** Elements dropped together with everything inside them. */
const DROPPED = new Set([
  "script", "style", "template", "noscript", "iframe", "frame", "frameset", "object", "embed",
  "applet", "svg", "math", "textarea", "select", "option", "title", "head", "meta", "link", "base",
  "xmp", "noembed", "noframes", "plaintext", "video", "audio", "canvas", "portal", "fencedframe",
  "button", "input", "dialog", "slot",
]);

const ATTRIBUTES = new Set([
  "align", "alt", "bgcolor", "border", "cellpadding", "cellspacing", "class", "color", "colspan",
  "datetime", "dir", "face", "height", "href", "lang", "rowspan", "size", "src", "start", "style",
  "title", "type", "valign", "value", "width",
]);

const LINK = /^(https?:|mailto:)/;
const PICTURE = /^(https?:|blob:|cid:|data:image\/(png|jpeg|jpg|gif|webp|bmp|avif)[;,])/;
const STYLE_WORDS = ["url(", "image-set", "expression", "behavior", "binding", "@import", "\\", "position", "javascript"];

/** A URL as the browser reads it: tabs and line breaks out, leading spaces and controls trimmed. */
function urlText(value: string): string {
  return value.replace(/[\t\n\r]/g, "").replace(/^[\u0000- ]+/, "").toLowerCase();
}

function attributeOk(tag: string, name: string, value: string): boolean {
  if (!ATTRIBUTES.has(name)) return false;
  switch (name) {
    case "href":
      return tag === "a" && LINK.test(urlText(value));
    case "src":
      return tag === "img" && PICTURE.test(urlText(value));
    case "class":
      return value.trim() === "rast-quote";
    case "style": {
      const lower = value.toLowerCase();
      return !STYLE_WORDS.some((word) => lower.includes(word));
    }
    default:
      return true;
  }
}

const HTML_NS = "http://www.w3.org/1999/xhtml";

function clean(parent: Node): void {
  for (const node of Array.from(parent.childNodes)) {
    if (node.nodeType === Node.TEXT_NODE) continue;
    if (node.nodeType !== Node.ELEMENT_NODE) {
      node.parentNode?.removeChild(node); // comments, processing instructions
      continue;
    }
    const element = node as Element;
    const tag = element.localName;
    if (element.namespaceURI !== HTML_NS || DROPPED.has(tag)) {
      element.remove();
      continue;
    }
    clean(element);
    if (!TAGS.has(tag)) {
      element.replaceWith(...Array.from(element.childNodes));
      continue;
    }
    for (const attribute of Array.from(element.attributes)) {
      if (attribute.namespaceURI || !attributeOk(tag, attribute.name, attribute.value)) {
        element.removeAttributeNode(attribute);
      }
    }
  }
}

/** Parse `html` in an inert document (nothing loads or runs there) and clean it. */
function parsed(html: string): HTMLElement {
  const doc = new DOMParser().parseFromString(html, "text/html");
  clean(doc.body);
  return doc.body;
}

/** The draft's formatting as nodes of this page, ready for the editor. */
export function sanitizeDraft(html: string): DocumentFragment {
  const body = parsed(html);
  const fragment = document.createDocumentFragment();
  for (const node of Array.from(body.childNodes)) fragment.append(document.adoptNode(node));
  return fragment;
}

/** The draft's formatting as HTML, for keeping and sending. */
export function sanitizeDraftHtml(html: string): string {
  return html ? parsed(html).innerHTML : "";
}
