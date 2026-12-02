// Control Panel → Security, laid out like a NAS control panel: tabs for
// Security (sign-in and web protections), Account (2-factor authentication
// and account protection), Firewall (ufw), iptables (every rule), fail2ban
// (bans after failed SSH sign-ins), Protection (auto block), Certificate and
// Advanced (CPU vulnerability protection). Missing tools install with one
// click. Settings tabs end
// with Reset / Apply; every tab follows `security.changed` live.

import "./security.css";
import { apiErrorMessage } from "../../core/api";
import type { AppContext } from "../../core/app";
import { banner } from "../../core/components";
import { h } from "../../core/dom";
import { debounceTask, getRealtime } from "../../core/realtime";
import type { TabRenderContext } from "./common";
import { renderCertificatePanel } from "./certificates";
import { renderFail2banPanel } from "./fail2ban";
import { renderFirewallPanel, renderProtectionPanel } from "./firewall";
import { installBox, jobTracker } from "./installer";
import { renderIptablesPanel } from "./iptables";
import {
  applyBar,
  checkOption,
  hint,
  numberField,
  panelSection,
  radioGroup,
  tabStrip,
  valueRow,
  type PanelTab,
} from "./panel";

/** What a tab of the Security page gets. */
export interface PanelContext {
  ctx: AppContext;
  host: HTMLElement;
  /** The Control Panel header's action slot. */
  actions: HTMLElement;
  /** Show another Control Panel page. */
  open: (tab: string, section?: string) => void;
}

export type PanelRenderer = (p: PanelContext) => Promise<(() => void) | void>;

export interface Policy {
  idleLogoutMinutes: number;
  clearSessionsOnStart: boolean;
  lockoutEnabled: boolean;
  lockoutAttempts: number;
  lockoutMinutes: number;
  autoBlock: boolean;
  blockAttempts: number;
  blockWindowMinutes: number;
  blockDays: number;
  firewallNotify: boolean;
}

export interface PolicyView {
  policy: Policy;
  requireTwoFactor: "off" | "admins" | "all";
  sessionTtlHours: number;
  secureCookies: boolean;
  publicUrl: string | null;
  trustedProxies: string[];
  trustForwardedHeaders: boolean;
  cpu: Array<{ name: string; status: string; tone: "ok" | "warn" | "error" }>;
  kernelMitigations: string;
  /** This CPU's microcode package (Intel or AMD), when the server knows it. */
  microcode: { component: string; installed: boolean; jobId: string | null } | null;
}

export type PolicyPatch = Partial<Policy> & { requireTwoFactor?: string };

const TABS: PanelTab[] = [
  { id: "security", label: "Security" },
  { id: "account", label: "Account" },
  { id: "firewall", label: "Firewall" },
  { id: "iptables", label: "iptables" },
  { id: "fail2ban", label: "fail2ban" },
  { id: "protection", label: "Protection" },
  { id: "certificate", label: "Certificate" },
  { id: "advanced", label: "Advanced" },
];

const RENDERERS: Record<string, PanelRenderer> = {
  security: renderSecurityPanel,
  account: renderAccountPanel,
  firewall: renderFirewallPanel,
  iptables: renderIptablesPanel,
  fail2ban: renderFail2banPanel,
  protection: renderProtectionPanel,
  certificate: renderCertificatePanel,
  advanced: renderAdvancedPanel,
};

/** Older links name these tabs differently. */
function tabFor(section: string | undefined): string {
  switch (section) {
    case "certificates":
      return "certificate";
    case "autoblock":
      return "protection";
    default:
      return section && RENDERERS[section] ? section : "security";
  }
}

export async function renderSecurityTab(tab: TabRenderContext): Promise<() => void> {
  const { ctx, host, actions } = tab;
  host.replaceChildren();
  actions.replaceChildren();
  let current = tabFor(tab.section);
  let cleanup: (() => void) | void;
  let token = 0;
  const body = h("div", { class: "syn-body" });
  const strip = tabStrip(TABS, current, (id) => void show(id));
  host.append(h("div", { class: "syn-page" }, strip.el, body));

  async function show(id: string): Promise<void> {
    current = id;
    strip.set(id);
    ctx.saveState({ tab: "security", section: id });
    cleanup?.();
    cleanup = undefined;
    const mine = ++token;
    actions.replaceChildren();
    body.replaceChildren(h("div", { class: "cp-loading", role: "status" }, h("span", { class: "spinner" }), h("span", { class: "muted" }, "Loading…")));
    const panelHost = h("div", { class: "syn-body" });
    try {
      const done = await RENDERERS[id]!({ ctx, host: panelHost, actions, open: tab.open ?? (() => undefined) });
      if (mine !== token) {
        if (typeof done === "function") done();
        return;
      }
      body.replaceChildren(panelHost);
      cleanup = done;
    } catch (error) {
      if (mine !== token) return;
      body.replaceChildren(
        h(
          "div",
          { class: "error-state" },
          h("div", { class: "error-title" }, "Could not load this tab"),
          h("div", { class: "error-detail" }, apiErrorMessage(error)),
          h("button", { class: "btn btn-sm", type: "button", onClick: () => void show(id) }, "Retry"),
        ),
      );
    }
  }

  await show(current);
  return () => {
    token++;
    cleanup?.();
  };
}

