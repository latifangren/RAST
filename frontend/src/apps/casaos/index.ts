// CasaOS Migration: admin-only read-only report (Tahap 5 of the
// host-storage proposal). It shows whether CasaOS is present, which mounts
// belong to CasaOS vs RAST, the installed CasaOS apps under /DATA/AppData
// with a Compose import preview per app, and host-port conflicts.
//
// Nothing here moves, deletes or starts anything: the preview maps a
// Compose file without executing it, and ownership moves only by an
// explicit later step. Environment values are never shown — only names.

import type { AppContext, AppDefinition } from "../../core/app";
import { clear, h } from "../../core/dom";
import { errorMessage } from "../../core/ui";

interface MarkerView {
  path: string;
  exists: boolean;
  isDir: boolean;
}

interface HostPortView {
  host: number;
  container: number;
  protocol: string;
}

interface VolumeView {
  source: string;
  target: string;
  readOnly: boolean;
  kind: string;
}

interface ServiceView {
  name: string;
  image?: string | null;
  containerName?: string | null;
  restart?: string | null;
  networkMode?: string | null;
  privileged: boolean;
  ports: HostPortView[];
  volumes: VolumeView[];
  environment: string[];
  dependsOn: string[];
}

interface MappingView {
  app: string;
  composePath: string;
  services: ServiceView[];
  topVolumes: string[];
  topNetworks: string[];
  notes: string[];
}

interface AppView {
  name: string;
  path: string;
  entries: number;
  compose?: { filename: string; bytes: number } | null;
  mapping?: MappingView | null;
  mappingError?: string | null;
  mappingSkipped: boolean;
}

interface MountView {
  mountPoint: string;
  source: string;
  filesystem: string;
  owner: string;
}

interface ConflictView {
  hostPort: number;
  protocol: string;
  users: string[];
}

interface ReportView {
  detected: boolean;
  markers: MarkerView[];
  appdataPath: string;
  appdataReadable: boolean;
  appdataError?: string | null;
  apps: AppView[];
  mounts: MountView[];
  dataIsMount: boolean;
  dockerAvailable: boolean;
  dockerReason?: string | null;
  portConflicts: ConflictView[];
  generatedAtMs: number;
}

class CasaOsApp {
  private readonly ctx: AppContext;
  private readonly content: HTMLElement;
  private readonly status: HTMLElement;
  private controller: AbortController | null = null;
  private disposed = false;

  constructor(ctx: AppContext) {
    this.ctx = ctx;
    this.content = h("div", { class: "casaos-report" });
    this.status = h("div", { class: "small muted" }, "Loading report…");
    ctx.root.classList.add("casaos-app");
    ctx.root.append(
      h(
        "div",
        { class: "toolbar" },
        h("h2", {}, "CasaOS Migration"),
        h(
          "button",
          {
            class: "btn btn-sm",
            type: "button",
            onClick: () => void this.refresh(),
          },
          "Refresh",
        ),
      ),
      this.status,
      this.content,
    );
    ctx.onDispose(() => {
      this.disposed = true;
      this.controller?.abort();
    });
    void this.refresh();
  }

  private async refresh(): Promise<void> {
    this.controller?.abort();
    const controller = new AbortController();
    this.controller = controller;
    this.status.textContent = "Loading report…";
    try {
      const report = await this.ctx.api.get<ReportView>("/api/admin/storage/casaos", undefined, {
        signal: controller.signal,
      });
      if (this.disposed || controller.signal.aborted) return;
      this.render(report);
      this.status.textContent = `Report from ${new Date(report.generatedAtMs).toLocaleString()}. Read-only: nothing here moves, deletes or starts anything.`;
    } catch (error) {
      if (this.disposed || controller.signal.aborted) return;
      this.status.textContent = "";
      clear(this.content);
      this.content.append(
        h("div", { class: "banner banner-error" }, `Could not load report: ${errorMessage(error)}`),
      );
    }
  }

