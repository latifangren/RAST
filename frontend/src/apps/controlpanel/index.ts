// Control Panel: profile, appearance, users, shared folders, storage, mail,
// components, network, security (with its Certificate tab), update, settings.
// The sidebar groups the pages (Personal, File Sharing, Connectivity, System;
// a group folds away and stays folded) under a search box that finds pages
// and the tabs inside them ("iptables", "2fa", "dns"). Every value comes from
// the live API and every page updates by itself.

import type { AppContext, AppDefinition } from "../../core/app";
import { h } from "../../core/dom";
import { iconSvg } from "../../core/icons";
import { errorMessage } from "../../core/ui";
import type { TabRenderer } from "./common";
import { renderAppearanceTab } from "./appearance";
import { renderComponentsTab } from "./components";
import { renderMailTab } from "./mail";
import { renderProfileTab } from "./profile";
import { renderNetworkTab } from "./network";
import { renderSecurityTab } from "./security";
import { renderSettingsTab } from "./settings";
import { renderSharesTab } from "./shares";
import { renderSmbTab } from "./smb";
import { renderStorageTab } from "./storage";
import { renderUpdateTab } from "./update";
import { renderUsersTab } from "./users";

interface TabDefinition {
  id: string;
  label: string;
  userLabel?: string;
  icon: string;
  adminOnly: boolean;
  render: TabRenderer;
}

interface NavGroup {
  id: string;
  label: string;
  tabs: string[];
}

/** The sidebar's groups, in order. */
const GROUPS: NavGroup[] = [
  { id: "personal", label: "Personal", tabs: ["profile", "appearance"] },
  { id: "sharing", label: "File Sharing", tabs: ["shares", "smb", "users"] },
  { id: "connectivity", label: "Connectivity", tabs: ["network", "security", "mail"] },
  { id: "system", label: "System", tabs: ["storage", "components", "update", "settings"] },
];

interface SearchEntry {
  tab: string;
  section?: string;
  /** Shown after the page's name, e.g. "Security › iptables". */
  label?: string;
  words: string;
}

/** What the sidebar's search finds: pages, and the tabs inside them. */
const SEARCH: SearchEntry[] = [
  { tab: "profile", words: "account name avatar password two-factor 2fa authenticator sessions sign out devices" },
  { tab: "appearance", words: "theme dark light wallpaper desktop icons taskbar pinned apps colors" },
  { tab: "shares", words: "shared folders permissions access files" },
  { tab: "smb", words: "samba smb cifs windows network shares drive file sharing smbpasswd" },
  { tab: "users", words: "accounts users groups members roles admin quota sign-in activity" },
  { tab: "network", words: "network ip address gateway dns hostname server name proxy" },
  { tab: "network", section: "interface", label: "Network Interface", words: "interface ethernet wifi wireless lan tailscale docker bridge mac speed" },
  { tab: "network", section: "route", label: "Static Route", words: "route routing table gateway" },
  { tab: "security", section: "security", label: "Security", words: "security sign-in session timeout idle logout cookies https" },
  { tab: "security", section: "account", label: "Account", words: "2fa two-factor authentication lockout password protection" },
  { tab: "security", section: "firewall", label: "Firewall", words: "firewall ufw ports rules allow deny blocked open ports" },
  { tab: "security", section: "iptables", label: "iptables", words: "iptables ip6tables chains nat port forwarding nftables rules" },
  { tab: "security", section: "fail2ban", label: "fail2ban", words: "fail2ban ban unban jail ssh brute force failed sign-ins" },
  { tab: "security", section: "protection", label: "Protection", words: "auto block allow list block list blocked addresses" },
  { tab: "security", section: "certificate", label: "Certificate", words: "certificate ssl tls https expiry domain" },
  { tab: "security", section: "advanced", label: "Advanced", words: "spectre meltdown cpu microcode mitigations" },
  { tab: "mail", words: "mail email smtp imap dkim spf dmarc dns domain addresses" },
  { tab: "storage", words: "storage disk space volume capacity quota usage" },
  { tab: "components", words: "components health host resources database cpu memory install server" },
  { tab: "update", words: "update upgrade version release" },
  { tab: "settings", words: "settings configuration preferences server" },
];