// ---------------------------------------------------------------------------
// Settings tabs: one form over /api/security/policy
// ---------------------------------------------------------------------------

interface PolicyForm {
  /** The page's sections. */
  nodes: Node[];
  /** Put the server's values into the inputs. */
  fill: (view: PolicyView) => void;
  /** What the inputs say now, as a change to send. */
  read: () => PolicyPatch;
  /** Enable or disable dependent inputs. */
  sync?: () => void;
}

/**
 * A settings tab: build its inputs, keep Apply enabled while they differ from
 * the server, send the change, and take changes made elsewhere while
 * nothing is being edited here.
 */
export async function policyPanel(
  p: PanelContext,
  build: (view: PolicyView) => PolicyForm,
  options: { onSaved?: (view: PolicyView) => void } = {},
): Promise<() => void> {
  const { ctx, host } = p;
  let view = await ctx.api.get<PolicyView>("/api/security/policy");
  const form = build(view);
  let baseline = "";
  const snapshot = (): string => JSON.stringify(form.read());
  const fill = (next: PolicyView): void => {
    view = next;
    form.fill(next);
    form.sync?.();
    baseline = snapshot();
    bar.setDirty(false);
  };
  const changed = (): void => {
    form.sync?.();
    bar.setDirty(snapshot() !== baseline);
  };
  const bar = applyBar({
    onReset: () => fill(view),
    onApply: async () => {
      try {
        const next = await ctx.api.put<PolicyView>("/api/security/policy", form.read());
        fill(next);
        options.onSaved?.(next);
      } catch (error) {
        ctx.toast.error(apiErrorMessage(error));
      }
    },
  });
  const page = h("div", { class: "syn-form" }, ...form.nodes);
  page.addEventListener("input", changed);
  page.addEventListener("change", changed);
  host.append(page, h("div", { class: "syn-spacer" }), bar.el);
  fill(view);

  const realtime = getRealtime(ctx.events);
  const reload = debounceTask(() => {
    void ctx.api
      .get<PolicyView>("/api/security/policy")
      .then((next) => {
        if (snapshot() === baseline) fill(next);
        else view = next;
      })
      .catch(() => undefined);
  }, 250);
  const stops = [
    realtime.on<{ part?: string }>("security.changed", (data) => {
      if (data?.part === "policy") reload.run();
    }),
    realtime.on<{ keys?: string[] }>("settings.changed", (data) => {
      if (data?.keys?.includes("requireTwoFactor")) reload.run();
    }),
    realtime.onResync(() => reload.run()),
  ];
  return () => {
    reload.cancel();
    for (const stop of stops) stop();
  };
}

// ---- Security ------------------------------------------------------------------