  private render(report: ReportView): void {
    clear(this.content);
    const detection = report.detected
      ? `CasaOS detected — AppData at ${report.appdataPath} is readable.`
      : "CasaOS not detected on this server (no /DATA/AppData directory).";
    this.content.append(
      h("p", {}, detection),
      h(
        "p",
        { class: "small muted" },
        report.dataIsMount
          ? "/DATA is a mountpoint of its own."
          : "/DATA is a directory on the root filesystem, not a mountpoint of its own — the report reads the mount table instead of guessing from the name.",
      ),
      h(
        "p",
        { class: "small muted" },
        report.dockerAvailable
          ? "Docker worker is on — Compose files are mapped through it."
          : `Docker worker is off (${report.dockerReason ?? "unavailable"}) — Compose mapping is skipped, detection and mount ownership still work.`,
      ),
    );

    if (report.portConflicts.length > 0) {
      this.content.append(
        h("h3", {}, "Port conflicts"),
        h(
          "table",
          { class: "table" },
          h("thead", {}, h("tr", {}, h("th", {}, "Host port"), h("th", {}, "Used by"))),
          h(
            "tbody",
            {},
            ...report.portConflicts.map((conflict) =>
              h(
                "tr",
                {},
                h("td", {}, `${conflict.hostPort}/${conflict.protocol}`),
                h("td", {}, conflict.users.join(", ")),
              ),
            ),
          ),
        ),
      );
    }

    this.content.append(
      h("h3", {}, "Mounts"),
      h(
        "table",
        { class: "table" },
        h(
          "thead",
          {},
          h("tr", {}, h("th", {}, "Mount point"), h("th", {}, "Source"), h("th", {}, "Filesystem"), h("th", {}, "Owner")),
        ),
        h(
          "tbody",
          {},
          ...report.mounts.map((mount) =>
            h(
              "tr",
              {},
              h("td", {}, mount.mountPoint),
              h("td", {}, mount.source),
              h("td", {}, mount.filesystem),
              h("td", {}, mount.owner),
            ),
          ),
        ),
      ),
    );

    if (!report.appdataReadable) {
      this.content.append(
        h("p", { class: "muted" }, report.appdataError ?? "AppData is not readable."),
      );
      return;
    }
    this.content.append(
      h("h3", {}, `CasaOS apps (${report.apps.length})`),
      h(
        "table",
        { class: "table" },
        h(
          "thead",
          {},
          h("tr", {}, h("th", {}, "App"), h("th", {}, "Compose file"), h("th", {}, "Mapping"), h("th", {}, "")),
        ),
        h(
          "tbody",
          {},
          ...report.apps.map((app) => this.appRow(app)),
        ),
      ),
    );
    if (report.apps.length === 0) {
      this.content.append(h("p", { class: "muted" }, "No CasaOS apps installed under /DATA/AppData."));
    }
  }

  private appRow(app: AppView): HTMLElement {
    const mappingState = !app.compose
      ? "no Compose file"
      : app.mapping
        ? `${app.mapping.services.length} service(s) mapped`
        : app.mappingSkipped
          ? "skipped (Docker worker off)"
          : app.mappingError ?? "not mapped";
    const row = h(
      "tr",
      {},
      h("td", {}, app.name),
      h("td", {}, app.compose ? `${app.compose.filename} (${app.compose.bytes} B)` : "—"),
      h("td", {}, mappingState),
      h(
        "td",
        {},
        app.compose
          ? h(
              "button",
              {
                class: "btn btn-sm",
                type: "button",
                onClick: () => void this.showPreview(app, row),
              },
              "Preview import",
            )
          : h("span", {}, ""),
      ),
    );
    return row;
  }

  private async showPreview(app: AppView, row: HTMLElement): Promise<void> {
    try {
      const mapping = await this.ctx.api.get<MappingView>(
        `/api/admin/storage/casaos/apps/${encodeURIComponent(app.name)}`,
      );
      const detail = h(
        "tr",
        {},
        h(
          "td",
          { colspan: 4 },
          h("p", { class: "small muted" }, `Compose file: ${mapping.composePath}. Environment values are never shown — only names.`),
          ...mapping.notes.map((note) => h("p", { class: "small" }, `Note: ${note}`)),
          ...mapping.services.map((service) =>
            h(
              "div",
              { class: "small" },
              h("strong", {}, service.name),
              h("span", {}, service.image ? ` — ${service.image}` : " — no image (builds locally)"),
              service.privileged ? h("span", {}, " — privileged") : h("span", {}, ""),
              service.networkMode ? h("span", {}, ` — network: ${service.networkMode}`) : h("span", {}, ""),
              service.ports.length > 0
                ? h("div", {}, `Ports: ${service.ports.map((port) => `${port.host}→${port.container}/${port.protocol}`).join(", ")}`)
                : h("div", {}, "Ports: none published"),
              service.volumes.length > 0
                ? h(
                    "div",
                    {},
                    `Volumes: ${service.volumes.map((volume) => `${volume.source || "(tmpfs)"} → ${volume.target}${volume.readOnly ? " (ro)" : ""}`).join(", ")}`,
                  )
                : h("div", {}, "Volumes: none"),
              service.environment.length > 0
                ? h("div", {}, `Environment names: ${service.environment.join(", ")}`)
                : h("div", {}, "Environment: none"),
            ),
          ),
        ),
      );
      row.after(detail);
    } catch (error) {
      row.after(
        h(
          "tr",
          {},
          h("td", { colspan: 4 }, h("div", { class: "banner banner-error" }, `Could not load preview: ${errorMessage(error)}`)),
        ),
      );
    }
  }
}

export const casaOsApp: AppDefinition = {
  id: "casaos",
  name: "CasaOS Migration",
  icon: "layers",
  description: "CasaOS coexistence report and Compose import preview (admin)",
  adminOnly: true,
  singleton: true,
  defaultSize: { w: 1020, h: 680 },
  minSize: { w: 380, h: 320 },
  mount(ctx: AppContext) {
    new CasaOsApp(ctx);
  },
};
