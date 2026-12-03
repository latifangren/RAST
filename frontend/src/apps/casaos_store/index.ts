// CasaOS App Store: dedicated Docker Compose app catalog & lifecycle manager
// modeled after CasaOS's App Store, running side-by-side with (and completely
// separate from) RAST's native Package Center (`packages`).

import { AppLifecycle } from "../../components/lifecycle";
import { watchJob } from "../../components/jobs";
import { banner, emptyBlock, renderLoadFailure } from "../../components/states";
import type { AppContext, AppDefinition } from "../../core/app";
import { clear, h } from "../../core/dom";
import { relativeTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { errorMessage, modal } from "../../core/ui";

interface StoreSource {
  id: string;
  name: string;
  url: string;
  kind: string;
  enabled: boolean;
  lastSyncedAt?: number | null;
  lastError: string;
  appCount: number;
  sha256: string;
}

interface StoreCategory {
  name: string;
  font: string;
  description: string;
  appCount: number;
}

interface StoreAppSummary {
  id: string;
  sourceId: string;
  sourceName: string;
  appId: string;
  title: string;
  tagline: string;
  category: string;
  developer: string;
  iconUrl: string;
  thumbnailUrl: string;
  architectures: string[];
  portMap: string;
  scheme: string;
  indexPath: string;
  featured: boolean;
  updatedAt: number;
}

interface StoreAppDetail extends StoreAppSummary {
  description: string;
  author: string;
  screenshots: string[];
  mainService: string;
  composeYaml: string;
}

interface CompatibilityReport {
  status: "supported" | "requires_override" | "unsupported";
  reasons: string[];
  requestedHostNetwork: boolean;
  requestedCaps: string[];
  requestedDevices: string[];
  requestedBindRoots: string[];
}

interface TemplatePort {
  service: string;
  hostPort: string;
  containerPort: string;
  protocol: string;
  description: string;
}

interface TemplateVolume {
  service: string;
  source: string;
  target: string;
  readOnly: boolean;
  kind: string;
  description: string;
}

interface TemplateEnv {
  service: string;
  key: string;
  value: string;
  secret: boolean;
  description: string;
}

interface InstallSchema {
  appId: string;
  mainService: string;
  projectName: string;
  defaultAppdataDir: string;
  ports: TemplatePort[];
  volumes: TemplateVolume[];
  env: TemplateEnv[];
  compatibility: CompatibilityReport;
}

interface PortConflict {
  port: number;
  protocol: string;
  owner: string;
}

interface SchemaResponse {
  schema: InstallSchema;
  portConflicts: PortConflict[];
}

interface CasaInstance {
  id: string;
  managedAppId: string;
  storeAppId?: string | null;
  appId: string;
  title: string;
  iconUrl: string;
  category: string;
  tagline: string;
  sourceName: string;
  projectName: string;
  slug: string;
  appdataDir: string;
  webuiScheme: string;
  webuiPort?: number | null;
  webuiIndex: string;
  status: string;
  lastError: string;
  containers: Array<{ name?: string; state?: string; status?: string; image?: string }>;
  ports: Array<{ hostPort?: number; containerPort?: number; protocol?: string }>;
  envCount: number;
  secretCount: number;
  adoptedFromCasaos: boolean;
  createdAt: number;
  updatedAt: number;
}

interface CasaInstanceConfig {
  id: string;
  managedAppId: string;
  appId: string;
  title: string;
  projectName: string;
  appdataDir: string;
  webuiScheme: string;
  webuiPort?: number | null;
  webuiIndex: string;
  compose: string;
  composeTemplate: string;
  env: Array<{ key: string; secret: boolean; value: string }>;
  overrides: {
    appdataDir?: string;
    projectName?: string;
    approveOverrides?: boolean;
    ports?: Array<{ service: string; containerPort: string; hostPort: string; protocol?: string }>;
    volumes?: Array<{ service: string; target: string; source: string; readOnly?: boolean }>;
    env?: Array<{ service: string; key: string; value: string; secret?: boolean }>;
  };
}

type StoreTab = "catalog" | "installed" | "sources";

function safeHttpUrl(raw: string | undefined | null): string | null {
  if (!raw) return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol === "http:" || parsed.protocol === "https:") {
      return parsed.toString();
    }
  } catch {
    /* ignore */
  }
  return null;
}

function monogramColor(seed: string): string {
  const palette = ["#0284c7", "#0d9488", "#2563eb", "#7c3aed", "#d97706", "#e11d48", "#059669"];
  let hash = 0;
  for (let i = 0; i < seed.length; i++) {
    hash = (hash * 31 + seed.charCodeAt(i)) >>> 0;
  }
  return palette[hash % palette.length] ?? "#0284c7";
}

function appAvatar(title: string, iconUrl?: string, size = 48): HTMLElement {
  const box = h("div", {
    class: "casa-avatar",
    style: `width:${size}px;height:${size}px;`,
  });
  const fallback = () => {
    clear(box);
    const letter = (title.trim()[0] ?? "A").toUpperCase();
    box.style.background = monogramColor(title || "app");
    box.append(h("span", { class: "casa-avatar-letter" }, letter));
  };
  const safe = safeHttpUrl(iconUrl);
  if (safe) {
    const img = document.createElement("img");
    img.src = safe;
    img.alt = title;
    img.loading = "lazy";
    img.referrerPolicy = "no-referrer";
    img.addEventListener("error", fallback, { once: true });
    box.append(img);
  } else {
    fallback();
  }
  return box;
}

function webuiUrlFor(inst: CasaInstance): string | null {
  const port = inst.webuiPort ?? inst.ports.find((p) => p.hostPort)?.hostPort;
  if (!port) return null;
  const scheme = inst.webuiScheme === "https" ? "https" : "http";
  const path = inst.webuiIndex.startsWith("/") ? inst.webuiIndex : `/${inst.webuiIndex}`;
  return `${scheme}://${window.location.hostname}:${port}${path}`;
}

function statusBadgeClass(status: string): string {
  switch (status) {
    case "running":
      return "badge badge-ok";
    case "deploying":
    case "starting":
    case "restarting":
    case "stopping":
      return "badge badge-warn";
    case "error":
      return "badge badge-err";
    default:
      return "badge";
  }
}

class CasaOsStoreView {
  private readonly ctx: AppContext;
  private readonly lifecycle: AppLifecycle;
  private readonly root: HTMLElement;
  private readonly bodyEl: HTMLElement;
  private readonly tabsEl: HTMLElement;
  private readonly syncBtn: HTMLButtonElement;

