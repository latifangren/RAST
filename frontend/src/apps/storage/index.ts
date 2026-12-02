// Storage Manager: admin-only inventory of host disks, filesystems and
// mounts (Tahap 0 of the host-storage proposal). Read-only: nothing here
// mounts, formats or partitions a disk.

import type { AppContext, AppDefinition } from "../../core/app";
import { clear, h } from "../../core/dom";
import { formatBytes, formatPercent } from "../../core/format";
import { errorMessage } from "../../core/ui";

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

class StorageManagerApp {
  private readonly ctx: AppContext;
  private readonly content: HTMLElement;
  private readonly status: HTMLElement;
  private controller: AbortController | null = null;
  private disposed = false;

  constructor(ctx: AppContext) {
    this.ctx = ctx;
    this.content = h("div", { class: "storage-manager" });
    this.status = h("div", { class: "small muted" }, "Loading inventory…");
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
    this.status.textContent = "Loading inventory…";
    try {
      const inventory = await this.ctx.api.get<InventoryView>(
        "/api/admin/storage/inventory",
        undefined,
        { signal: controller.signal },
      );
      if (this.disposed || controller.signal.aborted) return;
      this.render(inventory);
      this.status.textContent = `Inventory from ${new Date(inventory.collectedAtMs).toLocaleString()}. Read-only: mount, format and pool operations are not available yet.`;
    } catch (error) {
      if (this.disposed || controller.signal.aborted) return;
      this.status.textContent = "";
      clear(this.content);
      this.content.append(
        h("div", { class: "banner banner-error" }, `Could not load inventory: ${errorMessage(error)}`),
      );
    }
  }

  private render(inventory: InventoryView): void {
    clear(this.content);
    const { rast } = inventory;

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
                      ...d.partitions.map((p) =>
                        h(
                          "li",
                          {},
                          `${p.path} · ${formatBytes(p.sizeBytes)}${p.filesystem ? ` · ${p.filesystem}` : ""}${p.mountPoint ? ` · mounted at ${p.mountPoint}` : ""}${p.uuid ? ` · ${p.uuid}` : ""}`,
                        ),
                      ),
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
  description: "Host disks, filesystems and mounts (admin, read-only)",
  adminOnly: true,
  singleton: true,
  defaultSize: { w: 1020, h: 680 },
  minSize: { w: 380, h: 320 },
  mount(ctx: AppContext) {
    new StorageManagerApp(ctx);
  },
};
