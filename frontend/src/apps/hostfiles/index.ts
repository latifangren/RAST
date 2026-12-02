// Host Files: admin-only file browser for host roots (Tahap 1 read-only
// browsing, Tahap 2 writes on admin-approved read-write roots).
//
// Roots are the built-ins (host `/` and RAST storage, both read-only) plus
// roots the administrator registers. Writes are refused on read-only roots
// by the server as well as hidden here.

import type { AppContext, AppDefinition } from "../../core/app";
import { clear, h } from "../../core/dom";
import { formatBytes } from "../../core/format";
import { confirmDialog, errorMessage, promptDialog } from "../../core/ui";

interface HostRootView {
  id: string;
  label: string;
  kind: string;
  path: string;
  mode: string;
  status: string;
  mountPoint?: string | null;
  filesystemUuid?: string | null;
}

interface HostEntryView {
  name: string;
  path: string;
  kind: string;
  sizeBytes?: number | null;
  modifiedMs?: number | null;
  target?: string | null;
}

interface EntriesView {
  rootId: string;
  rootLabel: string;
  path: string;
  mode: string;
  entries: HostEntryView[];
  total: number;
  page: number;
  perPage: number;
  truncated: boolean;
}

const PER_PAGE = 100;

class HostFilesApp {
  private readonly ctx: AppContext;
  private readonly rootsHost: HTMLElement;
  private readonly mainHost: HTMLElement;
  private readonly status: HTMLElement;
  private roots: HostRootView[] = [];
  private currentRootId = "host";
  private currentPath = "/";
  private currentPage = 1;
  private disposed = false;

  constructor(ctx: AppContext) {
    this.ctx = ctx;
    this.rootsHost = h("div", { class: "hostfiles-roots" });
    this.mainHost = h("div", { class: "hostfiles-main" });
    this.status = h("div", { class: "small muted" }, "Loading roots…");
    ctx.root.classList.add("hostfiles-app");
    ctx.root.append(
      h("div", { class: "toolbar" }, h("h2", {}, "Host Files")),
      this.status,
      h("div", { class: "hostfiles-layout" }, this.rootsHost, this.mainHost),
    );
    ctx.onDispose(() => {
      this.disposed = true;
    });
    void this.loadRoots();
  }

  private get currentRoot(): HostRootView | undefined {
    return this.roots.find((r) => r.id === this.currentRootId);
  }

  private async loadRoots(): Promise<void> {
    try {
      this.roots = await this.ctx.api.get<HostRootView[]>("/api/admin/files/roots");
      if (this.disposed) return;
      if (!this.currentRoot) {
        this.currentRootId = this.roots[0]?.id ?? "host";
        this.currentPath = "/";
        this.currentPage = 1;
      }
      this.renderRoots();
      await this.loadEntries();
    } catch (error) {
      if (this.disposed) return;
      this.status.textContent = `Could not load host roots: ${errorMessage(error)}`;
    }
  }

  private renderRoots(): void {
    clear(this.rootsHost);
    this.rootsHost.append(h("h3", {}, "Roots"));
    for (const root of this.roots) {
      const item = h(
        "div",
        {
          class: `hostfiles-root${root.id === this.currentRootId ? " active" : ""}`,
          onClick: () => {
            this.currentRootId = root.id;
            this.currentPath = "/";
            this.currentPage = 1;
            this.renderRoots();
            void this.loadEntries();
          },
        },
        h("div", {}, root.label),
        h("div", { class: "small muted" }, `${root.path} · ${root.mode}${root.status !== "ok" ? " · degraded" : ""}`),
      );
      if (root.kind === "registered") {
        item.appendChild(
          h(
            "button",
            {
              class: "btn btn-sm",
              type: "button",
              onClick: (event: Event) => {
                event.stopPropagation();
                void this.unregisterRoot(root);
              },
            },
            "Unregister",
          ),
        );
      }
      this.rootsHost.append(item);
    }
    this.rootsHost.append(h("h3", {}, "Register a root"), this.registerForm());
  }

  private registerForm(): HTMLElement {
    const labelInput = h("input", {
      class: "input",
      type: "text",
      placeholder: "Label, e.g. HDD data",
    }) as HTMLInputElement;
    const pathInput = h("input", {
      class: "input",
      type: "text",
      placeholder: "Path, e.g. /mnt/hdd2",
    }) as HTMLInputElement;
    const modeSelect = h("select", { class: "input" }) as HTMLSelectElement;
    modeSelect.append(
      h("option", { value: "read-only" }, "read-only"),
      h("option", { value: "read-write" }, "read-write"),
    );
    const form = h(
      "div",
      { class: "col" },
      h("label", { class: "field" }, h("span", { class: "field-label" }, "Label"), labelInput),
      h("label", { class: "field" }, h("span", { class: "field-label" }, "Path"), pathInput),
      h("label", { class: "field" }, h("span", { class: "field-label" }, "Mode"), modeSelect),
      h(
        "button",
        {
          class: "btn btn-sm",
          type: "button",
          onClick: () => void this.registerRoot(labelInput.value, pathInput.value, modeSelect.value),
        },
        "Register root",
      ),
      h(
        "p",
        { class: "small muted" },
        "Read-write is refused for system directories and RAST data. A root is unusable (degraded) if its disk is removed or its mount changes.",
      ),
    );
    return form;
  }