const FOLDED_KEY = "rast.controlpanel.folded";

function foldedGroups(): Set<string> {
  try {
    const raw = JSON.parse(window.localStorage.getItem(FOLDED_KEY) ?? "[]") as unknown;
    return new Set(Array.isArray(raw) ? raw.filter((id): id is string => typeof id === "string") : []);
  } catch {
    return new Set();
  }
}

const TABS: TabDefinition[] = [
  { id: "profile", label: "Profile", icon: "user", adminOnly: false, render: renderProfileTab },
  { id: "appearance", label: "Appearance", icon: "wallpaper", adminOnly: false, render: renderAppearanceTab },
  { id: "users", label: "Users & Groups", userLabel: "My Groups", icon: "users", adminOnly: false, render: renderUsersTab },
  { id: "shares", label: "Shared folders", icon: "share", adminOnly: false, render: renderSharesTab },
  { id: "smb", label: "Samba (SMB)", icon: "folder", adminOnly: true, render: renderSmbTab },
  { id: "storage", label: "Storage", icon: "disk", adminOnly: false, render: renderStorageTab },
  { id: "mail", label: "Mail", icon: "mail", adminOnly: false, render: renderMailTab },
  { id: "components", label: "Components", icon: "activity", adminOnly: false, render: renderComponentsTab },
  { id: "network", label: "Network", icon: "network", adminOnly: true, render: renderNetworkTab },
  { id: "security", label: "Security", icon: "shield", adminOnly: true, render: renderSecurityTab },
  { id: "update", label: "Update", icon: "download", adminOnly: true, render: renderUpdateTab },
  { id: "settings", label: "Settings", icon: "settings", adminOnly: true, render: renderSettingsTab },
];

export const controlPanelApp: AppDefinition = {
  id: "controlpanel",
  name: "Control Panel",
  icon: "control",
  description: "Profile, users, shared folders, storage and system settings",
  singleton: true,
  defaultSize: { w: 1060, h: 700 },
  minSize: { w: 420, h: 380 },
  mount(ctx) {
    return mountControlPanel(ctx);
  },
};