  private tab: StoreTab = "catalog";
  private sources: StoreSource[] = [];
  private categories: StoreCategory[] = [];
  private featured: StoreAppSummary[] = [];
  private apps: StoreAppSummary[] = [];
  private instances: CasaInstance[] = [];
  private dockerAvailable = true;
  private dockerReason: string | null = null;

  private search = "";
  private selectedCategory = "";
  private selectedSource = "";
  private page = 1;
  private readonly perPage = 36;
  private totalApps = 0;

  private syncing = false;
  private loadingCatalog = true;
  private catalogError: unknown = null;
  private searchTimer = 0;
  private busyInstances = new Set<string>();

  constructor(ctx: AppContext) {
    this.ctx = ctx;
    this.lifecycle = new AppLifecycle(ctx);
    this.root = h("div", { class: "app-shell casa-store-app" });

    this.tabsEl = h("div", { class: "casa-store-tabs" });
    this.syncBtn = h(
      "button",
      {
        class: "btn btn-sm",
        type: "button",
        onClick: () => void this.syncAllSources(),
      },
      iconSvg("refresh", 14),
      "Sync Store",
    ) as HTMLButtonElement;

    const customBtn = h(
      "button",
      {
        class: "btn btn-sm btn-primary",
        type: "button",
        onClick: () => void this.openCustomInstallDialog(),
      },
      iconSvg("plus", 14),
      "Custom Install",
    );

    const header = h(
      "div",
      { class: "casa-store-header" },
      h(
        "div",
        { class: "casa-store-brand" },
        h("div", { class: "casa-store-title" }, "CasaOS App Store"),
        h(
          "div",
          { class: "small muted" },
          "Docker Compose catalog & apps (/DATA/AppData) — separate from RAST App Center",
        ),
      ),
      this.tabsEl,
      h("div", { class: "casa-store-head-actions" }, this.syncBtn, customBtn),
    );

    this.bodyEl = h("div", { class: "casa-store-body" });
    this.root.append(header, this.bodyEl);
    ctx.root.append(this.root);

    this.lifecycle.add(
      ctx.events.on("app.changed", () => {
        void this.loadInstances();
      }),
    );

    ctx.onDispose(() => {
      if (this.searchTimer) window.clearTimeout(this.searchTimer);
    });

    this.renderTabs();
    void this.initialLoad();
  }

  private async initialLoad(): Promise<void> {
    await Promise.all([this.loadMeta(), this.loadInstances(), this.loadCatalog()]);
  }

  private async loadMeta(): Promise<void> {
    try {
      const [sources, categories, featuredPage] = await Promise.all([
        this.ctx.api.get<StoreSource[]>("/api/admin/casa-store/sources"),
        this.ctx.api.get<StoreCategory[]>("/api/admin/casa-store/categories"),
        this.ctx.api.get<{ items: StoreAppSummary[] }>("/api/admin/casa-store/apps?featured=true&perPage=12"),
      ]);
      this.sources = sources;
      this.categories = categories;
      this.featured = featuredPage.items;
      this.renderTabs();
      if (this.tab !== "installed") this.renderBody();
    } catch {
      /* handled by catalog loader */
    }
  }

  private async loadInstances(): Promise<void> {
    try {
      const res = await this.ctx.api.get<{
        items: CasaInstance[];
        docker: { available: boolean; reason?: string | null };
      }>("/api/admin/casa-store/instances");
      this.instances = res.items;
      this.dockerAvailable = res.docker.available;
      this.dockerReason = res.docker.reason ?? null;
      this.renderTabs();
      this.renderBody();
    } catch {
      /* ignore background refresh failure */
    }
  }

  private async loadCatalog(): Promise<void> {
    this.loadingCatalog = true;
    this.catalogError = null;
    this.renderBody();
    try {
      const qs = new URLSearchParams();
      qs.set("page", String(this.page));
      qs.set("perPage", String(this.perPage));
      if (this.search.trim()) qs.set("q", this.search.trim());
      if (this.selectedCategory) qs.set("category", this.selectedCategory);
      if (this.selectedSource) qs.set("sourceId", this.selectedSource);
      const data = await this.ctx.api.get<{
        items: StoreAppSummary[];
        total: number;
      }>(`/api/admin/casa-store/apps?${qs.toString()}`);
      this.apps = data.items;
      this.totalApps = data.total;
    } catch (error) {
      this.catalogError = error;
    } finally {
      this.loadingCatalog = false;
      this.renderBody();
    }
  }

  private setTab(next: StoreTab): void {
    this.tab = next;
    this.renderTabs();
    this.renderBody();
  }

  private renderTabs(): void {
    clear(this.tabsEl);
    const tabs: Array<{ id: StoreTab; label: string }> = [
      { id: "catalog", label: `Catalog (${this.totalApps})` },
      { id: "installed", label: `Installed (${this.instances.length})` },
      { id: "sources", label: `Sources (${this.sources.length})` },
    ];
    for (const item of tabs) {
      this.tabsEl.append(
        h(
          "button",
          {
            type: "button",
            class: `btn btn-sm ${this.tab === item.id ? "btn-primary" : ""}`,
            onClick: () => this.setTab(item.id),
          },
          item.label,
        ),
      );
    }
  }

  private renderBody(): void {
    clear(this.bodyEl);
    if (!this.dockerAvailable && this.dockerReason) {
      this.bodyEl.append(banner("warning", "Docker worker unavailable", this.dockerReason));
    }
    if (this.tab === "catalog") {
      this.renderCatalog();
    } else if (this.tab === "installed") {
      this.renderInstalled();
    } else {
      this.renderSources();
    }
  }

  private instanceForStoreApp(app: StoreAppSummary): CasaInstance | undefined {
    return this.instances.find(
      (inst) => inst.storeAppId === app.id || inst.appId === app.appId,
    );
  }

