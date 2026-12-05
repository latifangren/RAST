// External app bookmarks: no Compose/adoption requests and no lifecycle actions.
import type { ApiClient } from "./api";
import type { AppDefinition } from "./app";
import { setShortcutAppIcon } from "./icons";

export interface AppShortcut {
  id: string;
  name: string;
  iconUrl: string;
  url: string;
  containerRef: string;
  createdAt: number;
}

export function safeShortcutUrl(value: string): string | null {
  try {
    if (/\s|[\x00-\x1f\x7f]/.test(value)) return null;
    const url = new URL(value);
    if (!["http:", "https:"].includes(url.protocol) || !url.hostname || url.username || url.password || url.port === "0") return null;
    return url.href;
  } catch {
    return null;
  }
}

export function shortcutDefinition(shortcut: AppShortcut): AppDefinition {
  const id = `shortcut:${shortcut.id}`;
  setShortcutAppIcon(id, safeShortcutUrl(shortcut.iconUrl));
  return {
    id,
    name: shortcut.name,
    icon: "external",
    description: "External WebUI shortcut · no lifecycle management",
    adminOnly: true,
    externalUrl: safeShortcutUrl(shortcut.url) ?? undefined,
    // External URLs open in the shell before a window can be created.
    mount() {},
  };
}

export async function fetchShortcuts(api: ApiClient): Promise<AppShortcut[]> {
  const result = await api.get<{ items: AppShortcut[] }>("/api/admin/app-shortcuts");
  return result.items;
}

export function shortcutStatus(
  reference: string,
  containers: Array<{ id: string; name: string; state: string }> | null,
): string {
  if (!reference || containers === null) return "unknown";
  // Display only: an exact reference match is NOT proof of project ownership.
  return containers.find((c) => c.id === reference || c.name.replace(/^\//, "") === reference)?.state ?? "not found";
}
