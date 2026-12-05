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
import { confirmDialog, errorMessage, promptDialog } from "../../core/ui";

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
  nativeAdoptionSource?: boolean;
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

interface ImportView {
  id: string;
  app: string;
  slug: string;
  composePath: string;
  autostartState: string;
}

interface GateView {
  id: string;
  label: string;
  satisfied: boolean;
  detail: string;
}

interface ReadinessView {
  ready: boolean;
  gates: GateView[];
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
  imports: ImportView[];
  adoptedMounts: string[];
}

interface CasaSmbPreview {
  configPath: string;
  readable: boolean;
  error?: string | null;
  includeMode: string;
  migrationIsOptIn: boolean;
  writesConfig: boolean;
  shares: Array<{
    shareName: string;
    path: string;
    readOnly: boolean;
    guestOk: boolean;
    forceUser?: string | null;
    safePath: boolean;
    warnings: string[];
  }>;
}

interface HostRootItem {
  id: string;
  label: string;
  kind: string;
  path: string;
  mode: string;
  status: string;
}

interface SmbSharesListResponse {
  shares: Array<{
    id: string;
    shareName: string;
    resolvedPath: string;
  }>;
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
      const [readiness, smbPreview, hostRoots, smbShares] = await Promise.all([
        this.ctx.api
          .get<ReadinessView>("/api/admin/storage/casaos/removal-readiness", undefined, {
            signal: controller.signal,
          })
          .catch(() => null),
        this.ctx.api
          .get<CasaSmbPreview>("/api/admin/storage/casaos/smb-preview", undefined, {
            signal: controller.signal,
          })
          .catch(() => null),
        this.ctx.api
          .get<HostRootItem[]>("/api/admin/files/roots", undefined, {
            signal: controller.signal,
          })
          .catch(() => [] as HostRootItem[]),
        this.ctx.api
          .get<SmbSharesListResponse>("/api/admin/smb/shares", undefined, {
            signal: controller.signal,
          })
          .catch(() => ({ shares: [] })),
      ]);
      if (this.disposed || controller.signal.aborted) return;
      this.render(report, readiness, smbPreview, hostRoots, smbShares.shares);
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

