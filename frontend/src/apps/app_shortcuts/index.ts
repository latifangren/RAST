// Registration-only dashboard cards. This view never reads/imports Compose.
import type { AppContext, AppDefinition } from "../../core/app";
import { fetchShortcuts, safeShortcutUrl, shortcutStatus, type AppShortcut } from "../../core/app-shortcuts";
import { clear, h } from "../../core/dom";
import { confirmDialog, errorMessage, modal } from "../../core/ui";
import { AppLifecycle } from "../../components/lifecycle";
import type { EngineContainer } from "../applications/model";

export const appShortcutsApp: AppDefinition = {
  id: "app-shortcuts",
  name: "App Shortcuts",
  icon: "external",
  description: "WebUI bookmarks, without importing or managing apps",
  adminOnly: true,
  defaultSize: { w: 800, h: 560 },
  minSize: { w: 320, h: 300 },
  mount(ctx) { mountShortcuts(ctx); },
};

function mountShortcuts(ctx: AppContext): void {
  const lifecycle = new AppLifecycle(ctx);
  let shortcuts: AppShortcut[] = [];
  let containers: EngineContainer[] | null = null;
  let loadError = "";
  const body = h("div", { class: "casa-store-body" });
  const add = h("button", { class: "btn btn-primary", type: "button", onClick: () => addDialog() }, "Add shortcut");
  ctx.root.classList.add("casa-store-app");
  ctx.root.append(
    h("div", { class: "app-toolbar" }, h("strong", {}, "App Shortcuts"), add,
      h("button", { class: "btn", type: "button", onClick: () => void refresh() }, "Refresh")),
    body,
  );

  function render(): void {
    clear(body);
    body.append(h("p", { class: "small muted" }, "Shortcut only · opens the app's own WebUI in a new tab. Compose, mounts and lifecycle remain outside RAST. Remove deletes only the bookmark."));
    if (loadError) body.append(h("p", { class: "text-err", role: "alert" }, loadError));
    if (!shortcuts.length) body.append(h("p", { class: "muted" }, "No shortcuts registered."));
    const grid = h("div", { class: "shortcut-grid" });
    for (const item of shortcuts) {
      const url = safeShortcutUrl(item.url);
      const glyph = h("span", { class: "casa-avatar-letter" }, (item.name[0] ?? "A").toUpperCase());
      const image = h("span", { class: "casa-avatar", style: "width:48px;height:48px" }, glyph);
      const iconUrl = safeShortcutUrl(item.iconUrl);
      if (iconUrl) {
        const img = document.createElement("img");
        img.src = iconUrl;
        img.alt = "";
        img.loading = "lazy";
        img.referrerPolicy = "no-referrer";
        img.addEventListener("error", () => { clear(image); image.append(glyph); }, { once: true });
        clear(image); image.append(img);
      }
      const link = h("a", {
        class: "shortcut-link",
        ariaLabel: item.name,
        ...(url ? { href: url } : {}),
        target: "_blank", rel: "noopener noreferrer",
      }, image, h("strong", {}, item.name));
      link.referrerPolicy = "no-referrer";
      const status = shortcutStatus(item.containerRef, containers);
      const card = h("article", { class: "casa-installed-card shortcut-card" }, link,
        h("span", { class: "badge" }, "Shortcut only"),
        h("span", { class: "small muted" }, `Container status (hint): ${status}`),
        h("button", { class: "btn btn-sm", type: "button", onClick: () => void remove(item) }, "Remove shortcut"),
      );
      grid.append(card);
    }
    body.append(grid);
  }

  let generation = 0;
  async function refresh(): Promise<void> {
    const current = ++generation;
    try {
      const loaded = await fetchShortcuts(ctx.api);
      if (lifecycle.isDisposed || current !== generation) return;
      shortcuts = loaded;
      loadError = "";
    } catch (error) {
      if (lifecycle.isDisposed || current !== generation) return;
      loadError = `Could not load shortcuts: ${errorMessage(error)}`;
    }
    if (lifecycle.isDisposed || current !== generation) return;
    render(); // Links never wait for Docker availability or status.
    try {
      const result = await ctx.api.get<{ items: EngineContainer[] }>("/api/docker/containers?all=true&perPage=200");
      if (lifecycle.isDisposed || current !== generation) return;
      containers = result.items;
    } catch {
      if (lifecycle.isDisposed || current !== generation) return;
      containers = null;
    }
    render();
  }

  function addDialog(initialName = ""): void {
    const name = h("input", { class: "input", value: initialName, required: true });
    const url = h("input", { class: "input", type: "url", placeholder: `http://${window.location.hostname}:5244/`, required: true });
    const icon = h("input", { class: "input", type: "url", placeholder: "https://…/icon.png (optional)" });
    const reference = h("input", { class: "input", placeholder: "Container name or full ID (optional)" });
    const error = h("p", { class: "text-err", role: "alert" });
    const form = h("div", { class: "casa-modal-body" });
    for (const [label, input] of [["Name", name], ["WebUI URL (include port)", url], ["Icon URL", icon], ["Container reference (status hint only)", reference]] as const) {
      form.append(h("label", { class: "field" }, h("span", { class: "field-label" }, label), input));
    }
    form.append(h("p", { class: "small muted" }, "No Compose, volume mapping, live-container verification or lifecycle handover. The URL and optional container reference are provided by you, not discovered or verified."), error);
    let saving = false;
    const close = modal({
      title: "Add app shortcut",
      body: form,
      within: ctx.root,
      actions: [
        { label: "Cancel", onClick: () => close() },
        { label: "Save shortcut", variant: "primary", keepOpen: true, onClick: async () => {
          if (saving) return;
          error.textContent = "";
          if (!name.value.trim() || !safeShortcutUrl(url.value.trim()) || (icon.value.trim() && !safeShortcutUrl(icon.value.trim()))) {
            error.textContent = "Enter a name and an absolute HTTP(S) WebUI URL without credentials; use HTTP(S) for an optional icon.";
            return;
          }
          saving = true;
          try {
            await ctx.api.post("/api/admin/app-shortcuts", { name: name.value.trim(), url: url.value.trim(), iconUrl: icon.value.trim(), containerRef: reference.value.trim() });
            close();
            ctx.toast.success("Shortcut registered. No app was adopted or restarted.");
            await refresh();
          } catch (e) { error.textContent = errorMessage(e); }
          finally { saving = false; }
        } },
      ],
    });
  }

  async function remove(item: AppShortcut): Promise<void> {
    if (!await confirmDialog({ title: "Remove shortcut?", message: `Remove the bookmark for ${item.name}? Its container, data and configuration will not be touched.`, confirmLabel: "Remove shortcut", within: ctx.root })) return;
    try {
      await ctx.api.del(`/api/admin/app-shortcuts/${encodeURIComponent(item.id)}`);
      await refresh();
    } catch (error) { ctx.toast.error(errorMessage(error)); }
  }

  ctx.onDispose(ctx.events.on("app-shortcut.changed", () => void refresh()));
  void refresh();
  const params = ctx.params as { name?: string } | undefined;
  if (params?.name) addDialog(params.name);
}