  private async registerRoot(label: string, path: string, mode: string): Promise<void> {
    try {
      await this.ctx.api.post("/api/admin/files/roots", {
        label: label.trim(),
        path: path.trim(),
        mode,
      });
      this.ctx.toast.success("Host root registered");
      await this.loadRoots();
    } catch (error) {
      this.ctx.toast.error(`Could not register root: ${errorMessage(error)}`);
    }
  }

  private async unregisterRoot(root: HostRootView): Promise<void> {
    const confirmed = await confirmDialog({
      title: "Unregister root",
      message: `Unregister "${root.label}" (${root.path})? The files stay on disk; only the registration is removed.`,
      confirmLabel: "Unregister",
      danger: true,
    });
    if (!confirmed) return;
    try {
      await this.ctx.api.request("DELETE", `/api/admin/files/roots/${encodeURIComponent(root.id)}`);
      this.ctx.toast.success("Host root unregistered");
      if (this.currentRootId === root.id) {
        this.currentRootId = this.roots[0]?.id ?? "host";
        this.currentPath = "/";
        this.currentPage = 1;
      }
      await this.loadRoots();
    } catch (error) {
      this.ctx.toast.error(`Could not unregister root: ${errorMessage(error)}`);
    }
  }

  private async loadEntries(): Promise<void> {
    this.status.textContent = "Loading…";
    try {
      const view = await this.ctx.api.get<EntriesView>("/api/admin/files/entries", {
        rootId: this.currentRootId,
        path: this.currentPath,
        page: this.currentPage,
        perPage: PER_PAGE,
      });
      if (this.disposed) return;
      this.renderEntries(view);
      this.status.textContent = `${view.rootLabel}: ${view.path} · ${view.total} entries · ${view.mode}${view.truncated ? " · listing truncated" : ""}`;
    } catch (error) {
      if (this.disposed) return;
      this.status.textContent = `Could not list directory: ${errorMessage(error)}`;
      clear(this.mainHost);
    }
  }

  private downloadUrl(path: string): string {
    return `/api/admin/files/download?rootId=${encodeURIComponent(this.currentRootId)}&path=${encodeURIComponent(path)}`;
  }

  private renderEntries(view: EntriesView): void {
    clear(this.mainHost);
    const writable = view.mode === "read-write";
    const toolbar = h(
      "div",
      { class: "toolbar" },
      h("span", { class: "small" }, view.path),
      h(
        "button",
        {
          class: "btn btn-sm",
          type: "button",
          onClick: () => {
            if (this.currentPath !== "/") {
              this.currentPath = this.currentPath.slice(0, this.currentPath.lastIndexOf("/")) || "/";
              this.currentPage = 1;
              void this.loadEntries();
            }
          },
        },
        "Up",
      ),
      h(
        "button",
        { class: "btn btn-sm", type: "button", onClick: () => void this.loadEntries() },
        "Refresh",
      ),
    );
    if (writable) {
      const fileInput = h("input", { type: "file", hidden: true }) as HTMLInputElement;
      fileInput.addEventListener("change", () => {
        const file = fileInput.files?.[0];
        if (file) void this.uploadFile(file);
        fileInput.value = "";
      });
      toolbar.append(
        h(
          "button",
          {
            class: "btn btn-sm",
            type: "button",
            onClick: () => void this.createFolder(),
          },
          "New folder",
        ),
        h(
          "button",
          {
            class: "btn btn-sm",
            type: "button",
            onClick: () => fileInput.click(),
          },
          "Upload",
        ),
        fileInput,
      );
    }
    const rows = view.entries.map((entry) => {
      const nameCell =
        entry.kind === "dir"
          ? h(
              "button",
              {
                class: "linklike",
                type: "button",
                onClick: () => {
                  this.currentPath = entry.path;
                  this.currentPage = 1;
                  void this.loadEntries();
                },
              },
              entry.name,
            )
          : entry.kind === "file"
            ? h("a", { href: this.downloadUrl(entry.path) }, entry.name)
            : h("span", {}, `${entry.name}${entry.target ? ` → ${entry.target}` : ""}`);
      const actions = h("td", {});
      if (writable) {
        actions.append(
          h(
            "button",
            {
              class: "btn btn-sm",
              type: "button",
              onClick: () => void this.renameEntry(entry),
            },
            "Rename",
          ),
          " ",
          h(
            "button",
            {
              class: "btn btn-sm",
              type: "button",
              onClick: () => void this.deleteEntry(entry),
            },
            "Delete",
          ),
        );
      }
      return h(
        "tr",
        {},
        h("td", {}, nameCell),
        h("td", {}, entry.kind),
        h("td", {}, entry.kind === "file" ? formatBytes(entry.sizeBytes ?? null) : "—"),
        h(
          "td",
          {},
          entry.modifiedMs ? new Date(entry.modifiedMs).toLocaleString() : "—",
        ),
        actions,
      );
    });
    this.mainHost.append(
      toolbar,
      h(
        "table",
        { class: "table" },
        h(
          "thead",
          {},
          h("tr", {}, h("th", {}, "Name"), h("th", {}, "Type"), h("th", {}, "Size"), h("th", {}, "Modified"), h("th", {}, "")),
        ),
        h("tbody", {}, ...rows),
      ),
      h(
        "div",
        { class: "toolbar" },
        h(
          "button",
          {
            class: "btn btn-sm",
            type: "button",
            onClick: () => {
              if (this.currentPage > 1) {
                this.currentPage -= 1;
                void this.loadEntries();
              }
            },
          },
          "Previous",
        ),
        h("span", { class: "small" }, `Page ${view.page}`),
        h(
          "button",
          {
            class: "btn btn-sm",
            type: "button",
            onClick: () => {
              if (view.page * view.perPage < view.total) {
                this.currentPage += 1;
                void this.loadEntries();
              }
            },
          },
          "Next",
        ),
      ),
    );
    if (view.entries.length === 0) {
      this.mainHost.append(h("p", { class: "muted" }, "Empty directory."));
    }
  }

