// Mail's compose window: a panel at the bottom right of Mail's window
// (new mail, replies, forwards, drafts), kept as a draft while it is open.

import type { AppContext } from "../../core/app";
import { apiErrorMessage } from "../../core/api";
import { h } from "../../core/dom";
import { formatBytes, formatDateTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { promptDialog } from "../../core/ui";
import { sanitizeDraft, sanitizeDraftHtml } from "./sanitize";
import type { ComposeData, MailAddress, MailMessage, Upload } from "./types";

/** How long typing rests before the draft is kept. */
const SAVE_AFTER_MS = 2500;

export interface ComposeHost {
  ctx: AppContext;
  /** Mail's own element: the panel opens over it. */
  root: HTMLElement;
  addresses(): MailAddress[];
  maxMessage(): number;
  /** After sending or keeping a draft: refresh what Mail shows. */
  changed(): void;
}

function escapeHtml(text: string): string {
  return text.replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c] ?? c);
}

function textToHtml(text: string): string {
  return escapeHtml(text).replace(/\n/g, "<br>");
}

export function personLabel(person: { name: string; address: string }): string {
  return person.name ? `${person.name} <${person.address}>` : person.address;
}

function splitRecipients(value: string): string[] {
  const out: string[] = [];
  let current = "";
  let inAngle = false;
  let inQuote = false;
  for (const c of value) {
    if (c === '"') inQuote = !inQuote;
    if (c === "<") inAngle = true;
    if (c === ">") inAngle = false;
    if ((c === "," || c === ";" || c === "\n") && !inAngle && !inQuote) {
      if (current.trim()) out.push(current.trim());
      current = "";
    } else {
      current += c;
    }
  }
  if (current.trim()) out.push(current.trim());
  return out;
}

function prefixed(subject: string, prefix: "Re" | "Fwd"): string {
  const pattern = prefix === "Re" ? /^re:/i : /^(fwd?|fw):/i;
  return pattern.test(subject.trim()) ? subject.trim() : `${prefix}: ${subject.trim()}`;
}

function quoteHtml(message: MailMessage): string {
  const who = escapeHtml(personLabel(message.from));
  const when = escapeHtml(formatDateTime(message.date));
  return `<br><br><div class="rast-quote">On ${when}, ${who} wrote:<blockquote style="margin:0 0 0 .8ex;border-left:2px solid #ccc;padding-left:1ex">${textToHtml(message.text)}</blockquote></div>`;
}

/** A reply, a reply to everyone, or a forward of a message. */
export function answer(message: MailMessage, kind: "reply" | "all" | "forward", mine: MailAddress[]): Partial<ComposeData> {
  const own = new Set(mine.map((a) => a.address.toLowerCase()));
  const from = mine.some((a) => a.id === message.addressId) ? message.addressId : mine[0]?.id ?? 0;
  if (kind === "forward") {
    const head = [
      "---------- Forwarded message ---------",
      `From: ${personLabel(message.from)}`,
      `Date: ${formatDateTime(message.date)}`,
      `Subject: ${message.subject}`,
      `To: ${message.to.map(personLabel).join(", ")}`,
    ];
    return {
      from,
      subject: prefixed(message.subject, "Fwd"),
      html: `<br><br>${head.map(escapeHtml).join("<br>")}<br><br>${textToHtml(message.text)}`,
      forwardOf: message.id,
    };
  }
  let to: string[];
  if (message.direction === "out") {
    to = message.to.map(personLabel);
  } else {
    to = [message.replyTo || personLabel(message.from)];
  }
  let cc: string[] = [];
  if (kind === "all") {
    const seen = new Set(to.map((t) => (/<([^>]+)>/.exec(t)?.[1] ?? t).toLowerCase()));
    for (const person of [...message.to, ...message.cc]) {
      const address = person.address.toLowerCase();
      if (own.has(address) || seen.has(address)) continue;
      seen.add(address);
      cc.push(personLabel(person));
    }
  }
  if (message.direction === "out") cc = cc.filter((c) => !to.includes(c));
  return {
    from,
    to,
    cc,
    subject: prefixed(message.subject, "Re"),
    html: quoteHtml(message),
    replyTo: message.id,
  };
}

let openPanel: { focus(): void; close(): Promise<void> } | null = null;