  private renderCatalog(): void {
    // Featured carousel when browsing unfiltered page 1
    if (
      this.page === 1 &&
      !this.search.trim() &&
      !this.selectedCategory &&
      !this.selectedSource &&
      this.featured.length > 0
    ) {
      const strip = h("div", { class: "casa-featured-strip" });
      for (const app of this.featured) {
        const installed = this.instanceForStoreApp(app);
        const webui = installed ? webuiUrlFor(installed) : null;
        const card = h(
          "div",
          {
            class: "casa-featured-card",
            onClick: () => void this.openStoreAppDialog(app),
          },
          appAvatar(app.title, app.iconUrl, 44),
          h(
            "div",
            { class: "casa-featured-info" },
            h("div", { class: "casa-featured-title" }, app.title),
            h("div", { class: "small muted casa-clamp-2" }, app.tagline || app.category || "CasaOS App"),
          ),
          installed
            ? h(
                "button",
                {
                  type: "button",
                  class: "btn btn-sm",
                  onClick: (e) => {
                    e.stopPropagation();
                    if (webui) window.open(webui, "_blank", "noopener,noreferrer");
                    else this.setTab("installed");
                  },
                },
                webui ? "Open" : "Installed",
              )
            : h(
                "button",
                {
                  type: "button",
                  class: "btn btn-sm btn-primary",
                  onClick: (e) => {
                    e.stopPropagation();
                    void this.openStoreAppDialog(app);
                  },
                },
                "Install",
              ),
        );
        strip.append(card);
      }
      this.bodyEl.append(
        h(
          "section",
          { class: "casa-section" },
          h("div", { class: "casa-section-title" }, "Featured Apps"),
          strip,
        ),
      );
    }

    // Filter toolbar
    const searchInput = h("input", {
      class: "input casa-search-input",
      type: "search",
      value: this.search,
      placeholder: "Search CasaOS apps (Jellyfin, Nextcloud, Immich, AdGuard...)",
      onInput: (e) => {
        this.search = (e.target as HTMLInputElement).value;
        this.page = 1;
        if (this.searchTimer) window.clearTimeout(this.searchTimer);
        this.searchTimer = window.setTimeout(() => void this.loadCatalog(), 220);
      },
    });

    const sourceSelect = h(
      "select",
      {
        class: "input casa-source-select",
        onChange: (e) => {
          this.selectedSource = (e.target as HTMLSelectElement).value;
          this.page = 1;
          void this.loadCatalog();
        },
      },
      h("option", { value: "", selected: this.selectedSource === "" }, "All Sources"),
      ...this.sources.map((src) =>
        h(
          "option",
          { value: src.id, selected: this.selectedSource === src.id },
          `${src.name} (${src.appCount})`,
        ),
      ),
    );

    const catBar = h("div", { class: "casa-cat-bar" });
    catBar.append(
      h(
        "button",
        {
          type: "button",
          class: `casa-cat-pill ${this.selectedCategory === "" ? "is-active" : ""}`,
          onClick: () => {
            this.selectedCategory = "";
            this.page = 1;
            void this.loadCatalog();
          },
        },
        "All",
      ),
    );
    for (const cat of this.categories) {
      catBar.append(
        h(
          "button",
          {
            type: "button",
            class: `casa-cat-pill ${this.selectedCategory === cat.name ? "is-active" : ""}`,
            onClick: () => {
              this.selectedCategory = cat.name;
              this.page = 1;
              void this.loadCatalog();
            },
          },
          `${cat.name} (${cat.appCount})`,
        ),
      );
    }

    this.bodyEl.append(
      h("div", { class: "casa-toolbar" }, searchInput, sourceSelect),
      catBar,
    );

    if (this.catalogError) {
      const failureHost = h("div", {});
      renderLoadFailure(failureHost, this.catalogError, {
        title: "Could not load CasaOS catalog",
        retry: () => void this.loadCatalog(),
      });
      this.bodyEl.append(failureHost);
      return;
    }

    if (this.loadingCatalog && this.apps.length === 0) {
      this.bodyEl.append(emptyBlock("Loading CasaOS catalog..."));
      return;
    }

    if (this.apps.length === 0) {
      const noSynced = this.sources.every((s) => s.appCount === 0);
      const hint = noSynced
        ? "Click 'Sync Store' above to fetch Official, BigBearCasaOS, and LinuxServer catalogs."
        : "Try another search query, category, or store source.";
      const actionBtn = noSynced
        ? h(
            "button",
            {
              type: "button",
              class: "btn btn-sm btn-primary",
              onClick: () => void this.syncAllSources(),
            },
            "Sync Store Now",
          )
        : undefined;
      this.bodyEl.append(
        emptyBlock(noSynced ? "No CasaOS catalog synced yet" : "No matching apps", hint, actionBtn),
      );
      return;
    }

    const grid = h("div", { class: "casa-grid" });
    for (const app of this.apps) {
      const installed = this.instanceForStoreApp(app);
      const webui = installed ? webuiUrlFor(installed) : null;
      const card = h(
        "article",
        {
          class: "casa-card",
          onClick: () => void this.openStoreAppDialog(app),
        },
        h(
          "div",
          { class: "casa-card-top" },
          appAvatar(app.title, app.iconUrl, 48),
          h(
            "div",
            { class: "casa-card-head" },
            h("div", { class: "casa-card-title" }, app.title),
            h(
              "div",
              { class: "casa-card-meta" },
              h("span", { class: "badge" }, app.sourceName),
              app.category ? h("span", { class: "small muted" }, app.category) : null,
            ),
          ),
        ),
        h("p", { class: "casa-card-tagline" }, app.tagline || "Docker Compose application"),
        h(
          "div",
          { class: "casa-card-foot" },
          installed
            ? h(
                "div",
                { class: "row" },
                webui
                  ? h(
                      "button",
                      {
                        type: "button",
                        class: "btn btn-sm btn-primary",
                        onClick: (e) => {
                          e.stopPropagation();
                          window.open(webui, "_blank", "noopener,noreferrer");
                        },
                      },
                      "Open",
                    )
                  : h("span", { class: statusBadgeClass(installed.status) }, installed.status),
                h(
                  "button",
                  {
                    type: "button",
                    class: "btn btn-sm",
                    onClick: (e) => {
                      e.stopPropagation();
                      void this.openInstanceSettingsDialog(installed);
                    },
                  },
                  "Settings",
                ),
              )
            : h(
                "button",
                {
                  type: "button",
                  class: "btn btn-sm btn-primary",
                  onClick: (e) => {
                    e.stopPropagation();
                    void this.openStoreAppDialog(app);
                  },
                },
                "Install",
              ),
        ),
      );
      grid.append(card);
    }
    this.bodyEl.append(grid);

    const totalPages = Math.max(1, Math.ceil(this.totalApps / this.perPage));
    if (totalPages > 1) {
      this.bodyEl.append(
        h(
          "div",
          { class: "casa-pager" },
          h(
            "button",
            {
              type: "button",
              class: "btn btn-sm",
              disabled: this.page <= 1,
              onClick: () => {
                this.page -= 1;
                void this.loadCatalog();
              },
            },
            "Previous",
          ),
          h("span", { class: "small muted" }, `Page ${this.page} of ${totalPages} (${this.totalApps} apps)`),
          h(
            "button",
            {
              type: "button",
              class: "btn btn-sm",
              disabled: this.page >= totalPages,
              onClick: () => {
                this.page += 1;
                void this.loadCatalog();
              },
            },
            "Next",
          ),
        ),
      );
    }
  }