function renderSecurityPanel(p: PanelContext): Promise<() => void> {
  return policyPanel(p, (first) => {
    const idle = checkOption({
      label: "Sign out browsers after a period without activity",
      hint: "Each open desktop counts keyboard, mouse and touch input. App windows that RAST runs on the server stay signed in.",
    });
    const idleMinutes = numberField({ label: "Logout timer", value: first.policy.idleLogoutMinutes || 15, min: 1, max: 1440, unit: "minutes" });
    const clear = checkOption({
      label: "Sign everyone out when RAST restarts",
      hint: "After a restart or an update, every account signs in again.",
    });
    const lifetime = h("span", {});
    const cookies = checkOption({ label: "Send the sign-in cookie over HTTPS only (Secure cookies)", disabled: true });
    const proxies = h("div", { class: "syn-field-value" });
    const forwarded = h("span", {});

    return {
      nodes: [
        panelSection("Login Settings", [
          idle.el,
          h("div", { class: "syn-indent" }, idleMinutes.el),
          valueRow("Session lifetime", lifetime),
          hint("Activity extends a session up to this long. Set in the server configuration as session_ttl_hours."),
          clear.el,
        ]),
        panelSection("Web Protections", [
          checkOption({
            label: "Protect against cross-site request forgery (CSRF)",
            hint: "Always on: every change carries a token tied to its session.",
            checked: true,
            disabled: true,
          }).el,
          checkOption({
            label: "Send a Content Security Policy (CSP) header",
            hint: "Always on: pages load scripts from RAST only.",
            checked: true,
            disabled: true,
          }).el,
          checkOption({
            label: "Keep other websites from embedding RAST in a frame",
            hint: "Always on (frame-ancestors 'none'), which guards against clickjacking.",
            checked: true,
            disabled: true,
          }).el,
          cookies.el,
        ]),
        panelSection("Trusted Proxies", [
          hint("When RAST runs behind a proxy (Cloudflare Tunnel, nginx), it takes the visitor's address from the proxies listed here. Sign-in limits, Auto Block and the activity log use that address."),
          valueRow("Trusted proxies", proxies),
          valueRow("Forwarded addresses", forwarded),
          hint("Set in the server configuration as trusted_proxies."),
        ]),
      ],
      fill: (view) => {
        idle.input.checked = view.policy.idleLogoutMinutes > 0;
        idleMinutes.input.value = String(view.policy.idleLogoutMinutes || Number(idleMinutes.input.value) || 15);
        clear.input.checked = view.policy.clearSessionsOnStart;
        lifetime.textContent = `${view.sessionTtlHours} hours`;
        cookies.input.checked = view.secureCookies;
        const cookieHint = cookies.el.querySelector(".syn-hint") ?? cookies.el.appendChild(h("p", { class: "syn-hint is-under" }));
        cookieHint.textContent = view.secureCookies
          ? "On, from the server configuration (secure_cookies)."
          : "Off in the server configuration (secure_cookies). Turn it on when RAST is reached over HTTPS.";
        proxies.replaceChildren(...(view.trustedProxies.length ? view.trustedProxies.map((net) => h("code", { class: "syn-chip" }, net)) : [h("span", { class: "muted" }, "None: RAST uses the connecting address")]));
        forwarded.textContent = view.trustForwardedHeaders ? "Read from CF-Connecting-IP and X-Forwarded-For" : "Ignored";
      },
      sync: () => idleMinutes.setDisabled(!idle.input.checked),
      read: () => ({
        idleLogoutMinutes: idle.input.checked ? idleMinutes.value() : 0,
        clearSessionsOnStart: clear.input.checked,
      }),
    };
  });
}

// ---- Account ------------------------------------------------------------------

function renderAccountPanel(p: PanelContext): Promise<() => void> {
  return policyPanel(p, (first) => {
    const enforce = checkOption({ label: "Enforce 2-factor authentication for the following users" });
    const who = radioGroup({
      name: "sec-2fa-who",
      value: first.requireTwoFactor === "all" ? "all" : "admins",
      choices: [
        { value: "admins", label: "Administrators" },
        { value: "all", label: "All users" },
      ],
    });
    const lockout = checkOption({
      label: "Lock an account from an address after repeated failed sign-ins",
      hint: "Wrong passwords in a row from one address lock the account there for a while; its owner still signs in from other addresses. All addresses together get 10 tries in 15 minutes.",
    });
    const attempts = numberField({ label: "Failed sign-ins in a row", value: first.policy.lockoutAttempts, min: 3, max: 50 });
    const minutes = numberField({ label: "Lock the account for", value: first.policy.lockoutMinutes, min: 1, max: 1440, unit: "minutes" });
    const profileLink = h(
      "button",
      { class: "syn-link", type: "button", onClick: () => p.open("profile", "security") },
      "Profile",
    );
    return {
      nodes: [
        panelSection("2-Factor Authentication", [
          enforce.el,
          h("div", { class: "syn-indent" }, who.el),
          hint("Accounts without 2-factor authentication set it up the next time they sign in."),
          h("p", { class: "syn-note" }, h("strong", {}, "Note: "), "You can set up 2-factor authentication for your own account in ", profileLink, "."),
        ], { collapsible: true }),
        panelSection("Account Protection", [
          lockout.el,
          h("div", { class: "syn-indent" }, attempts.el, minutes.el),
          hint("Auto Block in the Protection tab turns away addresses that keep failing, across all accounts."),
        ], { collapsible: true }),
      ],
      fill: (view) => {
        enforce.input.checked = view.requireTwoFactor !== "off";
        who.set(view.requireTwoFactor === "all" ? "all" : "admins");
        lockout.input.checked = view.policy.lockoutEnabled;
        attempts.input.value = String(view.policy.lockoutAttempts);
        minutes.input.value = String(view.policy.lockoutMinutes);
      },
      sync: () => {
        who.setDisabled(!enforce.input.checked);
        attempts.setDisabled(!lockout.input.checked);
        minutes.setDisabled(!lockout.input.checked);
      },
      read: () => ({
        requireTwoFactor: enforce.input.checked ? who.value() : "off",
        lockoutEnabled: lockout.input.checked,
        lockoutAttempts: attempts.value(),
        lockoutMinutes: minutes.value(),
      }),
    };
  });
}

