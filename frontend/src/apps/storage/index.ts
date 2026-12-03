// Storage Manager: admin-only inventory of host disks, filesystems and
// mounts (Tahap 0-4 of the host-storage proposal). Tahap 3 adds mount and
// unmount of existing filesystems as jobs, through the privileged storage
// helper; Tahap 4 adds format, partition-create and partition-delete as
// confirmed jobs (preview + typed confirmation + TOTP/password step-up).
// The helper must be on (`sudo rast storage enable`) for those buttons to
// work. Pool creation is out of scope (proposal §14.3).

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

interface DestructiveCreated {
  operation: OperationView;
  deduped: boolean;
  confirmation?: string | null;
  confirmWord: string;
  stepUp: "totp" | "password";
  expiresAt: number;
  preview: Record<string, unknown>;
}

interface SmartHealthView {
  devicePath: string;
  model?: string | null;
  serial?: string | null;
  smartSupported: boolean;
  smartEnabled: boolean;
  healthy?: boolean | null;
  temperatureC?: number | null;
  powerOnHours?: number | null;
  reallocatedSectors?: number | null;
  pendingSectors?: number | null;
  uncorrectableSectors?: number | null;
  rawSummary: string;
}

/// The identity of a partition as the API expects it: disk path and
/// number from the inventory, plus the fields the server re-checks.
function partitionTarget(device: DeviceView, partition: PartitionView) {
  return {
    devicePath: device.path,
    partitionNumber: partitionNumberOf(device.path, partition.path),
    sizeBytes: partition.sizeBytes,
    partUuid: partition.partUuid ?? null,
    filesystemUuid: partition.uuid ?? null,
    deviceSerial: device.serial ?? null,
  };
}

/// Partition number from an inventory partition path (`/dev/sdb1` → 1,
/// `/dev/nvme0n1p2` → 2).
function partitionNumberOf(devicePath: string, partitionPath: string): number {
  const rest = partitionPath.slice(devicePath.length);
  const num = /\d$/.test(devicePath) ? rest.replace(/^p/, "") : rest;
  return Number.parseInt(num, 10);
}