  private renderInstalled(): void {
    if (this.instances.length === 0) {
      this.bodyEl.append(
        emptyBlock(
          "No CasaOS App Store apps installed yet",
          "Install apps from the Catalog tab or via Custom Install.",
          h(
            "button",
            {
              type: "button",
              class: "btn btn-sm btn-primary",
              onClick: () => this.setTab("catalog"),
            },
            "Browse Catalog",
          ),
        ),
      );
      return;
    }

    const list = h("div", { class: "casa-installed-list" });
    for (const inst of this.instances) {
      const busy = this.busyInstances.has(inst.id);
      const running = inst.status === "running";
      const webui = webuiUrlFor(inst);
      const portLabels = inst.ports
        .filter((p) => p.hostPort)
        .map((p) => `${p.hostPort}:${p.containerPort}/${p.protocol ?? "tcp"}`)
        .join(", ");

      const row = h(
        "div",
        { class: "casa-installed-card" },
        h(
          "div",
          { class: "casa-installed-main" },
          appAvatar(inst.title, inst.iconUrl, 44),
          h(
            "div",
            { class: "casa-installed-meta" },
            h(
              "div",
              { class: "casa-installed-title-row" },
              h("strong", {}, inst.title),
              h("span", { class: statusBadgeClass(inst.status) }, inst.status),
              h("span", { class: "badge" }, inst.sourceName),
              inst.adoptedFromCasaos
                ? h("span", { class: "badge" }, "Registered · Managed in CasaOS")
                : null,
            ),
            h(
              "div",
              { class: "small muted" },
              `Project: ${inst.projectName} · Data: ${inst.appdataDir || "—"}`,
            ),
            portLabels
              ? h("div", { class: "small muted" }, `Ports: ${portLabels}`)
              : null,
            inst.lastError
              ? h("div", { class: "small text-err" }, inst.lastError)
              : null,
          ),
        ),
        h(
          "div",
          { class: "casa-installed-actions" },
          webui
            ? h(
                "button",
                {
                  type: "button",
                  class: "btn btn-sm btn-primary",
                  disabled: busy || !running,
                  onClick: () => window.open(webui, "_blank", "noopener,noreferrer"),
                },
                "Open",
              )
            : null,
          inst.adoptedFromCasaos ? null : running
            ? h(
                "button",
                {
                  type: "button",
                  class: "btn btn-sm",
                  disabled: busy,
                  onClick: () => void this.runInstanceAction(inst, "stop"),
                },
                "Stop",
              )
            : h(
                "button",
                {
                  type: "button",
                  class: "btn btn-sm",
                  disabled: busy,
                  onClick: () => void this.runInstanceAction(inst, "start"),
                },
                "Start",
              ),
          inst.adoptedFromCasaos ? null : h(
            "button",
            {
              type: "button",
              class: "btn btn-sm",
              disabled: busy,
              onClick: () => void this.runInstanceAction(inst, "restart"),
            },
            "Restart",
          ),
          h(
            "button",
            {
              type: "button",
              class: "btn btn-sm",
              disabled: busy,
              onClick: () => void this.openInstanceSettingsDialog(inst),
            },
            "Settings",
          ),
          h(
            "button",
            {
              type: "button",
              class: "btn btn-sm",
              onClick: () => void this.openLogsDialog(inst),
            },
            "Logs",
          ),
          h(
            "button",
            {
              type: "button",
              class: inst.adoptedFromCasaos ? "btn btn-sm" : "btn btn-sm btn-danger",
              disabled: busy,
              onClick: () => inst.adoptedFromCasaos
                ? this.confirmDetachInstance(inst)
                : void this.confirmDeleteInstance(inst),
            },
            inst.adoptedFromCasaos ? "Detach from RAST" : "Uninstall",
          ),
        ),
      );
      list.append(row);
    }
    this.bodyEl.append(list);
  }

  private renderSources(): void {
    const nameInput = h("input", {
      class: "input",
      placeholder: "Source name (e.g. My Custom Store)",
    }) as HTMLInputElement;
    const urlInput = h("input", {
      class: "input",
      placeholder: "https://github.com/owner/repo/archive/refs/heads/main.zip",
    }) as HTMLInputElement;

    const addForm = h(
      "form",
      {
        class: "casa-source-form",
        onSubmit: async (e) => {
          e.preventDefault();
          const name = nameInput.value.trim();
          const url = urlInput.value.trim();
          if (!name || !url) return;
          try {
            await this.ctx.api.post("/api/admin/casa-store/sources", { name, url });
            nameInput.value = "";
            urlInput.value = "";
            this.ctx.toast.success(`Added store source '${name}'`);
            await this.loadMeta();
          } catch (error) {
            this.ctx.toast.error(`Cannot add source: ${errorMessage(error)}`);
          }
        },
      },
      nameInput,
      urlInput,
      h("button", { type: "submit", class: "btn btn-sm btn-primary" }, "Add Source"),
    );

    const table = h(
      "table",
      { class: "table" },
      h(
        "thead",
        {},
        h(
          "tr",
          {},
          h("th", {}, "Source"),
          h("th", {}, "URL"),
          h("th", {}, "Apps"),
          h("th", {}, "Last Sync"),
          h("th", {}, "Enabled"),
          h("th", {}, ""),
        ),
      ),
      h(
        "tbody",
        {},
        ...this.sources.map((src) =>
          h(
            "tr",
            {},
            h(
              "td",
              {},
              h("strong", {}, src.name),
              src.lastError ? h("div", { class: "small text-err" }, src.lastError) : null,
            ),
            h("td", { class: "small muted casa-url-cell" }, src.url),
            h("td", {}, String(src.appCount)),
            h(
              "td",
              { class: "small muted" },
              src.lastSyncedAt ? relativeTime(src.lastSyncedAt) : "Never",
            ),
            h(
              "td",
              {},
              h("input", {
                type: "checkbox",
                checked: src.enabled,
                onChange: async (e) => {
                  const enabled = (e.target as HTMLInputElement).checked;
                  try {
                    await this.ctx.api.patch(
                      `/api/admin/casa-store/sources/${encodeURIComponent(src.id)}`,
                      { enabled },
                    );
                    await this.loadMeta();
                  } catch (error) {
                    this.ctx.toast.error(errorMessage(error));
                  }
                },
              }),
            ),
            h(
              "td",
              {},
              h(
                "div",
                { class: "row" },
                h(
                  "button",
                  {
                    type: "button",
                    class: "btn btn-sm",
                    onClick: () => void this.syncSingleSource(src),
                  },
                  "Sync",
                ),
                src.kind === "custom"
                  ? h(
                      "button",
                      {
                        type: "button",
                        class: "btn btn-sm btn-danger",
                        onClick: async () => {
                          try {
                            await this.ctx.api.del(
                              `/api/admin/casa-store/sources/${encodeURIComponent(src.id)}`,
                            );
                            this.ctx.toast.success(`Deleted source '${src.name}'`);
                            await Promise.all([this.loadMeta(), this.loadCatalog()]);
                          } catch (error) {
                            this.ctx.toast.error(errorMessage(error));
                          }
                        },
                      },
                      "Remove",
                    )
                  : null,
              ),
            ),
          ),
        ),
      ),
    );

    this.bodyEl.append(
      h("section", { class: "casa-section" }, h("h3", {}, "Add CasaOS App Store Feed (.zip)"), addForm),
      h("section", { class: "casa-section" }, h("h3", {}, "Configured Catalog Feeds"), table),
    );
  }