// ---- Advanced ------------------------------------------------------------------

const CPU_NAMES: Record<string, string> = {
  meltdown: "Meltdown",
  spectre_v1: "Spectre variant 1",
  spectre_v2: "Spectre variant 2",
  spec_store_bypass: "Speculative Store Bypass",
  l1tf: "L1 Terminal Fault",
  mds: "Microarchitectural Data Sampling",
  tsx_async_abort: "TSX Asynchronous Abort",
  itlb_multihit: "iTLB multihit",
  srbds: "Special Register Buffer Data Sampling",
  mmio_stale_data: "MMIO Stale Data",
  retbleed: "Retbleed",
  spec_rstack_overflow: "Speculative Return Stack Overflow",
  gather_data_sampling: "Gather Data Sampling (Downfall)",
  reg_file_data_sampling: "Register File Data Sampling",
  its: "Indirect Target Selection",
  tsa: "Transient Scheduler Attacks",
  vmscape: "VMScape",
  old_microcode: "Old microcode",
  indirect_target_selection: "Indirect Target Selection",
};

async function renderAdvancedPanel(p: PanelContext): Promise<() => void> {
  const { ctx, host } = p;
  const box = h("div", {});
  host.append(box);
  let view = await ctx.api.get<PolicyView>("/api/security/policy");
  const reload = debounceTask(() => {
    void ctx.api
      .get<PolicyView>("/api/security/policy")
      .then((next) => {
        view = next;
        draw(next);
      })
      .catch(() => undefined);
  }, 250);
  const jobs = jobTracker(p, () => reload.run());
  const microcodeAdvice = (v: PolicyView): Node | string => {
    const m = v.microcode;
    if (!m) return "A BIOS update from the computer's maker brings newer CPU microcode; a newer kernel can help too.";
    if (m.installed) return "The CPU microcode package is installed: a restart loads it. Flaws still listed after that need a BIOS update from the computer's maker or a newer kernel.";
    return h(
      "span",
      {},
      `The ${m.component} package brings newer CPU microcode; a restart loads it.`,
      installBox(p, jobs, { component: m.component, label: `Install ${m.component}`, jobId: m.jobId, onStarted: () => reload.run() }),
    );
  };
  const draw = (view: PolicyView): void => {
    const vulnerable = view.cpu.filter((issue) => issue.tone === "error").length;
    const mitigations = view.kernelMitigations;
    box.replaceChildren(
      panelSection("Spectre and Meltdown Protection", [
        hint(
          "The Linux kernel guards against CPU flaws such as Spectre and Meltdown. ",
          mitigations === "off"
            ? "This server starts with mitigations=off, so the protection is off for speed."
            : `This server starts with mitigations=${mitigations}.`,
        ),
        mitigations === "off" || vulnerable
          ? banner({
              kind: "warn",
              title: vulnerable ? `${vulnerable} flaw${vulnerable === 1 ? "" : "s"} without protection` : "Protection is off",
              message:
                mitigations === "off"
                  ? "Turn it on by removing mitigations=off from GRUB_CMDLINE_LINUX in /etc/default/grub, then sudo update-grub and a restart."
                  : "The kernel needs newer CPU microcode for these.",
            })
          : null,
        vulnerable && mitigations !== "off" ? h("div", { class: "syn-hint" }, microcodeAdvice(view)) : null,
        view.cpu.length
          ? h(
              "div",
              { class: "syn-table-wrap" },
              h(
                "table",
                { class: "syn-table" },
                h("thead", {}, h("tr", {}, h("th", {}, "CPU flaw"), h("th", {}, "Status"))),
                h(
                  "tbody",
                  {},
                  ...view.cpu.map((issue) =>
                    h(
                      "tr",
                      {},
                      h("td", {}, CPU_NAMES[issue.name] ?? issue.name.replace(/_/g, " ")),
                      h("td", {}, h("span", { class: "syn-status" }, h("span", { class: `syn-dot is-${issue.tone}` }), h("span", { class: "small" }, issue.status))),
                    ),
                  ),
                ),
              ),
            )
          : hint("The kernel lists no CPU flaws here."),
        hint("Read from /sys/devices/system/cpu/vulnerabilities, the kernel's own list."),
      ]),
    );
  };
  draw(view);
  const realtime = getRealtime(ctx.events);
  const stops = [
    realtime.on<{ part?: string }>("security.changed", (data) => {
      if (data?.part === "policy") reload.run();
    }),
    realtime.onResync(() => reload.run()),
  ];
  return () => {
    reload.cancel();
    jobs.stop();
    for (const stop of stops) stop();
  };
}