/// Is this the disk that holds the running system? A partition mounted at
/// `/`, `/boot` or `/boot/efi` marks its disk. The server refuses Tahap 4
/// operations on it anyway; this only hides the buttons.
function isSystemDevice(device: DeviceView): boolean {
  return device.partitions.some(
    (p) => p.mountPoint === "/" || p.mountPoint === "/boot" || p.mountPoint === "/boot/efi",
  );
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

  /**
   * Second step of a destructive operation: show the server preview, ask
   * the admin to type the target path, and ask for the step-up (TOTP code
   * or admin password). The one-shot token from creation is sent with the
   * confirm; closing this dialog with Cancel cancels the operation.
   */
  private openConfirmDialog(created: DestructiveCreated, label: string): void {
    if (!created.confirmation) {
      this.operationBanner.textContent = `${label}: already awaiting confirmation — confirm it from the first dialog.`;
      this.trackOperation(created.operation.id, label);
      return;
    }
    const warning = typeof created.preview.warning === "string" ? created.preview.warning : "";
    const rows = Object.entries(created.preview)
      .filter(([key, value]) => key !== "warning" && value !== null && value !== undefined)
      .map(([key, value]) =>
        h(
          "div",
          { class: "small" },
          `${key}: ${key.toLowerCase().includes("bytes") && typeof value === "number" ? formatBytes(value) : String(value)}`,
        ),
      );
    const typedInput = h("input", {
      class: "input",
      type: "text",
      placeholder: created.confirmWord,
      autocomplete: "off",
      dataset: { autofocus: "true" },
    }) as HTMLInputElement;
    const stepUpInput = h("input", {
      class: "input",
      type: created.stepUp === "totp" ? "text" : "password",
      inputMode: created.stepUp === "totp" ? "numeric" : undefined,
      placeholder: created.stepUp === "totp" ? "Authenticator code (6 digits)" : "Admin password",
      autocomplete: "off",
    }) as HTMLInputElement;
    if (created.stepUp === "totp") stepUpInput.maxLength = 6;
    const error = h("div", { class: "field-error", hidden: true });
    const body = h(
      "div",
      { class: "col" },
      h("p", {}, warning),
      ...rows,
      h("p", { class: "small muted" }, `Confirmation expires at ${new Date(created.expiresAt).toLocaleTimeString()}. After that, create the operation again.`),
      h(
        "label",
        { class: "field" },
        h("span", { class: "field-label" }, `Type "${created.confirmWord}" to confirm`),
        typedInput,
      ),
      h(
        "label",
        { class: "field" },
        h("span", { class: "field-label" }, created.stepUp === "totp" ? "Second factor" : "Admin password"),
        stepUpInput,
      ),
      error,
    );
    modal({
      title: `Confirm: ${label}`,
      body,
      within: this.ctx.root,
      dismissible: false,
      actions: [
        {
          label: "Cancel",
          variant: "ghost",
          onClick: (close) => {
            void this.ctx.api
              .post(`/api/admin/storage/operations/${created.operation.id}/cancel`, {})
              .catch(() => undefined);
            close();
          },
        },
        {
          label: "Confirm",
          variant: "danger",
          keepOpen: true,
          onClick: async (close) => {
            if (typedInput.value.trim() !== created.confirmWord) {
              error.textContent = `Type "${created.confirmWord}" exactly.`;
              error.hidden = false;
              typedInput.focus();
              throw new Error("confirmation word does not match");
            }
            if (stepUpInput.value.trim() === "") {
              error.textContent =
                created.stepUp === "totp" ? "Enter the 6-digit authenticator code." : "Enter the admin password.";
              error.hidden = false;
              stepUpInput.focus();
              throw new Error("step-up is required");
            }
            try {
              const result = await this.ctx.api.post<{ operation: OperationView }>(
                `/api/admin/storage/operations/${created.operation.id}/confirm`,
                created.stepUp === "totp"
                  ? { confirmation: created.confirmation, totp: stepUpInput.value.trim() }
                  : { confirmation: created.confirmation, password: stepUpInput.value },
              );
              close();
              this.trackOperation(result.operation.id, label);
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

  private openFormatDialog(
    device: DeviceView,
    partition: PartitionView,
    helperAvailable: boolean,
  ): void {
    if (!helperAvailable) {
      this.operationBanner.textContent =
        "Storage helper is off — format needs `sudo rast storage enable` on the server.";
      return;
    }
    const fsSelect = h(
      "select",
      { class: "input" },
      ...["ext4", "xfs", "btrfs", "vfat", "exfat"].map((fs) => h("option", { value: fs }, fs)),
    ) as HTMLSelectElement;
    const labelInput = h("input", {
      class: "input",
      type: "text",
      placeholder: "Optional label",
      autocomplete: "off",
    }) as HTMLInputElement;
    const error = h("div", { class: "field-error", hidden: true });
    const body = h(
      "div",
      { class: "col" },
      h("p", {}, `Format ${partition.path} (${formatBytes(partition.sizeBytes)}${partition.filesystem ? `, currently ${partition.filesystem}` : ""}). All data on it will be destroyed. The helper re-verifies the partition identity before running mkfs.`),
      h(
        "label",
        { class: "field" },
        h("span", { class: "field-label" }, "Filesystem"),
        fsSelect,
      ),
      h(
        "label",
        { class: "field" },
        h("span", { class: "field-label" }, "Label (optional, max 16 chars)"),
        labelInput,
      ),
      error,
    );
    modal({
      title: `Format ${partition.path}`,
      body,
      within: this.ctx.root,
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: "Preview…",
          variant: "danger",
          keepOpen: true,
          onClick: async (close) => {
            try {
              const result = await this.ctx.api.post<DestructiveCreated>(
                "/api/admin/storage/operations",
                {
                  operation: "format",
                  target: partitionTarget(device, partition),
                  filesystem: fsSelect.value,
                  label: labelInput.value.trim() || null,
                },
              );
              close();
              this.openConfirmDialog(result, `Format ${partition.path}`);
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

  private openSmartDialog(device: DeviceView, helperAvailable: boolean): void {
    if (!helperAvailable) {
      this.operationBanner.textContent =
        "Storage helper is off — SMART diagnostics need `sudo rast storage enable` on the server.";
      return;
    }
    const body = h("div", { class: "col" }, h("div", { class: "muted" }, `Reading SMART attributes for ${device.path}…`));
    modal({
      title: `SMART Health — ${device.path}`,
      body,
      within: this.ctx.root,
      actions: [{ label: "Close", variant: "primary", onClick: (close) => close() }],
    });
    void (async () => {
      try {
        const smart = await this.ctx.api.get<SmartHealthView>(
          `/api/admin/storage/disks/${encodeURIComponent(device.name)}/smart`,
        );
        if (this.disposed) return;
        const statusText =
          smart.healthy === true
            ? "PASSED"
            : smart.healthy === false
              ? "FAILED"
              : smart.smartSupported
                ? "UNKNOWN"
                : "UNSUPPORTED";
        const statusClass =
          smart.healthy === true
            ? "badge badge-good"
            : smart.healthy === false
              ? "badge badge-danger"
              : "badge";
        clear(body);
        body.append(
          h(
            "div",
            { class: "row gap-2", style: "flex-wrap:wrap" },
            h("span", { class: statusClass }, `Health: ${statusText}`),
            h("span", { class: "badge" }, smart.smartEnabled ? "SMART enabled" : "SMART disabled"),
          ),
          h(
            "table",
            { class: "table" },
            h(
              "tbody",
              {},
              h("tr", {}, h("th", {}, "Model"), h("td", {}, smart.model || device.model || "—")),
              h("tr", {}, h("th", {}, "Serial"), h("td", {}, smart.serial || device.serial || "—")),
              h("tr", {}, h("th", {}, "Temperature"), h("td", {}, smart.temperatureC != null ? `${smart.temperatureC} °C` : "—")),
              h("tr", {}, h("th", {}, "Power-on hours"), h("td", {}, smart.powerOnHours != null ? `${smart.powerOnHours} h` : "—")),
              h("tr", {}, h("th", {}, "Reallocated sectors"), h("td", {}, smart.reallocatedSectors != null ? String(smart.reallocatedSectors) : "—")),
              h("tr", {}, h("th", {}, "Pending sectors"), h("td", {}, smart.pendingSectors != null ? String(smart.pendingSectors) : "—")),
              h("tr", {}, h("th", {}, "Uncorrectable sectors"), h("td", {}, smart.uncorrectableSectors != null ? String(smart.uncorrectableSectors) : "—")),
              h("tr", {}, h("th", {}, "Summary"), h("td", {}, smart.rawSummary)),
            ),
          ),
        );
      } catch (err) {
        if (this.disposed) return;
        clear(body);
        body.append(h("div", { class: "banner banner-error" }, errorMessage(err)));
      }
    })();
  }

  private openPartitionCreateDialog(device: DeviceView, helperAvailable: boolean): void {
    if (!helperAvailable) {
      this.operationBanner.textContent =
        "Storage helper is off — partitioning needs `sudo rast storage enable` on the server.";
      return;
    }
    const used = device.partitions.reduce((sum, p) => sum + p.sizeBytes, 0);
    const estimatedFree = Math.max(0, device.sizeBytes - used);
    const sizeInput = h("input", {
      class: "input",
      type: "number",
      min: "1",
      value: "1024",
      autocomplete: "off",
    }) as HTMLInputElement;
    const error = h("div", { class: "field-error", hidden: true });
    const body = h(
      "div",
      { class: "col" },
      h("p", {}, `Create a Linux-filesystem partition on ${device.path} (${formatBytes(device.sizeBytes)}, about ${formatBytes(estimatedFree)} free). The new partition goes into the largest free gap; existing data is not touched, but the partition table is rewritten.`),
      h(
        "label",
        { class: "field" },
        h("span", { class: "field-label" }, "Size (MiB)"),
        sizeInput,
      ),
      error,
    );
    modal({
      title: `Add partition on ${device.path}`,
      body,
      within: this.ctx.root,
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: "Preview…",
          variant: "danger",
          keepOpen: true,
          onClick: async (close) => {
            const mib = Number.parseInt(sizeInput.value, 10);
            if (!Number.isInteger(mib) || mib < 1) {
              error.textContent = "Size must be a whole number of MiB, at least 1.";
              error.hidden = false;
              throw new Error("invalid size");
            }
            try {
              const result = await this.ctx.api.post<DestructiveCreated>(
                "/api/admin/storage/operations",
                {
                  operation: "partition-create",
                  devicePath: device.path,
                  deviceSizeBytes: device.sizeBytes,
                  deviceSerial: device.serial ?? null,
                  sizeBytes: mib * 1024 * 1024,
                },
              );
              close();
              this.openConfirmDialog(result, `Add ${mib} MiB partition on ${device.path}`);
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

  private async deletePartition(
    device: DeviceView,
    partition: PartitionView,
    helperAvailable: boolean,
  ): Promise<void> {
    if (!helperAvailable) {
      this.operationBanner.textContent =
        "Storage helper is off — deleting a partition needs `sudo rast storage enable` on the server.";
      return;
    }
    try {
      const result = await this.ctx.api.post<DestructiveCreated>(
        "/api/admin/storage/operations",
        {
          operation: "partition-delete",
          target: partitionTarget(device, partition),
        },
      );
      this.openConfirmDialog(result, `Delete ${partition.path}`);
    } catch (error) {
      this.operationBanner.textContent = `Delete failed: ${errorMessage(error)}`;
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
    const managedUuids = new Set(
      mounts.desired.map((m) => m.filesystemUuid).filter((u): u is string => !!u),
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
          ...inventory.devices.map((device) =>
            h(
              "tr",
              {},
              h(
                "td",
                {},
                h("div", {}, device.path),
                device.removable
                  ? h("span", { class: "badge badge-warn" }, "USB / Removable")
                  : null,
              ),
              h("td", {}, [device.vendor, device.model].filter(Boolean).join(" ") || "—"),
              h("td", {}, formatBytes(device.sizeBytes)),
              h(
                "td",
                {},
                h(
                  "div",
                  { class: "row gap-1", style: "flex-wrap:wrap" },
                  h(
                    "button",
                    {
                      class: "btn btn-sm",
                      type: "button",
                      disabled: !helperAvailable,
                      onClick: () => this.openSmartDialog(device, helperAvailable),
                    },
                    "SMART",
                  ),
                  h(
                    "button",
                    {
                      class: "btn btn-sm",
                      type: "button",
                      disabled: !helperAvailable || device.readonly || isSystemDevice(device),
                      onClick: () => this.openPartitionCreateDialog(device, helperAvailable),
                    },
                    "Add partition…",
                  ),
                ),
                device.partitions.length === 0
                  ? h("span", { class: "muted" }, " —")
                  : h(
                      "ul",
                      {},
                      ...device.partitions.map((p) => {
                        const mountable =
                          !!p.filesystem && !!p.uuid && !p.mountPoint;
                        // Destructive actions only on unmounted partitions
                        // that are not the system disk and not a managed
                        // mount; the server refuses the rest anyway.
                        const destructive =
                          !p.mountPoint &&
                          !isSystemDevice(device) &&
                          !(p.uuid && managedUuids.has(p.uuid));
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
                          destructive
                            ? h(
                                "button",
                                {
                                  class: "btn btn-sm",
                                  type: "button",
                                  disabled: !helperAvailable,
                                  onClick: () => this.openFormatDialog(device, p, helperAvailable),
                                },
                                "Format…",
                              )
                            : null,
                          destructive
                            ? h(
                                "button",
                                {
                                  class: "btn btn-sm",
                                  type: "button",
                                  disabled: !helperAvailable,
                                  onClick: () => void this.deletePartition(device, p, helperAvailable),
                                },
                                "Delete",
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