  private render(
    report: ReportView,
    readiness: ReadinessView | null,
    smbPreview: CasaSmbPreview | null,
    hostRoots: HostRootItem[],
    smbShares: SmbSharesListResponse["shares"],
  ): void {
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
        "p",
        { class: "small muted" },
        "Adopting a CasaOS-owned mount records it as a RAST managed mount — no mount command runs; the mount is already there. /DATA itself is never adoptable.",
      ),
      h(
        "table",
        { class: "table" },
        h(
          "thead",
          {},
          h("tr", {}, h("th", {}, "Mount point"), h("th", {}, "Source"), h("th", {}, "Filesystem"), h("th", {}, "Owner"), h("th", {}, "")),
        ),
        h(
          "tbody",
          {},
          ...report.mounts.map((mount) => this.mountRow(mount, report.adoptedMounts)),
        ),
      ),
    );

    if (report.imports.length > 0) {
      this.content.append(
        h("h3", {}, `Imported apps (${report.imports.length})`),
        h(
          "p",
          { class: "small muted" },
          "Metadata records only — importing never starts a container. Autostart handover records that the autostart decision moved to RAST; RAST has no autostart engine, so nothing starts or stops.",
        ),
        h(
          "table",
          { class: "table" },
          h(
            "thead",
            {},
            h("tr", {}, h("th", {}, "App"), h("th", {}, "Slug"), h("th", {}, "Autostart"), h("th", {}, "")),
          ),
          h(
            "tbody",
            {},
            ...report.imports.map((imp) => this.importRow(imp)),
          ),
        ),
      );
    }

    if (readiness) {
      this.content.append(
        h("h3", {}, "Remove CasaOS"),
        h(
          "p",
          { class: "small muted" },
          readiness.ready
            ? "All gates pass — but the removal step itself is not implemented yet, so removal still refuses."
            : "CasaOS cannot be removed yet. Every gate below must pass first, and the removal step itself is still pending.",
        ),
        h(
          "table",
          { class: "table" },
          h(
            "thead",
            {},
            h("tr", {}, h("th", {}, "Gate"), h("th", {}, "Status"), h("th", {}, "Detail")),
          ),
          h(
            "tbody",
            {},
            ...readiness.gates.map((gate) =>
              h(
                "tr",
                {},
                h("td", {}, gate.label),
                h("td", {}, gate.satisfied ? "Pass" : "Blocked"),
                h("td", {}, gate.detail),
              ),
            ),
          ),
        ),
        h(
          "button",
          {
            class: "btn btn-sm btn-danger",
            type: "button",
            disabled: !readiness.ready,
            onClick: () => void this.removeCasaOs(),
          },
          "Remove CasaOS",
        ),
      );
    }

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
          ...report.apps.map((app) => this.appRow(app, report.imports)),
        ),
      ),
    );
    if (report.apps.length === 0) {
      this.content.append(h("p", { class: "muted" }, "No CasaOS apps installed under /DATA/AppData."));
    }

    this.content.append(
      h("h3", {}, "CasaOS SMB Migration Preview"),
      h(
        "p",
        { class: "small muted" },
        "Read-only preview of /etc/samba/smb.casa.conf. Opt-in import stages a disabled least-privilege draft in RAST without touching smb.casa.conf.",
      ),
      !smbPreview
        ? h("p", { class: "muted" }, "SMB preview endpoint is unavailable.")
        : !smbPreview.readable
          ? h("p", { class: "muted" }, smbPreview.error ?? "CasaOS SMB config was not found.")
          : smbPreview.shares.length === 0
            ? h("p", { class: "muted" }, "No CasaOS SMB shares found.")
            : h(
                "table",
                { class: "table" },
                h(
                  "thead",
                  {},
                  h(
                    "tr",
                    {},
                    h("th", {}, "Share"),
                    h("th", {}, "Path"),
                    h("th", {}, "Settings"),
                    h("th", {}, "Warnings"),
                    h("th", {}, ""),
                  ),
                ),
                h(
                  "tbody",
                  {},
                  ...smbPreview.shares.map((share) => {
                    const matchingRoot = hostRoots.find(
                      (r) =>
                        r.kind === "registered" &&
                        r.status === "ok" &&
                        (share.path === r.path || share.path.startsWith(`${r.path.replace(/\/+$/, "")}/`)),
                    );
                    const alreadyImported = smbShares.some(
                      (s) =>
                        s.shareName.toLowerCase() === share.shareName.toLowerCase() ||
                        s.resolvedPath === share.path,
                    );
                    return h(
                      "tr",
                      {},
                      h("td", {}, `[${share.shareName}]`),
                      h("td", {}, h("code", {}, share.path)),
                      h(
                        "td",
                        {},
                        `${share.readOnly ? "read-only" : "read/write"}; ${share.guestOk ? "guest allowed" : "authenticated"}`,
                        share.forceUser ? h("div", { class: "small muted" }, `force user: ${share.forceUser}`) : null,
                      ),
                      h(
                        "td",
                        {},
                        share.safePath && share.warnings.length === 0
                          ? h("span", { class: "badge ok" }, "Review required")
                          : h("span", { class: "badge warn" }, share.warnings.join("; ") || "Unsafe path"),
                      ),
                      h(
                        "td",
                        {},
                        alreadyImported
                          ? h("span", { class: "small faint" }, "in RAST SMB")
                          : !share.safePath
                            ? h("span", { class: "small muted" }, "Unsafe path")
                            : !matchingRoot
                              ? h("span", { class: "small muted" }, "Register host root first")
                              : h(
                                  "button",
                                  {
                                    class: "btn btn-sm",
                                    type: "button",
                                    onClick: () =>
                                      void this.importCasaSmbShare(share.shareName, share.path, matchingRoot),
                                  },
                                  "Stage Draft",
                                ),
                      ),
                    );
                  }),
                ),
              ),
    );
  }

  private mountRow(mount: MountView, adoptedMounts: string[]): HTMLElement {
    const adopted = adoptedMounts.includes(mount.mountPoint);
    const adoptable = mount.owner === "casaos" && mount.mountPoint !== "/DATA" && !adopted;
    return h(
      "tr",
      {},
      h("td", {}, mount.mountPoint),
      h("td", {}, mount.source),
      h("td", {}, mount.filesystem),
      h("td", {}, adopted ? "rast (adopted)" : mount.owner),
      h(
        "td",
        {},
        adopted
          ? h("span", { class: "small faint" }, "adopted")
          : adoptable
            ? h(
                "button",
                {
                  class: "btn btn-sm",
                  type: "button",
                  onClick: () => void this.adoptMount(mount.mountPoint),
                },
                "Adopt",
              )
            : h("span", {}, ""),
      ),
    );
  }

  private importRow(imp: ImportView): HTMLElement {
    const handedOver = imp.autostartState === "handed_over";
    return h(
      "tr",
      {},
      h("td", {}, imp.app),
      h("td", {}, imp.slug),
      h("td", {}, handedOver ? "RAST (handed over)" : "CasaOS"),
      h(
        "td",
        {},
        h(
          "div",
          { class: "row" },
          handedOver
            ? h(
                "button",
                {
                  class: "btn btn-sm",
                  type: "button",
                  onClick: () => void this.revertAutostart(imp),
                },
                "Hand back",
              )
            : h(
                "button",
                {
                  class: "btn btn-sm",
                  type: "button",
                  onClick: () => void this.handoverAutostart(imp),
                },
                "Hand over autostart",
              ),
          h(
            "button",
            {
              class: "btn btn-sm btn-danger",
              type: "button",
              onClick: () => void this.deleteImport(imp),
            },
            "Delete",
          ),
        ),
      ),
    );
  }

  private async adoptMount(mountPoint: string): Promise<void> {
    const ok = await confirmDialog({
      title: "Adopt CasaOS mount",
      message: `Record ${mountPoint} as a RAST managed mount? No mount command runs — the mount is already there, and RAST only takes over its desired state from now on.`,
      confirmLabel: "Adopt",
      session: this.ctx.dialog("casaos-adopt", { mountPoint }),
    });
    if (!ok) return;
    try {
      await this.ctx.api.post("/api/admin/storage/casaos/mounts/adopt", { mountPoint });
      this.ctx.toast.success(`Mount ${mountPoint} adopted`);
      await this.refresh();
    } catch (error) {
      this.ctx.toast.error(`Could not adopt mount: ${errorMessage(error)}`);
    }
  }

  private async importCasaSmbShare(
    casaShareName: string,
    sharePath: string,
    root: HostRootItem,
  ): Promise<void> {
    const rawUsers = await promptDialog({
      title: `Stage SMB draft for [${casaShareName}]`,
      label: `Enter comma-separated Unix usernames for valid users (path ${sharePath} under ${root.label}). The share is saved disabled (enabled: false) and /etc/samba/smb.casa.conf is not modified.`,
      placeholder: "ubuntu",
      confirmLabel: "Stage draft",
      validate: (value) => {
        const users = value
          .split(",")
          .map((s) => s.trim())
          .filter(Boolean);
        return users.length === 0 ? "Provide at least one valid user." : null;
      },
      session: this.ctx.dialog("casaos-smb-import", { casaShareName }),
    });
    if (rawUsers === null) return;
    const validUsers = rawUsers
      .split(",")
      .map((s) => s.trim())
      .filter(Boolean);
    try {
      await this.ctx.api.post("/api/admin/storage/casaos/smb-import", {
        casaShareName,
        hostRootId: root.id,
        validUsers,
        guestOk: false,
        enabled: false,
      });
      this.ctx.toast.success(
        `Staged [${casaShareName}] as a disabled RAST SMB draft (smb.casa.conf untouched)`,
      );
      await this.refresh();
    } catch (error) {
      this.ctx.toast.error(`Could not stage SMB share: ${errorMessage(error)}`);
    }
  }

  private async importApp(app: AppView): Promise<void> {
    try {
          await this.ctx.api.post(`/api/admin/storage/casaos/apps/${encodeURIComponent(app.name)}/adopt`);
          this.ctx.toast.success(`CasaOS app ${app.name} recorded as metadata; CasaOS still manages its containers`);
      await this.refresh();
    } catch (error) {
      this.ctx.toast.error(`Could not import app: ${errorMessage(error)}`);
    }
  }

  private async handoverAutostart(imp: ImportView): Promise<void> {
    const ok = await confirmDialog({
      title: "Hand over autostart",
      message: `Record that autostart for ${imp.app} moved from CasaOS to RAST? Confirm that CasaOS autostart for this app is off. No container is started or stopped by this.`,
      confirmLabel: "Hand over",
      session: this.ctx.dialog("casaos-handover", { importId: imp.id }),
    });
    if (!ok) return;
    try {
      await this.ctx.api.post(
        `/api/admin/storage/casaos/imports/${encodeURIComponent(imp.id)}/handover-autostart`,
        { confirm: true },
      );
      this.ctx.toast.success(`Autostart for ${imp.app} handed over to RAST`);
      await this.refresh();
    } catch (error) {
      this.ctx.toast.error(`Could not hand over autostart: ${errorMessage(error)}`);
    }
  }

  private async revertAutostart(imp: ImportView): Promise<void> {
    const ok = await confirmDialog({
      title: "Hand autostart back",
      message: `Hand the autostart decision for ${imp.app} back to CasaOS? No container is started or stopped by this.`,
      confirmLabel: "Hand back",
      session: this.ctx.dialog("casaos-revert", { importId: imp.id }),
    });
    if (!ok) return;
    try {
      await this.ctx.api.post(
        `/api/admin/storage/casaos/imports/${encodeURIComponent(imp.id)}/revert-autostart`,
        { confirm: true },
      );
      this.ctx.toast.success(`Autostart for ${imp.app} handed back to CasaOS`);
      await this.refresh();
    } catch (error) {
      this.ctx.toast.error(`Could not hand back autostart: ${errorMessage(error)}`);
    }
  }

  private async deleteImport(imp: ImportView): Promise<void> {
    const ok = await confirmDialog({
      title: "Delete import record",
      message: `Delete the metadata record for ${imp.app}? Nothing running is touched.`,
      confirmLabel: "Delete",
      danger: true,
      session: this.ctx.dialog("casaos-import-delete", { importId: imp.id }),
    });
    if (!ok) return;
    try {
      await this.ctx.api.del(`/api/admin/storage/casaos/imports/${encodeURIComponent(imp.id)}`);
      this.ctx.toast.success(`Import record for ${imp.app} deleted`);
      await this.refresh();
    } catch (error) {
      this.ctx.toast.error(`Could not delete import: ${errorMessage(error)}`);
    }
  }

  private async removeCasaOs(): Promise<void> {
    const ok = await confirmDialog({
      title: "Remove CasaOS",
      message: "This is the final, destructive step of the migration. It is gated: the request is refused unless every readiness gate passes and the removal is confirmed here.",
      confirmLabel: "Remove CasaOS",
      danger: true,
      requireTyped: "casaos",
      session: this.ctx.dialog("casaos-remove", {}),
    });
    if (!ok) return;
    try {
      await this.ctx.api.post("/api/admin/storage/casaos/remove", {
        confirm: true,
        typed: "casaos",
      });
      this.ctx.toast.success("CasaOS removed");
      await this.refresh();
    } catch (error) {
      this.ctx.toast.error(`CasaOS removal refused: ${errorMessage(error)}`);
    }
  }

  private appRow(app: AppView, imports: ImportView[]): HTMLElement {
    const mappingState = !app.compose
      ? app.nativeAdoptionSource ? "native CasaOS Compose (adoption only)" : "no Compose file"
      : app.mapping
        ? `${app.mapping.services.length} service(s) mapped`
        : app.mappingSkipped
          ? "skipped (Docker worker off)"
          : app.mappingError ?? "not mapped";
    const imported = imports.some((imp) => imp.app === app.name);
    const row = h(
      "tr",
      {},
      h("td", {}, app.name),
      h("td", {}, app.compose ? `${app.compose.filename} (${app.compose.bytes} B)` : "—"),
      h("td", {}, mappingState),
      h(
        "td",
        {},
        h(
          "div",
          { class: "row" },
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
          h("button", {
            class: "btn btn-sm",
            type: "button",
            title: "Only a WebUI link; no Compose import, mounts or container verification",
            onClick: () => this.ctx.openApp("app-shortcuts", { name: app.name }),
          }, "Add shortcut"),
          app.compose || app.nativeAdoptionSource
            ? h("button", {
                class: "btn btn-sm",
                type: "button",
                onClick: () => void this.adoptToStore(app),
              }, "Adopt to Store")
            : null,
          app.compose && !imported
            ? h(
                "button",
                {
                  class: "btn btn-sm",
                  type: "button",
                  onClick: () => void this.importApp(app),
                },
                "Adopt metadata",
              )
            : imported
              ? h("span", { class: "small faint" }, "imported")
              : h("span", {}, ""),
        ),
      ),
    );
    return row;
  }

  private async adoptToStore(app: AppView): Promise<void> {
    const endpoint = `/api/admin/casa-store/adopt/${encodeURIComponent(app.name)}`;
    try {
      const plan = await this.ctx.api.get<{
        projectName: string;
        appdataDir: string;
        alreadyAdopted: boolean;
        verifiedContainerCount: number | null;
        matchedStoreApp: { title: string } | null;
        envKeys: string[];
        compatibility: { status: string; reasons: string[] };
      }>(`${endpoint}/plan`);
      if (plan.alreadyAdopted) {
        this.ctx.toast.info("This app is already managed by RAST Store");
        return;
      }
      const requiresOverride = plan.compatibility.status === "requires_override";
      const ok = await confirmDialog({
        title: "Adopt into RAST Store",
        message: [
          `App: ${plan.matchedStoreApp?.title ?? app.name}`,
          `Compose project: ${plan.projectName}`,
          `Docker containers matching the source: ${plan.verifiedContainerCount ?? 0}`,
          `Existing data: ${plan.appdataDir}`,
          `${plan.envKeys.length} environment value(s) will be encrypted in RAST storage.`,
          "This registers the app without starting, stopping, or recreating containers. Original files and data are not modified.",
          "Continue to manage the app in CasaOS. RAST Store registration does not transfer control.",
          ...(requiresOverride ? ["Explicit policy override approval is required:", ...plan.compatibility.reasons] : []),
        ].join("\n"),
        confirmLabel: requiresOverride ? "Approve policy & adopt" : "Adopt to Store",
        danger: requiresOverride,
        session: this.ctx.dialog("casaos-adopt-store", { app: app.name }),
      });
      if (!ok) return;
      await this.ctx.api.post(endpoint, { confirm: true, approveOverrides: requiresOverride });
      this.ctx.toast.success(`${app.name} registered in RAST Store; containers were not restarted`);
      await this.refresh();
    } catch (error) {
      this.ctx.toast.error(`Store adoption refused: ${errorMessage(error)}`);
    }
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
