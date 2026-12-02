//! Draft HTML that stays inert in RAST's own page.
//!
//! Mail's compose editor puts a draft's HTML into the desktop document, which
//! runs with RAST's origin and session. A draft therefore keeps its HTML only
//! when that HTML is plain formatting: the elements, attributes and URL
//! schemes listed here, the five character references an editor writes, and
//! nothing else. The editor (`frontend/src/apps/mail/sanitize.ts`) cleans with
//! the same lists before it saves and again before it shows a draft, so HTML
//! from RAST's own editor always passes.
//!
//! [`is_inert`] reads the markup the way an HTML tokenizer does (tag names
//! and attributes up to whitespace, `/`, `=` or `>`, quoted values) and
//! answers `false` for anything outside the lists, including comments, so it
//! errs towards refusing. A refused draft keeps its text and drops its
//! formatting.

/// Elements the compose editor keeps (formatting only).
pub const TAGS: &[&str] = &[
    "a",
    "abbr",
    "address",
    "b",
    "bdi",
    "bdo",
    "big",
    "blockquote",
    "br",
    "caption",
    "center",
    "cite",
    "code",
    "col",
    "colgroup",
    "dd",
    "del",
    "dfn",
    "div",
    "dl",
    "dt",
    "em",
    "figcaption",
    "figure",
    "font",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "hr",
    "i",
    "img",
    "ins",
    "kbd",
    "li",
    "mark",
    "ol",
    "p",
    "pre",
    "q",
    "rp",
    "rt",
    "ruby",
    "s",
    "samp",
    "small",
    "span",
    "strike",
    "strong",
    "sub",
    "sup",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "time",
    "tr",
    "tt",
    "u",
    "ul",
    "var",
    "wbr",
];

/// Attributes the compose editor keeps. `href` only on `a`, `src` only on
/// `img`, `class` only as `rast-quote` (the quoted message in a reply).
pub const ATTRIBUTES: &[&str] = &[
    "align",
    "alt",
    "bgcolor",
    "border",
    "cellpadding",
    "cellspacing",
    "class",
    "color",
    "colspan",
    "datetime",
    "dir",
    "face",
    "height",
    "href",
    "lang",
    "rowspan",
    "size",
    "src",
    "start",
    "style",
    "title",
    "type",
    "valign",
    "value",
    "width",
];

/// Character references an HTML serializer writes (`innerHTML`).
const REFERENCES: &[&str] = &["amp;", "lt;", "gt;", "quot;", "nbsp;"];

/// Words a `style` value may not contain: nothing loads, nothing escapes the
/// editor's box, no CSS escapes hide either.
const STYLE_WORDS: &[&str] = &[
    "url(",
    "image-set",
    "expression",
    "behavior",
    "binding",
    "@import",
    "\\",
    "position",
    "javascript",
];

/// Whether a link may point there (after the URL parser's own clean-up).
fn link_ok(value: &str) -> bool {
    let url = url_text(value);
    url.starts_with("https:") || url.starts_with("http:") || url.starts_with("mailto:")
}

/// Whether a picture may come from there: data pictures, the page's own
/// blobs, inline parts, or the web (which RAST's page policy keeps from
/// loading anyway). Paths on RAST's own origin are left out: they would be
/// requested with the reader's session.
fn picture_ok(value: &str) -> bool {
    let url = url_text(value);
    url.starts_with("https:")
        || url.starts_with("http:")
        || url.starts_with("blob:")
        || url.starts_with("cid:")
        || ["png", "jpeg", "jpg", "gif", "webp", "bmp", "avif"]
            .iter()
            .any(|kind| {
                let prefix = format!("data:image/{kind}");
                url.strip_prefix(&prefix)
                    .is_some_and(|rest| rest.starts_with(';') || rest.starts_with(','))
            })
}

/// A URL as a browser reads it: tabs and line breaks removed, leading
/// control characters and spaces trimmed, lower case.
fn url_text(value: &str) -> String {
    value
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect::<String>()
        .trim_start_matches(|c: char| c <= ' ')
        .to_ascii_lowercase()
}