  private async syncAllSources(): Promise<void> {
    if (this.syncing) return;
    this.syncing = true;
    this.syncBtn.disabled = true;
    this.syncBtn.classList.add("is-syncing");
    try {
      const results = await this.ctx.api.post<Array<{ name: string; appCount: number; error?: string }>>(
        "/api/admin/casa-store/sync",
      );
      const ok = results.filter((r) => !r.error).reduce((sum, r) => sum + r.appCount, 0);
      const failed = results.filter((r) => r.error);
      if (failed.length > 0) {
        this.ctx.toast.error(`Synced ${ok} apps; ${failed.length} source(s) failed`);
      } else {
        this.ctx.toast.success(`Synced ${ok} CasaOS apps across ${results.length} source(s)`);
      }
      await Promise.all([this.loadMeta(), this.loadCatalog()]);
    } catch (error) {
      this.ctx.toast.error(`Sync failed: ${errorMessage(error)}`);
    } finally {
      this.syncing = false;
      this.syncBtn.disabled = false;
      this.syncBtn.classList.remove("is-syncing");
    }
  }

  private async syncSingleSource(src: StoreSource): Promise<void> {
    try {
      const results = await this.ctx.api.post<Array<{ appCount: number; error?: string }>>(
        `/api/admin/casa-store/sources/${encodeURIComponent(src.id)}/sync`,
      );
      const first = results[0];
      if (first?.error) {
        this.ctx.toast.error(`${src.name}: ${first.error}`);
      } else {
        this.ctx.toast.success(`Synced ${first?.appCount ?? 0} apps from ${src.name}`);
      }
      await Promise.all([this.loadMeta(), this.loadCatalog()]);
    } catch (error) {
      this.ctx.toast.error(`Sync failed: ${errorMessage(error)}`);
    }
  }

  private async openStoreAppDialog(summary: StoreAppSummary): Promise<void> {
    try {
      const [detail, schemaRes] = await Promise.all([
        this.ctx.api.get<StoreAppDetail>(
          `/api/admin/casa-store/apps/${encodeURIComponent(summary.id)}`,
        ),
        this.ctx.api.get<SchemaResponse>(
          `/api/admin/casa-store/apps/${encodeURIComponent(summary.id)}/schema`,
        ),
      ]);
      this.openComposeConfigDialog({
        mode: "install",
        storeApp: detail,
        schema: schemaRes.schema,
        portConflicts: schemaRes.portConflicts,
        initialTitle: detail.title,
        initialCompose: detail.composeYaml,
        initialScheme: detail.scheme || "http",
        initialPort: detail.portMap ? Number(detail.portMap) || undefined : undefined,
        initialIndex: detail.indexPath || "/",
      });
    } catch (error) {
      this.ctx.toast.error(`Could not load app details: ${errorMessage(error)}`);
    }
  }

  private async openCustomInstallDialog(): Promise<void> {
    const starterCompose = [
      "name: my-app",
      "services:",
      "  app:",
      "    image: nginx:alpine",
      "    restart: unless-stopped",
      "    ports:",
      "      - target: 80",
      "        published: 8090",
      "        protocol: tcp",
      "    volumes:",
      "      - type: bind",
      "        source: /DATA/AppData/$AppID/html",
      "        target: /usr/share/nginx/html",
    ].join("\n");

    let initialSchema: SchemaResponse | null = null;
    try {
      initialSchema = await this.ctx.api.post<SchemaResponse>(
        "/api/admin/casa-store/preview-compose",
        { appId: "my-app", compose: starterCompose },
      );
    } catch {
      /* handled inside dialog */
    }

    this.openComposeConfigDialog({
      mode: "custom",
      schema: initialSchema?.schema,
      portConflicts: initialSchema?.portConflicts ?? [],
      initialTitle: "My Custom App",
      initialCompose: starterCompose,
      initialScheme: "http",
      initialIndex: "/",
    });
  }

  private async openInstanceSettingsDialog(inst: CasaInstance): Promise<void> {
    let config: CasaInstanceConfig;
    let schemaRes: SchemaResponse;
    try {
      config = await this.ctx.api.get<CasaInstanceConfig>(
        `/api/admin/casa-store/instances/${encodeURIComponent(inst.id)}/config`,
      );
      if (inst.adoptedFromCasaos) {
        modal({
          title: `Registered configuration — ${inst.title}`,
          within: this.ctx.root,
          body: h(
            "div",
            { class: "casa-modal-body" },
            h("p", {}, "This is a copy from registration, not a live view. Change settings in CasaOS."),
            h("pre", { class: "casa-logs-pre" }, config.composeTemplate || config.compose),
          ),
          actions: [{ label: "Close", onClick: (close) => close() }],
        });
        return;
      }
      const composeSrc = config.composeTemplate || config.compose;
      schemaRes = await this.ctx.api.post<SchemaResponse>(
        "/api/admin/casa-store/preview-compose",
        { appId: config.appId, compose: composeSrc },
      );
    } catch (error) {
      this.ctx.toast.error(`Cannot load instance settings: ${errorMessage(error)}`);
      return;
    }

    this.openComposeConfigDialog({
      mode: "update",
      instance: config,
      schema: schemaRes.schema,
      portConflicts: schemaRes.portConflicts,
      initialTitle: config.title,
      initialCompose: config.composeTemplate || config.compose,
      initialScheme: config.webuiScheme || "http",
      initialPort: config.webuiPort ?? undefined,
      initialIndex: config.webuiIndex || "/",
    });
  }