  private async createFolder(): Promise<void> {
    const name = await promptDialog({
      title: "New folder",
      label: "Folder name",
      placeholder: "e.g. backups",
    });
    if (!name) return;
    try {
      await this.ctx.api.post("/api/admin/files/actions", {
        action: "mkdir",
        rootId: this.currentRootId,
        path: this.currentPath,
        name: name.trim(),
      });
      this.ctx.toast.success("Folder created");
      await this.loadEntries();
    } catch (error) {
      this.ctx.toast.error(`Could not create folder: ${errorMessage(error)}`);
    }
  }

  private async renameEntry(entry: HostEntryView): Promise<void> {
    const name = await promptDialog({
      title: "Rename",
      label: "New name",
      value: entry.name,
    });
    if (!name || name === entry.name) return;
    try {
      await this.ctx.api.post("/api/admin/files/actions", {
        action: "rename",
        rootId: this.currentRootId,
        path: entry.path,
        name: name.trim(),
      });
      this.ctx.toast.success("Renamed");
      await this.loadEntries();
    } catch (error) {
      this.ctx.toast.error(`Could not rename: ${errorMessage(error)}`);
    }
  }

  private async deleteEntry(entry: HostEntryView): Promise<void> {
    const confirmed = await confirmDialog({
      title: "Delete permanently",
      message: `Delete "${entry.name}" permanently? There is no trash for host files yet.`,
      confirmLabel: "Delete",
      danger: true,
    });
    if (!confirmed) return;
    try {
      await this.ctx.api.post("/api/admin/files/actions", {
        action: "delete",
        rootId: this.currentRootId,
        path: entry.path,
        confirm: true,
      });
      this.ctx.toast.success("Deleted");
      await this.loadEntries();
    } catch (error) {
      this.ctx.toast.error(`Could not delete: ${errorMessage(error)}`);
    }
  }

  private async uploadFile(file: File): Promise<void> {
    const url =
      `/api/admin/files/upload?rootId=${encodeURIComponent(this.currentRootId)}` +
      `&path=${encodeURIComponent(this.currentPath)}&name=${encodeURIComponent(file.name)}`;
    try {
      const response = await fetch(url, {
        method: "POST",
        headers: { "X-CSRF-Token": this.ctx.api.getCsrfToken() },
        credentials: "same-origin",
        body: file,
      });
      if (!response.ok) {
        const payload = (await response.json().catch(() => null)) as {
          error?: { message?: string };
        } | null;
        throw new Error(payload?.error?.message ?? `Upload failed (${response.status})`);
      }
      this.ctx.toast.success("Uploaded");
      await this.loadEntries();
    } catch (error) {
      this.ctx.toast.error(`Could not upload: ${errorMessage(error)}`);
    }
  }
}

export const hostFilesApp: AppDefinition = {
  id: "hostfiles",
  name: "Host Files",
  icon: "folder",
  description: "Browse host files as administrator (read-only roots by default)",
  adminOnly: true,
  singleton: true,
  defaultSize: { w: 1020, h: 680 },
  minSize: { w: 380, h: 320 },
  mount(ctx: AppContext) {
    new HostFilesApp(ctx);
  },
};