/// Whether every `&` in `text` starts one of [`REFERENCES`].
fn references_ok(text: &str) -> bool {
    text.match_indices('&')
        .all(|(at, _)| REFERENCES.iter().any(|r| text[at + 1..].starts_with(r)))
}

fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')
}

/// Whether `html` is plain formatting that stays inert when an editor parses
/// it into RAST's page (see the module docs).
pub fn is_inert(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'&' => {
                let rest = &lower[i + 1..];
                if !REFERENCES.iter().any(|r| rest.starts_with(r)) {
                    return false;
                }
                i += 1;
            }
            b'<' => {
                let Some(end) = tag(&lower, i) else {
                    return false;
                };
                i = end;
            }
            _ => i += 1,
        }
    }
    true
}

/// Check the tag that starts at `start` (`<`); the index after its `>`, or
/// `None` when it is not plain formatting.
fn tag(lower: &str, start: usize) -> Option<usize> {
    let bytes = lower.as_bytes();
    let mut i = start + 1;
    let closing = bytes.get(i) == Some(&b'/');
    if closing {
        i += 1;
    }
    // Comments, doctypes, processing instructions and `</ ` are refused:
    // an editor never writes them.
    if !bytes.get(i).is_some_and(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let name_start = i;
    while i < bytes.len() && !is_space(bytes[i]) && bytes[i] != b'/' && bytes[i] != b'>' {
        i += 1;
    }
    let name = &lower[name_start..i];
    if !TAGS.contains(&name) {
        return None;
    }
    // Attributes, read as the tokenizer reads them.
    loop {
        while i < bytes.len() && (is_space(bytes[i]) || bytes[i] == b'/') {
            i += 1;
        }
        match bytes.get(i) {
            None => return None,
            Some(b'>') => return Some(i + 1),
            Some(_) => {}
        }
        let attr_start = i;
        // The first character always belongs to the name (even `=`).
        i += 1;
        while i < bytes.len()
            && !is_space(bytes[i])
            && bytes[i] != b'/'
            && bytes[i] != b'>'
            && bytes[i] != b'='
        {
            i += 1;
        }
        let attr = &lower[attr_start..i];
        while i < bytes.len() && is_space(bytes[i]) {
            i += 1;
        }
        let mut value = "";
        if bytes.get(i) == Some(&b'=') {
            i += 1;
            while i < bytes.len() && is_space(bytes[i]) {
                i += 1;
            }
            match bytes.get(i) {
                Some(&quote) if quote == b'"' || quote == b'\'' => {
                    let value_start = i + 1;
                    let len = lower[value_start..].find(quote as char)?;
                    value = &lower[value_start..value_start + len];
                    i = value_start + len + 1;
                }
                Some(_) => {
                    let value_start = i;
                    while i < bytes.len() && !is_space(bytes[i]) && bytes[i] != b'>' {
                        i += 1;
                    }
                    value = &lower[value_start..i];
                }
                None => return None,
            }
        }
        if closing {
            // An end tag's attributes are dropped by the parser.
            continue;
        }
        if !attribute_ok(name, attr, value) {
            return None;
        }
    }
}

fn attribute_ok(tag: &str, name: &str, value: &str) -> bool {
    if !ATTRIBUTES.contains(&name) || !references_ok(value) {
        return false;
    }
    // Only the five plain character references are left in the value, so it
    // means what it says (no `&#…;` hiding a scheme or a CSS word).
    match name {
        "href" => tag == "a" && link_ok(value),
        "src" => tag == "img" && picture_ok(value),
        "class" => value.trim() == "rast-quote",
        "style" => !STYLE_WORDS.iter().any(|word| value.contains(word)),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::is_inert;

    #[test]
    fn editor_formatting_stays() {
        for html in [
            "",
            "half",
            "<p>half <b>bold</b> <i>it</i> <u>u</u></p><br>",
            "<div>line</div><div><br></div><ul><li>one</li><li>two</li></ul>",
            "<a href=\"https://example.com/a?b=1&amp;c=2\">link</a>",
            "<a href=\"mailto:sari@example.com\">Sari</a>",
            "<span style=\"color: rgb(0, 0, 0); font-weight: 700;\">x</span>",
            "<font color=\"#ff0000\" face=\"Arial\" size=\"3\">red</font>",
            "<img src=\"data:image/png;base64,iVBORw0KGgo=\" alt=\"x\" width=\"10\">",
            "<table border=\"1\"><tbody><tr><td colspan=\"2\">c</td></tr></tbody></table>",
            "a &lt;b&gt; &amp; &quot;c&quot;&nbsp;d",
            // A reply's quote (compose.ts quoteHtml).
            "<br><br><div class=\"rast-quote\">On 1 Dec, Sari &lt;sari@example.com&gt; wrote:<blockquote style=\"margin:0 0 0 .8ex;border-left:2px solid #ccc;padding-left:1ex\">hi<br>there</blockquote></div>",
            "<A HREF='HTTPS://EXAMPLE.COM'>caps</A>",
        ] {
            assert!(is_inert(html), "{html}");
        }
    }

    #[test]
    fn active_content_is_refused() {
        for html in [
            // The audit's chain: a srcdoc frame loading a same-origin script.
            "<iframe srcdoc=\"<script src=/api/mail/messages/1/attachments/0></script>\"></iframe>",
            "<p>x</p><script>alert(1)</script>",
            "<img src=x onerror=alert(1)>",
            "<img src=\"data:image/png;base64,AA\"onerror=\"alert(1)\">",
            "<img/onerror=alert(1) src=x>",
            "<div onclick=\"x()\">a</div>",
            "<a href=\"javascript:alert(1)\">x</a>",
            "<a href=\"java\tscript:alert(1)\">x</a>",
            "<a href=\" javascript:alert(1)\">x</a>",
            "<a href=\"jav&#x61;script:alert(1)\">x</a>",
            "<a href=\"&#106;avascript:alert(1)\">x</a>",
            "<a href=\"data:text/html,<script>alert(1)</script>\">x</a>",
            "<a href=\"/api/auth/logout\">relative</a>",
            "<img src=\"/api/mail/threads/1\">",
            "<img src=\"data:image/svg+xml,<svg onload=alert(1)>\">",
            "<object data=x></object>",
            "<embed src=x>",
            "<svg><script>alert(1)</script></svg>",
            "<math><mtext><img src=x onerror=alert(1)></mtext></math>",
            "<form action=x><button>go</button></form>",
            "<style>*{background:url(https://evil.example/)}</style>",
            "<span style=\"position:fixed;inset:0\">cover</span>",
            "<span style=\"background:url(/api/x)\">x</span>",
            "<span style=\"background:u\\72l(x)\">x</span>",
            "<span class=\"window-titlebar\">fake</span>",
            "<span id=\"csrf\">clobber</span>",
            "<a name=\"location\">clobber</a>",
            "<!--><img src=x onerror=alert(1)>-->",
            "<!-- note -->",
            "<?xml x?>",
            "</ ><img src=x onerror=alert(1)>",
            "<base href=\"https://evil.example/\">",
            "<meta http-equiv=refresh content=0>",
            "<template><img src=x onerror=alert(1)></template>",
            "<noscript><p title=\"</noscript><img src=x onerror=alert(1)>\"></noscript>",
            "<p title=\"unterminated",
            "<p",
            "<b>&colon;</b>",
            "<span style=\"background:u&#114;l(/api/x)\">x</span>",
            "<span title=\"&lt\">x</span>",
            "<img srcset=\"x 1x\">",
            "<a href=\"https://example.com\" target=\"_blank\">x</a>",
        ] {
            assert!(!is_inert(html), "{html}");
        }
    }
}