/** Open the compose panel (one at a time: an open one is kept first). */
export async function compose(host: ComposeHost, start: Partial<ComposeData> = {}): Promise<void> {
  if (openPanel) await openPanel.close();
  const { ctx } = host;
  const addresses = host.addresses();
  if (!addresses.length) {
    ctx.toast.error("You have no mail address yet.");
    return;
  }
  const data: ComposeData = {
    from: start.from && addresses.some((a) => a.id === start.from) ? start.from : addresses[0]!.id,
    to: start.to ?? [],
    cc: start.cc ?? [],
    bcc: start.bcc ?? [],
    subject: start.subject ?? "",
    text: start.text ?? "",
    html: start.html ?? "",
    attachments: [...(start.attachments ?? [])],
    replyTo: start.replyTo ?? null,
    forwardOf: start.forwardOf ?? null,
    draftId: start.draftId ?? null,
  };
  let saving: Promise<void> | null = null;
  let saveTimer: number | undefined;
  let dirty = false;
  let sent = false;
  let uploading = 0;

  const field = (label: string, input: HTMLElement, extra?: HTMLElement): HTMLElement =>
    h("label", { class: "mail-compose-row" }, h("span", { class: "mail-compose-label" }, label), input, ...(extra ? [extra] : []));

  const fromSelect = h(
    "select",
    { class: "mail-compose-input", onChange: () => { data.from = Number(fromSelect.value); touch(); } },
    ...addresses.map((a) => h("option", { value: String(a.id), selected: a.id === data.from }, a.name ? `${a.name} <${a.address}>` : a.address)),
  ) as HTMLSelectElement;
  const toInput = h("input", { class: "mail-compose-input", type: "text", value: data.to.join(", "), spellcheck: false, autocomplete: "off", onInput: () => touch() }) as HTMLInputElement;
  const ccInput = h("input", { class: "mail-compose-input", type: "text", value: data.cc.join(", "), spellcheck: false, autocomplete: "off", onInput: () => touch() }) as HTMLInputElement;
  const bccInput = h("input", { class: "mail-compose-input", type: "text", value: data.bcc.join(", "), spellcheck: false, autocomplete: "off", onInput: () => touch() }) as HTMLInputElement;
  const subjectInput = h("input", { class: "mail-compose-input", type: "text", value: data.subject, onInput: () => { title.textContent = subjectInput.value || "New message"; touch(); } }) as HTMLInputElement;
  const editor = h("div", { class: "mail-editor", role: "textbox", ariaLabel: "Message" });
  editor.contentEditable = "true";
  // A draft's HTML may come from another session (or an older RAST): the
  // editor takes only its plain formatting, as nodes of this page.
  if (data.html) editor.replaceChildren(sanitizeDraft(data.html));
  else editor.innerHTML = textToHtml(data.text);
  editor.addEventListener("input", () => touch());

  const ccRow = field("Cc", ccInput);
  const bccRow = field("Bcc", bccInput);
  ccRow.hidden = !data.cc.length;
  bccRow.hidden = !data.bcc.length;
  const ccToggle = h("span", { class: "mail-compose-toggles" },
    h("button", { class: "link-button", type: "button", onClick: (e) => { e.preventDefault(); ccRow.hidden = false; ccInput.focus(); } }, "Cc"),
    h("button", { class: "link-button", type: "button", onClick: (e) => { e.preventDefault(); bccRow.hidden = false; bccInput.focus(); } }, "Bcc"),
  );

  const chips = h("div", { class: "mail-compose-files" });
  function renderChips(): void {
    chips.replaceChildren(
      ...data.attachments.map((file) =>
        h("span", { class: "mail-chip" }, iconSvg("attach", 13), h("span", { class: "mail-chip-name" }, file.name), h("span", { class: "faint" }, formatBytes(file.size)),
          h("button", { class: "mail-chip-x", type: "button", title: "Remove", onClick: () => {
            data.attachments = data.attachments.filter((f) => f.token !== file.token);
            void ctx.api.del(`/api/mail/uploads/${file.token}`).catch(() => undefined);
            renderChips();
            touch();
          } }, iconSvg("close", 11))),
      ),
      ...(data.forwardOf ? [h("span", { class: "mail-chip is-muted" }, iconSvg("forward", 13), "The original's attachments go along")] : []),
    );
  }
  renderChips();

  const picker = h("input", { type: "file", multiple: true, hidden: true }) as HTMLInputElement;
  picker.addEventListener("change", () => {
    const files = [...(picker.files ?? [])];
    picker.value = "";
    void attach(files);
  });
  async function attach(files: File[]): Promise<void> {
    for (const file of files) {
      const total = data.attachments.reduce((sum, f) => sum + f.size, 0) + file.size;
      if (total > host.maxMessage()) {
        ctx.toast.error(`Attachments may be ${formatBytes(host.maxMessage())} together.`);
        return;
      }
      const chip = h("span", { class: "mail-chip is-busy" }, h("span", { class: "spinner" }), file.name);
      chips.appendChild(chip);
      uploading += 1;
      try {
        const upload = await ctx.api.uploadRaw<Upload>(`/api/mail/uploads?name=${encodeURIComponent(file.name)}`, file, { contentType: file.type || "application/octet-stream" });
        data.attachments.push(upload);
        touch();
      } catch (error) {
        ctx.toast.error(apiErrorMessage(error));
      } finally {
        uploading -= 1;
        renderChips();
      }
    }
  }

  const format = (command: string, value?: string) => () => {
    editor.focus();
    document.execCommand(command, false, value);
    touch();
  };
  const tool = (icon: string, label: string, run: () => void): HTMLElement =>
    h("button", { class: "mail-tool", type: "button", title: label, ariaLabel: label, onPointerDown: (e) => e.preventDefault(), onClick: run }, iconSvg(icon, 16));
  const sendButton = h("button", { class: "btn btn-primary mail-send", type: "button", onClick: () => void send() }, iconSvg("send", 15), h("span", {}, "Send")) as HTMLButtonElement;
  const status = h("span", { class: "mail-compose-status faint small" });

  const title = h("span", { class: "mail-compose-title" }, data.subject || "New message");
  const panel = h(
    "section",
    { class: "mail-compose", role: "dialog", ariaLabel: "Compose" },
    h(
      "header",
      { class: "mail-compose-head", onClick: () => { if (panel.classList.contains("is-min")) panel.classList.remove("is-min"); } },
      title,
      h("span", { class: "mail-compose-head-actions" },
        h("button", { class: "mail-tool", type: "button", title: "Minimize", onClick: (e) => { e.stopPropagation(); panel.classList.toggle("is-min"); } }, iconSvg("minimize", 14)),
        h("button", { class: "mail-tool", type: "button", title: "Save and close", onClick: (e) => { e.stopPropagation(); void close(); } }, iconSvg("close", 14)),
      ),
    ),
    h(
      "div",
      { class: "mail-compose-body" },
      addresses.length > 1 ? field("From", fromSelect) : null,
      field("To", toInput, ccToggle),
      ccRow,
      bccRow,
      field("Subject", subjectInput),
      editor,
      chips,
    ),
    h(
      "footer",
      { class: "mail-compose-foot" },
      sendButton,
      tool("bold", "Bold", format("bold")),
      tool("italic", "Italic", format("italic")),
      tool("underline", "Underline", format("underline")),
      tool("list-ul", "List", format("insertUnorderedList")),
      tool("link", "Link", () => void addLink()),
      tool("attach", "Attach files", () => picker.click()),
      status,
      h("span", { class: "mail-spacer" }),
      tool("trash", "Discard", () => void discard()),
      picker,
    ),
  );
  panel.addEventListener("dragover", (e) => { if (e.dataTransfer?.types.includes("Files")) { e.preventDefault(); panel.classList.add("is-drop"); } });
  panel.addEventListener("dragleave", () => panel.classList.remove("is-drop"));
  panel.addEventListener("drop", (e) => {
    panel.classList.remove("is-drop");
    if (!e.dataTransfer?.files.length) return;
    e.preventDefault();
    void attach([...e.dataTransfer.files]);
  });

  async function addLink(): Promise<void> {
    const selection = window.getSelection();
    const range = selection && selection.rangeCount ? selection.getRangeAt(0).cloneRange() : null;
    const url = await promptDialog({ title: "Add a link", label: "Web address", value: "https://", confirmLabel: "Add", within: host.root });
    if (!url || !/^(https?:|mailto:)/i.test(url.trim())) return;
    editor.focus();
    if (range) {
      selection?.removeAllRanges();
      selection?.addRange(range);
    }
    if (range && !range.collapsed) document.execCommand("createLink", false, url.trim());
    else document.execCommand("insertHTML", false, `<a href="${escapeHtml(url.trim())}">${escapeHtml(url.trim())}</a>`);
    touch();
  }

  function collect(): ComposeData {
    data.to = splitRecipients(toInput.value);
    data.cc = splitRecipients(ccInput.value);
    data.bcc = splitRecipients(bccInput.value);
    data.subject = subjectInput.value;
    data.html = sanitizeDraftHtml(editor.innerHTML);
    data.text = plainText().replace(/\u00a0/g, " ");
    return { ...data };
  }

  /** The text version: what was written, then the quoted message with "> ". */
  function plainText(): string {
    const quote = editor.querySelector<HTMLElement>(".rast-quote");
    if (!quote) return editor.innerText;
    const block = quote.querySelector("blockquote");
    const quoted = (block?.innerText ?? "").split("\n").map((line) => `> ${line}`).join("\n");
    const intro = (quote.firstChild?.textContent ?? "").trim();
    const shown = quote.style.display;
    quote.style.display = "none";
    const own = editor.innerText;
    quote.style.display = shown;
    return `${own.trimEnd()}\n\n${intro}\n${quoted}`;
  }

  function empty(): boolean {
    const now = collect();
    return !now.to.length && !now.cc.length && !now.bcc.length && !now.subject.trim() && !now.text.trim() && !now.attachments.length;
  }

  function touch(): void {
    dirty = true;
    status.textContent = "";
    if (saveTimer !== undefined) window.clearTimeout(saveTimer);
    saveTimer = window.setTimeout(() => void save(), SAVE_AFTER_MS);
  }

  async function save(): Promise<void> {
    if (saveTimer !== undefined) window.clearTimeout(saveTimer);
    saveTimer = undefined;
    if (saving) await saving;
    if (!dirty || sent) return;
    if (empty() && !data.draftId) return;
    dirty = false;
    saving = (async () => {
      try {
        const kept = await ctx.api.post<{ id: number }>("/api/mail/drafts", collect());
        data.draftId = kept.id;
        status.textContent = "Draft saved";
        host.changed();
      } catch (error) {
        dirty = true;
        status.textContent = apiErrorMessage(error);
      }
    })();
    await saving;
    saving = null;
  }

  async function send(): Promise<void> {
    if (uploading) {
      ctx.toast.info("Attachments are still uploading.");
      return;
    }
    const now = collect();
    if (!now.to.length && !now.cc.length && !now.bcc.length) {
      ctx.toast.error("Add at least one recipient.");
      toInput.focus();
      return;
    }
    if (saveTimer !== undefined) window.clearTimeout(saveTimer);
    if (saving) await saving;
    sendButton.disabled = true;
    status.textContent = "Sending…";
    try {
      await ctx.api.post("/api/mail/send", collect());
      sent = true;
      remove();
      ctx.toast.success("Message sent.");
      host.changed();
    } catch (error) {
      sendButton.disabled = false;
      status.textContent = "";
      ctx.toast.error(apiErrorMessage(error));
    }
  }

  async function discard(): Promise<void> {
    sent = true;
    if (saveTimer !== undefined) window.clearTimeout(saveTimer);
    if (saving) await saving;
    remove();
    try {
      if (data.draftId) {
        await ctx.api.del(`/api/mail/drafts/${data.draftId}`);
      } else {
        for (const file of data.attachments) await ctx.api.del(`/api/mail/uploads/${file.token}`);
      }
    } catch {
      // Gone already.
    }
    host.changed();
  }

  async function close(): Promise<void> {
    if (!sent) {
      dirty = true;
      await save();
      if (data.draftId) ctx.toast.info("Draft saved.");
    }
    remove();
  }

  function remove(): void {
    if (saveTimer !== undefined) window.clearTimeout(saveTimer);
    panel.remove();
    if (openPanel === handle) openPanel = null;
  }

  const handle = { focus: () => (data.to.length ? editor : toInput).focus(), close };
  openPanel = handle;
  host.root.appendChild(panel);
  ctx.onDispose(() => {
    if (openPanel === handle) void close();
  });
  handle.focus();
  if (data.to.length) {
    // Replies start above the quote.
    const range = document.createRange();
    range.setStart(editor, 0);
    range.collapse(true);
    window.getSelection()?.removeAllRanges();
    window.getSelection()?.addRange(range);
  }
}
