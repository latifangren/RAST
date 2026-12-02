// Storage Manager: admin-only inventory of host disks, filesystems and
// mounts (Tahap 0-3 of the host-storage proposal). Tahap 3 adds mount and
// unmount of existing filesystems as jobs, through the privileged storage
// helper; the helper must be on (`sudo rast storage enable`) for those
// buttons to work. Nothing here formats or partitions a disk.

import type { AppContext, AppDefinition } from "../../core/app";
import { clear, h } from "../../core/dom";
import { formatBytes, formatPercent } from "../../core/format";
import { confirmDialog, errorMessage, modal } from "../../core/ui";

interface PartitionView {
  name: string;
  path: string;
  sizeBytes: number;
  filesystem?: string | null;
  uuid?: string | null;
  partUuid?: string | null;
  mountPoint?: string | null;
}

interface DeviceView {
  name: string;
  path: string;
  model?: string | null;
  vendor?: string | null;
  sizeBytes: number;
  removable: boolean;
  readonly: boolean;
  serial?: string | null;
  wwn?: string | null;
  partitions: PartitionView[];
}

interface MountView {
  source: string;
  mountPoint: string;
  filesystem: string;
  options: string;
  readonly: boolean;
  pseudo: boolean;
  totalBytes?: number | null;
  availableBytes?: number | null;
}

interface InventoryView {
  devices: DeviceView[];
  mounts: MountView[];
  rast: {
    dataDir: string;
    storageDir: string;
    dataTotalBytes?: number | null;
    dataAvailableBytes?: number | null;
    storageTotalBytes?: number | null;
    storageAvailableBytes?: number | null;
  };
  collectedAtMs: number;
}

interface ManagedMountView {
  id: string;
  filesystemUuid?: string | null;
  partitionUuid?: string | null;
  deviceWwn?: string | null;
  lastDevicePath?: string | null;
  mountPoint: string;
  filesystemType: string;
  mountOptions: string;
  desiredState: string;
  lastError?: string | null;
}

interface MountsView {
  desired: ManagedMountView[];
  observed: MountView[];
  helper: { available: boolean };
}

interface OperationView {
  id: string;
  operation: string;
  targetIdentity: string;
  state: string;
  resultCode?: string | null;
  safeError?: string | null;
}

function usageBar(used: number, total: number): HTMLElement {
  const pct = total > 0 ? Math.min(100, (used / total) * 100) : 0;
  const bar = h("div", { class: "usage-bar" });
  bar.appendChild(
    h("div", { class: "usage-bar-fill", style: `width: ${pct.toFixed(1)}%` }),
  );
  return bar;
}

function capacityCell(total?: number | null, available?: number | null): HTMLElement {
  if (total === undefined || total === null) return h("td", {}, "—");
  const used = total - (available ?? 0);
  return h(
    "td",
    {},
    h("div", {}, `${formatBytes(available ?? 0)} free of ${formatBytes(total)}`),
    h("div", { class: "small muted" }, `${formatPercent(total > 0 ? (used / total) * 100 : 0)} used`),
    usageBar(used, total),
  );
}