async function mountControlPanel(ctx: AppContext): Promise<void> {
  const params = placeOf(ctx.params);
  const isAdmin = ctx.store.isAdmin();
  const tabs = TABS.filter((tab) => !tab.adminOnly || isAdmin);
  let active = tabs.find((tab) => tab.id === params.tab)?.id ?? "profile";
  let section = params.section;
  let cleanup: (() => void) | void;
  let renderToken = 0;

  ctx.root.classList.add("app-controlpanel");
  ctx.setTitle("Control Panel");

  const nav = h("nav", { class: "cp-nav", ariaLabel: "Control Panel sections" });
  const navList = h("div", { class: "cp-nav-list" });
  const search = h("input", {
    class: "input cp-nav-search-input",
    type: "search",
    placeholder: "Search",
    ariaLabel: "Search the Control Panel",
    autocomplete: "off",
    spellcheck: false,
  }) as HTMLInputElement;
  const folded = foldedGroups();
  nav.append(h("label", { class: "cp-nav-search" }, iconSvg("search", 14), search), navList);
  if (!isAdmin) {
    nav.appendChild(
      h(
        "div",
        { class: "cp-nav-note small faint" },
        "System settings and updates require an administrator.",
      ),
    );
  }

  const headerTitle = h("h2", { class: "cp-header-title" });
  const headerDetail = h("div", { class: "cp-header-detail small muted" });
  const headerActions = h("div", { class: "cp-header-actions" });
  const content = h("div", { class: "cp-content", role: "region", ariaLabel: "Control Panel page" });
  const header = h("header", { class: "cp-header" }, h("div", { class: "cp-header-text" }, headerTitle, headerDetail), headerActions);
  const main = h("div", { class: "cp-main" }, header, content);
  ctx.root.append(nav, main);

  const labelOf = (tab: TabDefinition): string => (!isAdmin && tab.userLabel ? tab.userLabel : tab.label);

  /** The sidebar's buttons in order, for the arrow keys. */
  const navButtons = (): HTMLButtonElement[] => [...navList.querySelectorAll<HTMLButtonElement>(".cp-nav-item")].filter((button) => !button.closest("[hidden]"));
  const moveFocus = (event: KeyboardEvent): void => {
    if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
    const buttons = navButtons();
    const at = buttons.indexOf(event.currentTarget as HTMLButtonElement);
    if (at < 0) return;
    event.preventDefault();
    buttons[(at + (event.key === "ArrowDown" ? 1 : -1) + buttons.length) % buttons.length]?.focus();
  };

  const navButton = (tab: TabDefinition, options: { section?: string; sub?: string } = {}): HTMLElement => {
    const current = tab.id === active && (!options.section || options.section === section);
    const label = labelOf(tab);
    const button = h(
      "button",
      {
        class: `cp-nav-item${current ? " is-active" : ""}`,
        type: "button",
        // Tooltip for the narrow-window icon rail (the label stays the accessible name).
        title: options.sub ? `${label} › ${options.sub}` : label,
        onClick: () => {
          if (search.value) {
            search.value = "";
          }
          void selectTab(tab.id, options.section);
        },
        onKeyDown: moveFocus,
      },
      h("span", { class: "cp-nav-icon" }, iconSvg(tab.icon, 17)),
      h(
        "span",
        { class: "cp-nav-label" },
        label,
        options.sub ? h("span", { class: "cp-nav-sub" }, ` › ${options.sub}`) : null,
      ),
    );
    if (current) button.setAttribute("aria-current", "page");
    return button;
  };

  const renderNav = (): void => {
    const query = search.value.trim().toLowerCase();
    if (query) {
      const words = query.split(/\s+/);
      const found = SEARCH.filter((entry) => {
        const tab = tabs.find((candidate) => candidate.id === entry.tab);
        if (!tab) return false;
        const text = `${labelOf(tab)} ${entry.label ?? ""} ${entry.words}`.toLowerCase();
        return words.every((word) => text.includes(word));
      });
      navList.replaceChildren(
        found.length
          ? h(
              "div",
              { class: "cp-nav-results", role: "group", ariaLabel: "Search results" },
              ...found.map((entry) => navButton(tabs.find((tab) => tab.id === entry.tab)!, { section: entry.section, sub: entry.label })),
            )
          : h("p", { class: "cp-nav-empty small muted" }, `Nothing named “${search.value.trim()}”.`),
      );
      return;
    }
    navList.replaceChildren(
      ...GROUPS.flatMap((group) => {
        const items = group.tabs.map((id) => tabs.find((tab) => tab.id === id)).filter((tab): tab is TabDefinition => Boolean(tab));
        if (!items.length) return [];
        // The group of the page on screen stays open.
        const closed = folded.has(group.id) && !items.some((tab) => tab.id === active);
        const list = h("div", { class: "cp-nav-group-items", role: "group", ariaLabel: group.label }, ...items.map((tab) => navButton(tab)));
        list.hidden = closed;
        const head = h(
          "button",
          {
            class: `cp-nav-group${closed ? " is-closed" : ""}`,
            type: "button",
            ariaExpanded: !closed,
            onClick: () => {
              if (folded.has(group.id)) folded.delete(group.id);
              else folded.add(group.id);
              try {
                window.localStorage.setItem(FOLDED_KEY, JSON.stringify([...folded]));
              } catch {
                /* the fold lasts until the window closes */
              }
              renderNav();
            },
          },
          h("span", { class: "cp-nav-group-label" }, group.label),
          iconSvg("chevronDown", 13),
        );
        return [h("div", { class: "cp-nav-section" }, head, list)];
      }),
    );
  };

  search.addEventListener("input", () => renderNav());
  search.addEventListener("keydown", (event) => {
    if (event.key === "Enter") {
      event.preventDefault();
      navButtons()[0]?.click();
    } else if (event.key === "ArrowDown") {
      event.preventDefault();
      navButtons()[0]?.focus();
    } else if (event.key === "Escape" && search.value) {
      event.preventDefault();
      event.stopPropagation();
      search.value = "";
      renderNav();
    }
  });

  const setHeader = (title: string, detail: string): void => {
    headerTitle.textContent = title;
    headerDetail.textContent = detail;
    ctx.setTitle(`Control Panel — ${title}`);
  };

  async function selectTab(tabId: string, nextSection?: string): Promise<void> {
    const tab = tabs.find((candidate) => candidate.id === tabId);
    if (!tab) return;
    const label = labelOf(tab);
    active = tab.id;
    section = nextSection;
    ctx.saveState(nextSection ? { tab: tab.id, section: nextSection } : { tab: tab.id });
    renderNav();
    setHeader(label, tabDescription(tab.id, isAdmin));
    headerActions.replaceChildren();
    content.replaceChildren();
    cleanup?.();
    cleanup = undefined;
    const token = ++renderToken;
    const loading = h("div", { class: "cp-loading", role: "status" }, h("span", { class: "spinner" }), h("span", { class: "muted" }, "Loading…"));
    content.appendChild(loading);
    try {
      const result = await tab.render({
        ctx,
        host: content,
        actions: headerActions,
        section,
        open: (next, nextSection) => void selectTab(next, nextSection),
      });
      if (token !== renderToken) {
        // A newer tab render superseded this one; discard its cleanup.
        if (typeof result === "function") result();
        return;
      }
      cleanup = result;
    } catch (error) {
      if (token !== renderToken) return;
      content.replaceChildren(
        h(
          "div",
          { class: "error-state" },
          h("div", { class: "error-title" }, `Could not load ${tab.label}`),
          h("div", { class: "error-detail" }, errorMessage(error)),
          h("button", { class: "btn btn-sm", type: "button", onClick: () => void selectTab(tab.id) }, "Retry"),
        ),
      );
    }
  }

  renderNav();
  // The same window on another page (tab, device) switched tabs, or a
  // notification opened the Control Panel at a page.
  const goTo = (next: unknown): void => {
    const place = placeOf(next);
    if (place.tab && (place.tab !== active || (place.section && place.section !== section))) {
      void selectTab(place.tab, place.section);
    }
  };
  ctx.onPlace(goTo);
  ctx.onReopen(goTo);
  await selectTab(active, section);

  ctx.onDispose(() => {
    cleanup?.();
    cleanup = undefined;
  });
}