  private openComposeConfigDialog(opts: {
    mode: "install" | "custom" | "update";
    storeApp?: StoreAppDetail;
    instance?: CasaInstanceConfig;
    schema?: InstallSchema;
    portConflicts: PortConflict[];
    initialTitle: string;
    initialCompose: string;
    initialScheme: string;
    initialPort?: number;
    initialIndex: string;
  }): void {
    let currentSchema = opts.schema;
    let currentConflicts = opts.portConflicts;
    let showYaml = opts.mode === "custom";

    const titleInput = h("input", { class: "input", value: opts.initialTitle }) as HTMLInputElement;
    const projectInput = h("input", {
      class: "input",
      value: opts.instance?.projectName ?? currentSchema?.projectName ?? "",
      disabled: opts.mode === "update",
    }) as HTMLInputElement;
    const appdataInput = h("input", {
      class: "input",
      value: opts.instance?.appdataDir ?? currentSchema?.defaultAppdataDir ?? "/DATA/AppData/custom-app",
    }) as HTMLInputElement;

    const schemeSelect = h(
      "select",
      { class: "input" },
      h("option", { value: "http", selected: opts.initialScheme !== "https" }, "http"),
      h("option", { value: "https", selected: opts.initialScheme === "https" }, "https"),
    ) as HTMLSelectElement;
    const webuiPortInput = h("input", {
      class: "input",
      type: "number",
      placeholder: "e.g. 8080",
      value: opts.initialPort ? String(opts.initialPort) : "",
    }) as HTMLInputElement;
    const webuiIndexInput = h("input", {
      class: "input",
      value: opts.initialIndex || "/",
      placeholder: "/",
    }) as HTMLInputElement;

    const yamlTextarea = h("textarea", {
      class: "input casa-yaml-editor",
      rows: 12,
      spellcheck: false,
    }) as HTMLTextAreaElement;
    yamlTextarea.value = opts.initialCompose;

    let portRows: Array<{ service: string; containerPort: string; protocol: string; input: HTMLInputElement }> = [];
    let volumeRows: Array<{ service: string; target: string; readOnly: boolean; input: HTMLInputElement }> = [];
    let envRows: Array<{ service: string; key: string; secret: boolean; input: HTMLInputElement }> = [];
    let approveCheck: HTMLInputElement | null = null;

    const dynamicBox = h("div", { class: "casa-config-dynamic" });
    const yamlWrap = h("div", { class: "casa-yaml-wrap", hidden: !showYaml });
    const errorBox = h("div", { class: "casa-form-error" });

    const rebuildSchemaSections = () => {
      clear(dynamicBox);
      portRows = [];
      volumeRows = [];
      envRows = [];
      approveCheck = null;

      if (!currentSchema) return;

      const compat = currentSchema.compatibility;
      if (compat.status === "unsupported") {
        dynamicBox.append(
          banner("error", `Unsupported template: ${compat.reasons.join("; ")}`),
        );
      } else if (compat.status === "requires_override") {
        approveCheck = h("input", {
          type: "checkbox",
          checked: opts.instance?.overrides?.approveOverrides ?? true,
        }) as HTMLInputElement;
        dynamicBox.append(
          h(
            "div",
            { class: "casa-compat-warn" },
            banner("warning", "Extended host access requested", compat.reasons.join("; ")),
            h(
              "label",
              { class: "casa-check-label" },
              approveCheck,
              "Approve scoped compatibility policy for this app",
            ),
          ),
        );
      }

      if (currentConflicts.length > 0) {
        const list = currentConflicts.map((c) => `${c.port}/${c.protocol} (${c.owner})`).join(", ");
        dynamicBox.append(
          banner("warning", "Port conflict detected", `${list}. Change host port below.`),
        );
      }

      if (currentSchema.ports.length > 0) {
        const table = h("div", { class: "casa-kv-section" }, h("h4", {}, "Ports"));
        for (const p of currentSchema.ports) {
          const existing = opts.instance?.overrides?.ports?.find(
            (x) => x.service === p.service && x.containerPort === p.containerPort,
          );
          const input = h("input", {
            class: "input",
            value: existing?.hostPort ?? p.hostPort,
            placeholder: "Host port",
          }) as HTMLInputElement;
          portRows.push({
            service: p.service,
            containerPort: p.containerPort,
            protocol: p.protocol,
            input,
          });
          table.append(
            h(
              "div",
              { class: "casa-kv-row" },
              h(
                "div",
                { class: "casa-kv-label" },
                h("strong", {}, `${p.containerPort}/${p.protocol}`),
                p.description ? h("div", { class: "small muted" }, p.description) : null,
              ),
              input,
            ),
          );
        }
        dynamicBox.append(table);
      }

      if (currentSchema.volumes.length > 0) {
        const table = h("div", { class: "casa-kv-section" }, h("h4", {}, "Volumes"));
        for (const v of currentSchema.volumes) {
          const existing = opts.instance?.overrides?.volumes?.find(
            (x) => x.service === v.service && x.target === v.target,
          );
          const input = h("input", {
            class: "input",
            value: existing?.source ?? v.source,
            placeholder: "Host path or volume name",
          }) as HTMLInputElement;
          volumeRows.push({
            service: v.service,
            target: v.target,
            readOnly: v.readOnly,
            input,
          });
          table.append(
            h(
              "div",
              { class: "casa-kv-row" },
              h(
                "div",
                { class: "casa-kv-label" },
                h("strong", {}, v.target),
                h("div", { class: "small muted" }, v.description || `${v.service} (${v.kind})`),
              ),
              input,
            ),
          );
        }
        dynamicBox.append(table);
      }

      if (currentSchema.env.length > 0) {
        const table = h("div", { class: "casa-kv-section" }, h("h4", {}, "Environment"));
        for (const ev of currentSchema.env) {
          const existing = opts.instance?.env?.find((x) => x.key === ev.key);
          const input = h("input", {
            class: "input",
            type: ev.secret ? "password" : "text",
            value: existing ? existing.value : ev.value,
          }) as HTMLInputElement;
          envRows.push({
            service: ev.service,
            key: ev.key,
            secret: ev.secret,
            input,
          });
          table.append(
            h(
              "div",
              { class: "casa-kv-row" },
              h(
                "div",
                { class: "casa-kv-label" },
                h("strong", {}, ev.key),
                ev.description ? h("div", { class: "small muted" }, ev.description) : null,
              ),
              input,
            ),
          );
        }
        dynamicBox.append(table);
      }
    };

    const recheckYaml = async () => {
      clear(errorBox);
      try {
        const res = await this.ctx.api.post<SchemaResponse>(
          "/api/admin/casa-store/preview-compose",
          {
            appId: projectInput.value.trim() || opts.storeApp?.appId || opts.instance?.appId || "custom-app",
            compose: yamlTextarea.value,
          },
        );
        currentSchema = res.schema;
        currentConflicts = res.portConflicts;
        if (opts.mode !== "update" && !projectInput.value.trim()) {
          projectInput.value = res.schema.projectName;
        }
        if (!appdataInput.value.trim()) {
          appdataInput.value = res.schema.defaultAppdataDir;
        }
        rebuildSchemaSections();
      } catch (error) {
        errorBox.append(banner("error", errorMessage(error)));
      }
    };

    yamlWrap.append(
      h(
        "div",
        { class: "row", style: "justify-content:space-between;margin-bottom:6px;" },
        h("span", { class: "small muted" }, "Docker Compose YAML ($AppID, $DATA, $PUID, $PGID, $TZ supported)"),
        h(
          "button",
          {
            type: "button",
            class: "btn btn-sm",
            onClick: () => void recheckYaml(),
          },
          "Preview & Check Ports",
        ),
      ),
      yamlTextarea,
    );

    const toggleYamlBtn = h(
      "button",
      {
        type: "button",
        class: "btn btn-sm",
        onClick: () => {
          showYaml = !showYaml;
          yamlWrap.hidden = !showYaml;
          toggleYamlBtn.textContent = showYaml ? "Hide Compose YAML" : "Edit Compose YAML";
        },
      },
      showYaml ? "Hide Compose YAML" : "Edit Compose YAML",
    );

    const intro = opts.storeApp
      ? h(
          "div",
          { class: "casa-detail-intro" },
          appAvatar(opts.storeApp.title, opts.storeApp.iconUrl, 52),
          h(
            "div",
            {},
            h("div", { class: "casa-detail-sub" }, `${opts.storeApp.sourceName} · ${opts.storeApp.category || "App"} · ${opts.storeApp.developer || "Community"}`),
            h("p", { class: "small muted" }, opts.storeApp.description || opts.storeApp.tagline),
          ),
        )
      : null;

    const baseGrid = h(
      "div",
      { class: "casa-form-grid" },
      h("label", {}, h("span", { class: "small muted" }, "Title"), titleInput),
      h("label", {}, h("span", { class: "small muted" }, "Project Name"), projectInput),
      h("label", { class: "casa-span-2" }, h("span", { class: "small muted" }, "AppData Directory"), appdataInput),
      h("label", {}, h("span", { class: "small muted" }, "WebUI Scheme"), schemeSelect),
      h("label", {}, h("span", { class: "small muted" }, "WebUI Port"), webuiPortInput),
      h("label", {}, h("span", { class: "small muted" }, "WebUI Path"), webuiIndexInput),
    );

    rebuildSchemaSections();

    const body = h(
      "div",
      { class: "casa-modal-body" },
      intro,
      errorBox,
      baseGrid,
      dynamicBox,
      h("div", { class: "row", style: "margin-top:8px;" }, toggleYamlBtn),
      yamlWrap,
    );

    const submitLabel =
      opts.mode === "update" ? "Save & Redeploy" : "Install";

    modal({
      title:
        opts.mode === "update"
          ? `Configure ${opts.initialTitle}`
          : opts.mode === "custom"
            ? "Custom Install (Docker Compose)"
            : `Install ${opts.initialTitle}`,
      wide: true,
      within: this.ctx.root,
      body,
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: submitLabel,
          variant: "primary",
          keepOpen: true,
          onClick: async (close) => {
            clear(errorBox);
            if (currentSchema?.compatibility.status === "unsupported") {
              errorBox.append(banner("error", "This app template cannot be installed because it requires unsupported Docker flags."));
              return;
            }
            const overrides = {
              appdataDir: appdataInput.value.trim() || undefined,
              projectName: projectInput.value.trim() || undefined,
              approveOverrides: approveCheck ? approveCheck.checked : false,
              ports: portRows.map((r) => ({
                service: r.service,
                containerPort: r.containerPort,
                hostPort: r.input.value.trim(),
                protocol: r.protocol,
              })),
              volumes: volumeRows.map((r) => ({
                service: r.service,
                target: r.target,
                source: r.input.value.trim(),
                readOnly: r.readOnly,
              })),
              env: envRows.map((r) => ({
                service: r.service,
                key: r.key,
                value: r.input.value,
                secret: r.secret,
              })),
            };
            const webuiPortNum = Number(webuiPortInput.value.trim());
            const payload = {
              title: titleInput.value.trim() || undefined,
              overrides,
              composeOverride: yamlTextarea.value,
              webuiScheme: schemeSelect.value,
              webuiPort: Number.isFinite(webuiPortNum) && webuiPortNum > 0 ? webuiPortNum : undefined,
              webuiIndex: webuiIndexInput.value.trim() || "/",
            };

            try {
              let res: { jobId?: string | null };
              if (opts.mode === "install" && opts.storeApp) {
                res = await this.ctx.api.post(
                  `/api/admin/casa-store/apps/${encodeURIComponent(opts.storeApp.id)}/install`,
                  { ...payload, start: true },
                );
              } else if (opts.mode === "custom") {
                res = await this.ctx.api.post("/api/admin/casa-store/custom-install", {
                  ...payload,
                  appId: projectInput.value.trim() || "custom-app",
                  compose: yamlTextarea.value,
                  start: true,
                });
              } else if (opts.mode === "update" && opts.instance) {
                res = await this.ctx.api.post(
                  `/api/admin/casa-store/instances/${encodeURIComponent(opts.instance.id)}/update`,
                  { ...payload, redeploy: true },
                );
              } else {
                close();
                return;
              }

              close();
              this.ctx.toast.success(`${opts.mode === "update" ? "Updating" : "Installing"} ${titleInput.value.trim() || "app"}...`);
              await this.loadInstances();
              if (res.jobId) {
                const outcome = await watchJob(this.ctx, this.lifecycle, res.jobId);
                if (outcome.status === "done") {
                  this.ctx.toast.success(`${titleInput.value.trim() || "App"} is ready`);
                } else if (outcome.status === "failed") {
                  this.ctx.toast.error(`Deploy failed: ${outcome.error ?? "unknown error"}`);
                }
                await this.loadInstances();
              }
            } catch (error) {
              errorBox.append(banner("error", errorMessage(error)));
            }
          },
        },
      ],
    });
  }

  private async runInstanceAction(
    inst: CasaInstance,
    action: "start" | "stop" | "restart",
  ): Promise<void> {
    this.busyInstances.add(inst.id);
    this.renderBody();
    try {
      const res = await this.ctx.api.post<{ jobId?: string }>(
        `/api/admin/casa-store/instances/${encodeURIComponent(inst.id)}/${action}`,
      );
      if (res.jobId) {
        const outcome = await watchJob(this.ctx, this.lifecycle, res.jobId);
        if (outcome.status === "failed") {
          this.ctx.toast.error(`${inst.title} ${action} failed: ${outcome.error ?? "error"}`);
        } else if (outcome.status === "done") {
          this.ctx.toast.success(`${inst.title} ${action} completed`);
        }
      }
      await this.loadInstances();
    } catch (error) {
      this.ctx.toast.error(`${inst.title}: ${errorMessage(error)}`);
    } finally {
      this.busyInstances.delete(inst.id);
      this.renderBody();
    }
  }

  private async openLogsDialog(inst: CasaInstance): Promise<void> {
    const pre = h("pre", { class: "casa-logs-pre" }, "Loading logs...");
    modal({
      title: `Logs — ${inst.title} (${inst.projectName})`,
      wide: true,
      within: this.ctx.root,
      body: pre,
      actions: [{ label: "Close", variant: "primary", onClick: (close) => close() }],
    });
    try {
      const res = await this.ctx.api.get<{ lines: Array<{ timestamp?: string; service?: string; message?: string }> }>(
        `/api/apps/${encodeURIComponent(inst.managedAppId)}/logs?tail=200`,
      );
      if (res.lines.length === 0) {
        pre.textContent = "No container log lines yet.";
      } else {
        pre.textContent = res.lines
          .map((l) => `${l.timestamp ? `[${l.timestamp}] ` : ""}${l.service ? `${l.service}: ` : ""}${l.message ?? ""}`)
          .join("\n");
      }
    } catch (error) {
      pre.textContent = `Could not load logs: ${errorMessage(error)}`;
    }
  }

  private confirmDetachInstance(inst: CasaInstance): void {
    modal({
      title: `Detach ${inst.title} from RAST?`,
      within: this.ctx.root,
      body: h("p", {}, "This removes the RAST Store registration only. Containers, volumes, and original CasaOS files stay as they are."),
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: "Detach from RAST",
          onClick: async (close) => {
            close();
            this.busyInstances.add(inst.id);
            this.renderBody();
            try {
              const result = await this.ctx.api.post<{ warnings: string[] }>(
                `/api/admin/casa-store/instances/${encodeURIComponent(inst.id)}/detach`,
                { confirm: true },
              );
              if (result.warnings.length) this.ctx.toast.info(result.warnings.join("; "));
              else this.ctx.toast.success(`${inst.title} detached. Containers and data were not changed.`);
              await this.loadInstances();
            } catch (error) {
              this.ctx.toast.error(errorMessage(error));
            } finally {
              this.busyInstances.delete(inst.id);
              this.renderBody();
            }
          },
        },
      ],
    });
  }

  private async confirmDeleteInstance(inst: CasaInstance): Promise<void> {
    const removeVolumesCheck = h("input", { type: "checkbox" }) as HTMLInputElement;
    const removeAppDataCheck = h("input", { type: "checkbox" }) as HTMLInputElement;
    const body = h(
      "div",
      { class: "casa-modal-body" },
      h(
        "p",
        {},
        `Stop and remove Docker containers for ${inst.title} (${inst.projectName})?`,
      ),
      h(
        "label",
        { class: "casa-check-label" },
        removeVolumesCheck,
        "Also remove Docker named volumes",
      ),
      inst.appdataDir
        ? h(
            "label",
            { class: "casa-check-label" },
            removeAppDataCheck,
            `Also delete AppData directory (${inst.appdataDir})`,
          )
        : null,
    );

    modal({
      title: `Uninstall ${inst.title}`,
      within: this.ctx.root,
      body,
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: "Uninstall",
          variant: "danger",
          onClick: async (close) => {
            close();
            this.busyInstances.add(inst.id);
            this.renderBody();
            try {
              const qs = new URLSearchParams({
                removeVolumes: String(removeVolumesCheck.checked),
                removeAppData: String(removeAppDataCheck.checked),
              });
              const res = await this.ctx.api.del<{ warnings?: string[] }>(
                `/api/admin/casa-store/instances/${encodeURIComponent(inst.id)}?${qs.toString()}`,
              );
              if (res.warnings && res.warnings.length > 0) {
                this.ctx.toast.info(`${inst.title} uninstalled (${res.warnings.join("; ")})`);
              } else {
                this.ctx.toast.success(`${inst.title} uninstalled`);
              }
              await this.loadInstances();
            } catch (error) {
              this.ctx.toast.error(`Uninstall failed: ${errorMessage(error)}`);
            } finally {
              this.busyInstances.delete(inst.id);
              this.renderBody();
            }
          },
        },
      ],
    });
  }
}

export const casaosStoreApp: AppDefinition = {
  id: "casaos_store",
  name: "CasaOS App Store",
  icon: "casaos_store",
  description: "CasaOS Docker Compose catalog, Custom Install, and app lifecycle (admin)",
  adminOnly: true,
  singleton: true,
  defaultSize: { w: 1060, h: 700 },
  minSize: { w: 720, h: 480 },
  mount(ctx: AppContext) {
    new CasaOsStoreView(ctx);
  },
};