/// Default mountpoint suggestion for a partition: `/mnt/<device-name>`.
function suggestedMountPoint(partition: PartitionView): string {
  const name = partition.path.replace(/^\/dev\//, "").replace(/[^A-Za-z0-9._-]+/g, "-");
  return `/mnt/${name || "data"}`;
}

class StorageManagerApp {
  private readonly ctx: AppContext;
  private readonly content: HTMLElement;
  private readonly status: HTMLElement;
  private readonly operationBanner: HTMLElement;
  private controller: AbortController | null = null;
  private disposed = false;
  private pollTimer: number | null = null;

  constructor(ctx: AppContext) {
    this.ctx = ctx;
    this.content = h("div", { class: "storage-manager" });
    this.status = h("div", { class: "small muted" }, "Loading inventory…");
    this.operationBanner = h("div", { class: "small" });
    ctx.root.classList.add("storage-app");
    ctx.root.append(
      h(
        "div",
        { class: "toolbar" },
        h("h2", {}, "Storage Manager"),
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
      this.operationBanner,
      this.content,
    );
    ctx.onDispose(() => {
      this.disposed = true;
      this.controller?.abort();
      this.stopPolling();
    });
    void this.refresh();
  }

  private stopPolling(): void {
    if (this.pollTimer !== null) {
      window.clearInterval(this.pollTimer);
      this.pollTimer = null;
    }
  }

  private async refresh(): Promise<void> {
    this.controller?.abort();
    const controller = new AbortController();
    this.controller = controller;
    this.status.textContent = "Loading inventory…";
    try {
      const [inventory, mounts] = await Promise.all([
        this.ctx.api.get<InventoryView>("/api/admin/storage/inventory", undefined, {
          signal: controller.signal,
        }),
        this.ctx.api.get<MountsView>("/api/admin/storage/mounts", undefined, {
          signal: controller.signal,
        }),
      ]);
      if (this.disposed || controller.signal.aborted) return;
      this.render(inventory, mounts);
      const helper = mounts.helper.available
        ? "Storage helper is on."
        : "Storage helper is off — mount/unmount need `sudo rast storage enable` on the server.";
      this.status.textContent = `Inventory from ${new Date(inventory.collectedAtMs).toLocaleString()}. ${helper}`;
    } catch (error) {
      if (this.disposed || controller.signal.aborted) return;
      this.status.textContent = "";
      clear(this.content);
      this.content.append(
        h("div", { class: "banner banner-error" }, `Could not load inventory: ${errorMessage(error)}`),
      );
    }
  }

  /** Poll one operation until it reaches a terminal state, then refresh. */
  private trackOperation(id: string, label: string): void {
    this.stopPolling();
    this.operationBanner.textContent = `${label}: running…`;
    this.pollTimer = window.setInterval(() => {
      void (async () => {
        try {
          const op = await this.ctx.api.get<OperationView>(`/api/admin/storage/operations/${id}`);
          this.operationBanner.textContent = `${label}: ${op.state}${op.safeError ? ` — ${op.safeError}` : ""}`;
          if (op.state === "succeeded" || op.state === "failed" || op.state === "cancelled") {
            this.stopPolling();
            await this.refresh();
          }
        } catch (error) {
          this.stopPolling();
          this.operationBanner.textContent = `${label}: could not read operation status: ${errorMessage(error)}`;
        }
      })();
    }, 1000);
  }

  private openMountDialog(partition: PartitionView, helperAvailable: boolean): void {
    if (!helperAvailable) {
      this.operationBanner.textContent =
        "Storage helper is off — mount needs `sudo rast storage enable` on the server.";
      return;
    }
    const mountPointInput = h("input", {
      class: "input",
      type: "text",
      value: suggestedMountPoint(partition),
      autocomplete: "off",
    }) as HTMLInputElement;
    const readOnlyInput = h("input", { type: "checkbox", checked: true }) as HTMLInputElement;
    const error = h("div", { class: "field-error", hidden: true });
    const body = h(
      "div",
      { class: "col" },
      h("p", {}, `Mount ${partition.path} (${partition.filesystem ?? "unknown filesystem"}, UUID ${partition.uuid ?? "—"}) as a managed volume. The helper re-verifies the UUID before mounting; nothing is formatted.`),
      h(
        "label",
        { class: "field" },
        h("span", { class: "field-label" }, "Mount point (under /mnt)"),
        mountPointInput,
      ),
      h(
        "label",
        { class: "field" },
        h("span", { class: "field-label" }, "Read-only mount"),
        readOnlyInput,
      ),
      h("p", { class: "small muted" }, "Mounts are read-only by default and always use noexec, nosuid and nodev. A mounted volume is re-mounted automatically after a reboot while it stays a managed mount."),
      error,
    );
    modal({
      title: "Mount filesystem",
      body,
      within: this.ctx.root,
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: "Mount",
          variant: "primary",
          keepOpen: true,
          onClick: async (close) => {
            const mountPoint = mountPointInput.value.trim();
            if (!/^\/mnt\/[A-Za-z0-9._-]+$/.test(mountPoint)) {
              error.textContent = "Mount point must be exactly /mnt/<name>.";
              error.hidden = false;
              mountPointInput.focus();
              throw new Error("invalid mount point");
            }
            try {
              const result = await this.ctx.api.post<{ operation: OperationView }>(
                "/api/admin/storage/mounts",
                {
                  filesystemUuid: partition.uuid,
                  mountPoint,
                  readOnly: readOnlyInput.checked,
                  options: [],
                },
              );
              close();
              this.trackOperation(result.operation.id, `Mount ${mountPoint}`);
            } catch (requestError) {
              error.textContent = errorMessage(requestError);
              error.hidden = false;
              throw requestError;
            }
          },
        },
      ],
    });
  }

  private async unmount(managed: ManagedMountView, helperAvailable: boolean): Promise<void> {
    if (!helperAvailable) {
      this.operationBanner.textContent =
        "Storage helper is off — unmount needs `sudo rast storage enable` on the server.";
      return;
    }
    const confirmed = await confirmDialog({
      title: "Unmount volume",
      message: `Unmount ${managed.mountPoint}? The files stay on the disk; the volume stops being a managed mount and its Host Files root is removed.`,
      confirmLabel: "Unmount",
      danger: true,
      within: this.ctx.root,
    });
    if (!confirmed) return;
    try {
      const result = await this.ctx.api.post<{ operation: OperationView }>(
        `/api/admin/storage/mounts/${managed.id}/unmount`,
        {},
      );
      this.trackOperation(result.operation.id, `Unmount ${managed.mountPoint}`);
    } catch (error) {
      this.operationBanner.textContent = `Unmount failed: ${errorMessage(error)}`;
    }
  }

  private render(inventory: InventoryView, mounts: MountsView): void {
    clear(this.content);
    const { rast } = inventory;
    const helperAvailable = mounts.helper.available;

    this.content.append(
      h("h3", {}, "RAST volumes"),
      h(
        "table",
        { class: "table" },
        h("thead", {}, h("tr", {}, h("th", {}, "Volume"), h("th", {}, "Path"), h("th", {}, "Capacity"))),
        h(
          "tbody",
          {},
          h("tr", {}, h("td", {}, "Data"), h("td", {}, rast.dataDir), capacityCell(rast.dataTotalBytes, rast.dataAvailableBytes)),
          h("tr", {}, h("td", {}, "Storage"), h("td", {}, rast.storageDir), capacityCell(rast.storageTotalBytes, rast.storageAvailableBytes)),
        ),
      ),
    );

    const volumes = inventory.mounts.filter((m) => !m.pseudo);
    const pseudoCount = inventory.mounts.length - volumes.length;
    this.content.append(
      h("h3", {}, "Mounted volumes"),
      h(
        "table",
        { class: "table" },
        h(
          "thead",
          {},
          h("tr", {}, h("th", {}, "Mount point"), h("th", {}, "Source"), h("th", {}, "Filesystem"), h("th", {}, "Capacity"), h("th", {}, "Mode")),
        ),
        h(
          "tbody",
          {},
          ...volumes.map((m) =>
            h(
              "tr",
              {},
              h("td", {}, m.mountPoint),
              h("td", {}, m.source),
              h("td", {}, m.filesystem),
              capacityCell(m.totalBytes, m.availableBytes),
              h("td", {}, m.readonly ? "read-only" : "read-write"),
            ),
          ),
        ),
      ),
      h("div", { class: "small muted" }, `${pseudoCount} pseudo/container mounts hidden.`),
    );

    // Managed mounts (Tahap 3): desired state next to what is observed.
    const observedByPoint = new Map(mounts.observed.map((m) => [m.mountPoint, m]));
    const knownUuids = new Set(
      inventory.devices.flatMap((d) => d.partitions.map((p) => p.uuid).filter((u): u is string => !!u)),
    );
    this.content.append(
      h("h3", {}, "Managed mounts"),
      mounts.desired.length === 0
        ? h("p", { class: "muted" }, "No managed mounts yet. Mount a filesystem from the Drives list below.")
        : h(
            "table",
            { class: "table" },
            h(
              "thead",
              {},
              h("tr", {}, h("th", {}, "Mount point"), h("th", {}, "Filesystem"), h("th", {}, "UUID"), h("th", {}, "State"), h("th", {}, "")),
            ),
            h(
              "tbody",
              {},
              ...mounts.desired.map((m) => {
                const observed = observedByPoint.get(m.mountPoint);
                const state = observed
                  ? "mounted"
                  : m.filesystemUuid && !knownUuids.has(m.filesystemUuid)
                    ? "missing"
                    : "degraded";
                return h(
                  "tr",
                  {},
                  h("td", {}, m.mountPoint),
                  h("td", {}, m.filesystemType),
                  h("td", {}, m.filesystemUuid ?? "—"),
                  h(
                    "td",
                    {},
                    state + (m.lastError ? ` — ${m.lastError}` : ""),
                  ),
                  h(
                    "td",
                    {},
                    observed
                      ? h(
                          "button",
                          {
                            class: "btn btn-sm",
                            type: "button",
                            disabled: !helperAvailable,
                            onClick: () => void this.unmount(m, helperAvailable),
                          },
                          "Unmount",
                        )
                      : h("span", { class: "muted" }, "—"),
                  ),
                );
              }),
            ),
          ),
    );

    this.content.append(
      h("h3", {}, "Drives"),
      h(
        "table",
        { class: "table" },
        h(
          "thead",
          {},
          h("tr", {}, h("th", {}, "Device"), h("th", {}, "Model"), h("th", {}, "Size"), h("th", {}, "Partitions")),
        ),
        h(
          "tbody",
          {},
          ...inventory.devices.map((d) =>
            h(
              "tr",
              {},
              h("td", {}, d.path),
              h("td", {}, [d.vendor, d.model].filter(Boolean).join(" ") || "—"),
              h("td", {}, formatBytes(d.sizeBytes)),
              h(
                "td",
                {},
                d.partitions.length === 0
                  ? h("span", { class: "muted" }, "—")
                  : h(
                      "ul",
                      {},
                      ...d.partitions.map((p) => {
                        const mountable =
                          !!p.filesystem && !!p.uuid && !p.mountPoint;
                        return h(
                          "li",
                          {},
                          `${p.path} · ${formatBytes(p.sizeBytes)}${p.filesystem ? ` · ${p.filesystem}` : ""}${p.mountPoint ? ` · mounted at ${p.mountPoint}` : ""}${p.uuid ? ` · ${p.uuid}` : ""}`,
                          mountable
                            ? h(
                                "button",
                                {
                                  class: "btn btn-sm",
                                  type: "button",
                                  disabled: !helperAvailable,
                                  onClick: () => this.openMountDialog(p, helperAvailable),
                                },
                                "Mount…",
                              )
                            : null,
                        );
                      }),
                    ),
              ),
            ),
          ),
        ),
      ),
    );
    if (inventory.devices.length === 0) {
      this.content.append(
        h("p", { class: "muted" }, "No block devices reported (the server may not be able to read /sys/block)."),
      );
    }
  }
}

export const storageApp: AppDefinition = {
  id: "storage",
  name: "Storage Manager",
  icon: "disk",
  description: "Host disks, filesystems and mounts (admin)",
  adminOnly: true,
  singleton: true,
  defaultSize: { w: 1020, h: 680 },
  minSize: { w: 380, h: 320 },
  mount(ctx: AppContext) {
    new StorageManagerApp(ctx);
  },
};