/** `{tab, section}` from launch parameters; older names lead to their new place. */
function placeOf(raw: unknown): { tab?: string; section?: string } {
  const value = (raw ?? {}) as { tab?: unknown; section?: unknown };
  let tab = typeof value.tab === "string" ? value.tab : undefined;
  let section = typeof value.section === "string" ? value.section : undefined;
  if (tab === "certificates") {
    tab = "security";
    section = "certificate";
  }
  return { tab, section };
}

function tabDescription(tabId: string, isAdmin: boolean): string {
  switch (tabId) {
    case "profile":
      return "Your account, password, appearance and active sessions";
    case "appearance":
      return "Theme, wallpaper, desktop layout and pinned apps";
    case "users":
      return isAdmin
        ? "Accounts, groups, quotas, sign-in activity and access rules"
        : "Your group memberships and effective application access (read-only)";
    case "shares":
      return isAdmin
        ? "Shared folders and access permissions"
        : "Shared folders available to your account (read-only)";
    case "storage":
      return isAdmin
        ? "Storage locations, capacity and per-user usage"
        : "Your storage quota and space usage (read-only)";
    case "mail":
      return isAdmin
        ? "Mail domain, receiving, sending, DNS and addresses"
        : "Your email addresses and mail service status (read-only)";
    case "components":
      return isAdmin
        ? "System health, host resources and database"
        : "System status and basic server information (read-only)";
    case "network":
      return "Server name, gateway, DNS, network interfaces and routes";
    case "security":
      return "Sign-in protection, firewall, iptables, fail2ban, auto block and SSL certificates";
    case "update":
      return "RAST version and updates";
    case "settings":
      return "Server-wide preferences and read-only configuration";
    default:
      return "";
  }
}
