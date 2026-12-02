// Control Panel → Profile: identity, display name, password, two-factor
// authentication, and active sessions.

import { apiErrorMessage } from "../../core/api";
import { badge, card, usageBar } from "../../core/components";
import { h } from "../../core/dom";
import { formatBytes, formatDateTime, relativeTime } from "../../core/format";
import { formField, passwordField, validatePassword, validateRequiredText, withButtonBusy } from "../../core/forms";
import { iconSvg } from "../../core/icons";
import type {
  MeResponse,
  SessionInfo,
  TwoFactorSetupResponse,
  TwoFactorStatus,
  WindowConsent,
  WindowConsentView,
} from "../../core/types";
import { confirmDialog, copyText, errorMessage, modal } from "../../core/ui";
import { debounceTask, getRealtime } from "../../core/realtime";
import { describeUserAgent, scrollToSection, type TabRenderContext } from "./common";

/** Each Control Panel profile page's "Revoke session" reopener (see below). */
const profileDialogs = new WeakMap<TabRenderContext, () => void>();

function downloadRecoveryCodes(username: string, codes: string[]): void {
  const text = [
    `RAST Two-Factor Recovery Codes (@${username})`,
    `Generated: ${new Date().toISOString()}`,
    "Each code can be used once if you lose access to your authenticator app.",
    "",
    ...codes,
    "",
  ].join("\n");
  const blob = new Blob([text], { type: "text/plain;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = `rast-recovery-codes-${username}.txt`;
  a.click();
  window.setTimeout(() => URL.revokeObjectURL(url), 1000);
}

export async function renderProfileTab(tab: TabRenderContext): Promise<() => void> {
  const { ctx, host, actions } = tab;
  const me = await ctx.api.get<MeResponse>("/api/auth/me");
  const user = me.user;

  host.replaceChildren();
  actions.replaceChildren();
  const intro = h(
    "div",
    { class: "cp-intro" },
    h("h2", { class: "cp-intro-title" }, "Your profile"),
    h(
      "p",
      { class: "cp-intro-detail muted" },
      "Update how you appear on RAST, manage your password and two-factor authentication, and review where you are signed in.",
    ),
  );
  host.appendChild(intro);

  // ---------------------------------------------------------------- identity
  const identity = h("div", { class: "identity" });
  const details = h("dl", { class: "kv compact" });
  const drawAccount = (u: MeResponse["user"]): void => {
    identity.replaceChildren(
      h("div", { class: "avatar avatar-xl" }, (u.displayName || u.username).slice(0, 1).toUpperCase()),
      h(
        "div",
        { class: "identity-text" },
        h("div", { class: "identity-name" }, u.displayName || u.username),
        h("div", { class: "identity-meta small muted" }, `@${u.username} · ${u.role === "admin" ? "Administrator" : "User"}`),
        h(
          "div",
          { class: "row wrap identity-badges" },
          badge(u.role === "admin" ? "Administrator" : "User", u.role === "admin" ? "info" : "neutral"),
          u.active ? badge("Active", "ok") : badge("Disabled", "neutral"),
          u.twoFactorEnabled ? badge("2FA enabled", "ok") : null,
          u.mustChangePassword ? badge("Password change required", "warn") : null,
        ),
      ),
    );
    details.replaceChildren(
      h("dt", {}, "Storage quota"),
      h("dd", {}, usageBar(u.usedBytes, u.quotaBytes, { unlimitedLabel: "no quota" })),
      h("dt", {}, "Last sign-in"),
      h("dd", {}, u.lastLoginAt ? `${relativeTime(u.lastLoginAt)} (${formatDateTime(u.lastLoginAt)})` : "Never"),
      h("dt", {}, "Account created"),
      h("dd", {}, formatDateTime(u.createdAt)),
      h("dt", {}, "Quota"),
      h("dd", {}, u.quotaBytes > 0 ? formatBytes(u.quotaBytes) : "Unlimited"),
    );
  };
  drawAccount(user);

  const accountCard = card({
    title: "Account",
    subtitle: "Read-only account details",
    children: [identity, details],
  });

  // ------------------------------------------------------------ display name
  const displayInput = h("input", {
    class: "input",
    type: "text",
    value: user.displayName,
    autocomplete: "name",
    ariaLabel: "Display name",
  });
  const displayField = formField({
    label: "Display name",
    control: displayInput,
    required: true,
    hint: "Shown in the taskbar, user menus and activity logs.",
  });
  const displaySaved = h("span", { class: "saved-note small", ariaLive: "polite" });
  const saveDisplay = h("button", { class: "btn btn-primary", type: "button" }, "Save profile");
  saveDisplay.addEventListener("click", () => {
    const error = validateRequiredText(displayInput.value, "Display name", 64);
    if (error) {
      displayField.setError(error);
      displayInput.focus();
      return;
    }
    displayField.setError(null);
    void withButtonBusy(saveDisplay, "Saving…", async () => {
      try {
        await ctx.api.patch(`/api/users/${user.id}`, { displayName: displayInput.value.trim() });
        await ctx.refreshUser();
        displaySaved.textContent = "Saved";
        window.setTimeout(() => {
          displaySaved.textContent = "";
        }, 2400);
        ctx.toast.success("Display name updated");
        void reloadIdentity();
      } catch (error) {
        displayField.setError(apiErrorMessage(error));
      }
    });
  });
  const displayCard = card({
    title: "Profile",
    subtitle: "How your name appears across the workspace",
    children: [displayField.el, h("div", { class: "row wrap form-actions" }, saveDisplay, displaySaved)],
  });

  // ---------------------------------------------------------------- password
  const current = h("input", {
    class: "input",
    type: "password",
    autocomplete: "current-password",
    ariaLabel: "Current password",
  });
  const currentField = formField({ label: "Current password", control: current, required: true });
  const next = passwordField({ label: "New password", autocomplete: "new-password", required: true, showStrength: true });
  const confirm = h("input", {
    class: "input",
    type: "password",
    autocomplete: "new-password",
    ariaLabel: "Confirm new password",
  });
  const confirmField = formField({ label: "Confirm new password", control: confirm, required: true });
  const passwordButton = h("button", { class: "btn btn-primary", type: "button" }, "Change password");
  passwordButton.addEventListener("click", () => {
    currentField.setError(null);
    next.setError(null);
    confirmField.setError(null);
    let invalid = false;
    if (!current.value) {
      currentField.setError("Enter your current password");
      invalid = true;
    }
    const policyError = validatePassword(next.value());
    if (policyError) {
      next.setError(policyError);
      invalid = true;
    }
    if (next.value() !== confirm.value) {
      confirmField.setError("Passwords do not match");
      invalid = true;
    }
    if (invalid) return;
    void withButtonBusy(passwordButton, "Updating…", async () => {
      try {
        await ctx.api.post("/api/auth/password", {
          currentPassword: current.value,
          newPassword: next.value(),
        });
        current.value = "";
        next.reset();
        confirm.value = "";
        ctx.toast.success("Password changed. Other sessions were signed out.");
        void loadSessions();
      } catch (error) {
        currentField.setError(apiErrorMessage(error));
      }
    });
  });
  const passwordCard = card({
    title: "Password",
    subtitle: "Changing your password signs out all other sessions",
    children: [
      currentField.el,
      next.el,
      confirmField.el,
      h("div", { class: "row wrap form-actions" }, passwordButton),
    ],
  });

  // ------------------------------------------------ two-factor authentication
  const twoFactorHost = h(
    "div",
    { class: "twofa-host" },
    h("div", { class: "loading-block" }, h("span", { class: "spinner" })),
  );
  const twoFactorCard = card({
    title: "Two-factor authentication (2FA)",
    subtitle: "Protect your account with an authenticator app and one-time recovery codes",
    children: [twoFactorHost],
  });
  twoFactorCard.id = "security";

  function showRecoveryCodesModal(codes: string[], title = "Save your recovery codes"): void {
    const grid = h("div", { class: "recovery-codes-grid" });
    for (const code of codes) {
      grid.appendChild(h("code", { class: "recovery-code-item mono" }, code));
    }
    const copyBtn = h(
      "button",
      {
        class: "btn btn-sm",
        type: "button",
        onClick: () => {
          void copyText(codes.join("\n")).then((ok) => {
            ctx.toast[ok ? "success" : "error"](ok ? "Recovery codes copied" : "Copy failed");
          });
        },
      },
      iconSvg("copy", 14),
      "Copy all",
    );
    const dlBtn = h(
      "button",
      {
        class: "btn btn-sm",
        type: "button",
        onClick: () => downloadRecoveryCodes(user.username, codes),
      },
      iconSvg("download", 14),
      "Download .txt",
    );
    modal({
      within: ctx.root,
      title,
      body: h(
        "div",
        { class: "twofa-modal-body" },
        h(
          "p",
          { class: "muted small" },
          "Store these one-time codes somewhere safe (like a password manager). They will not be shown again.",
        ),
        grid,
        h("div", { class: "row wrap gap-sm" }, copyBtn, dlBtn),
      ),
      actions: [{ label: "I saved them", variant: "primary", onClick: (close) => close() }],
    });
  }

  async function openEnableTwoFactorModal(): Promise<void> {
    let setup: TwoFactorSetupResponse;
    try {
      setup = await ctx.api.post<TwoFactorSetupResponse>("/api/auth/2fa/setup");
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
      return;
    }

    const qrBox = h("div", { class: "twofa-qr-box" });
    qrBox.innerHTML = setup.qrSvg;

    const copySecretBtn = h(
      "button",
      {
        class: "btn btn-sm",
        type: "button",
        onClick: () => {
          void copyText(setup.secret).then((ok) => {
            ctx.toast[ok ? "success" : "error"](ok ? "Secret key copied" : "Copy failed");
          });
        },
      },
      iconSvg("copy", 14),
      "Copy key",
    );

    const codeInput = h("input", {
      class: "input mono auth-otp-input",
      type: "text",
      inputMode: "numeric",
      autocomplete: "one-time-code",
      placeholder: "123 456",
      ariaLabel: "6-digit authenticator code",
    });
    const codeField = formField({
      label: "Verify 6-digit code",
      control: codeInput,
      required: true,
      hint: "Enter the current 6-digit code shown in your authenticator app.",
    });
    // The server asks for the password too: a session alone cannot turn 2FA on.
    const pwInput = h("input", {
      class: "input",
      type: "password",
      autocomplete: "current-password",
      ariaLabel: "Current password",
    });
    const pwField = formField({ label: "Current password", control: pwInput, required: true });

    const body = h(
      "div",
      { class: "twofa-modal-body" },
      h(
        "p",
        { class: "muted small" },
        "Scan this QR code with Google Authenticator, Microsoft Authenticator, 1Password, Bitwarden, Authy, or Apple Passwords.",
      ),
      qrBox,
      h(
        "div",
        { class: "twofa-secret-row" },
        h(
          "div",
          { class: "twofa-secret-text" },
          h("span", { class: "small muted" }, "Manual setup key"),
          h("code", { class: "mono small" }, setup.secret),
        ),
        copySecretBtn,
      ),
      codeField.el,
      pwField.el,
    );

    modal({
      within: ctx.root,
      title: "Enable two-factor authentication",
      body,
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: "Activate 2FA",
          variant: "primary",
          keepOpen: true,
          onClick: async (close) => {
            codeField.setError(null);
            pwField.setError(null);
            const code = codeInput.value.trim();
            if (!code) {
              codeField.setError("Enter the 6-digit code from your app");
              codeInput.focus();
              return;
            }
            if (!pwInput.value) {
              pwField.setError("Enter your current password");
              pwInput.focus();
              return;
            }
            try {
              const res = await ctx.api.post<{ enabled: boolean; recoveryCodes: string[] }>(
                "/api/auth/2fa/confirm",
                { code, password: pwInput.value },
              );
              close();
              ctx.toast.success("Two-factor authentication enabled");
              void reloadAll();
              showRecoveryCodesModal(res.recoveryCodes);
            } catch (error) {
              if (/password/i.test(apiErrorMessage(error))) {
                pwField.setError(apiErrorMessage(error));
                pwInput.select();
                pwInput.focus();
              } else {
                codeField.setError(apiErrorMessage(error));
                codeInput.select();
                codeInput.focus();
              }
            }
          },
        },
      ],
    });
    window.setTimeout(() => codeInput.focus(), 60);
  }

  function openRegenerateCodesModal(): void {
    const pwInput = h("input", {
      class: "input",
      type: "password",
      autocomplete: "current-password",
      ariaLabel: "Current password",
    });
    const pwField = formField({
      label: "Current password",
      control: pwInput,
      required: true,
      hint: "Generating new recovery codes invalidates all previous unused codes.",
    });
    const codeInput = h("input", {
      class: "input mono auth-otp-input",
      type: "text",
      autocomplete: "one-time-code",
      placeholder: "123 456 or XXXX-XXXX",
      ariaLabel: "Authenticator or recovery code",
    });
    const codeField = formField({
      label: "Authenticator or recovery code",
      control: codeInput,
      required: true,
    });
    modal({
      within: ctx.root,
      title: "Regenerate recovery codes",
      body: h("div", { class: "twofa-modal-body" }, pwField.el, codeField.el),
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: "Regenerate codes",
          variant: "primary",
          keepOpen: true,
          onClick: async (close) => {
            pwField.setError(null);
            codeField.setError(null);
            if (!pwInput.value) {
              pwField.setError("Enter your current password");
              pwInput.focus();
              return;
            }
            const code = codeInput.value.trim();
            if (!code) {
              codeField.setError("Enter a 6-digit or recovery code");
              codeInput.focus();
              return;
            }
            try {
              const res = await ctx.api.post<{ recoveryCodes: string[] }>(
                "/api/auth/2fa/recovery-codes",
                { password: pwInput.value, code },
              );
              close();
              ctx.toast.success("New recovery codes generated");
              void loadTwoFactor(true);
              showRecoveryCodesModal(res.recoveryCodes, "Your new recovery codes");
            } catch (error) {
              if (/password/i.test(apiErrorMessage(error))) {
                pwField.setError(apiErrorMessage(error));
                pwInput.focus();
              } else {
                codeField.setError(apiErrorMessage(error));
                codeInput.focus();
              }
            }
          },
        },
      ],
    });
    window.setTimeout(() => pwInput.focus(), 60);
  }

  function openDisableTwoFactorModal(): void {
    const pwInput = h("input", {
      class: "input",
      type: "password",
      autocomplete: "current-password",
      ariaLabel: "Current password",
    });
    const pwField = formField({ label: "Current password", control: pwInput, required: true });
    const codeInput = h("input", {
      class: "input mono auth-otp-input",
      type: "text",
      autocomplete: "one-time-code",
      placeholder: "123 456 or XXXX-XXXX",
      ariaLabel: "Authenticator or recovery code",
    });
    const codeField = formField({
      label: "Authenticator or recovery code",
      control: codeInput,
      required: true,
    });
    modal({
      within: ctx.root,
      title: "Disable two-factor authentication",
      body: h(
        "div",
        { class: "twofa-modal-body" },
        h("p", { class: "muted small" }, "Confirm your password and a valid 2FA code to turn off two-factor authentication."),
        pwField.el,
        codeField.el,
      ),
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: "Disable 2FA",
          variant: "danger",
          keepOpen: true,
          onClick: async (close) => {
            pwField.setError(null);
            codeField.setError(null);
            if (!pwInput.value) {
              pwField.setError("Enter your current password");
              pwInput.focus();
              return;
            }
            if (!codeInput.value.trim()) {
              codeField.setError("Enter a 6-digit or recovery code");
              codeInput.focus();
              return;
            }
            try {
              await ctx.api.post("/api/auth/2fa/disable", {
                password: pwInput.value,
                code: codeInput.value.trim(),
              });
              close();
              ctx.toast.success("Two-factor authentication disabled");
              void reloadAll();
            } catch (error) {
              codeField.setError(apiErrorMessage(error));
            }
          },
        },
      ],
    });
    window.setTimeout(() => pwInput.focus(), 60);
  }

  async function loadTwoFactor(quiet = false): Promise<void> {
    if (!quiet) {
      twoFactorHost.replaceChildren(h("div", { class: "loading-block" }, h("span", { class: "spinner" })));
    }
    try {
      const status = await ctx.api.get<TwoFactorStatus>("/api/auth/2fa");
      if (!status.enabled) {
        twoFactorHost.replaceChildren(
          h(
            "div",
            { class: "twofa-status-block" },
            h(
              "div",
              { class: "row wrap gap-sm" },
              badge("Not enabled", "neutral"),
              h("span", { class: "small muted" }, "Adds a 6-digit code check when signing in with your password."),
            ),
            h(
              "div",
              { class: "row wrap form-actions" },
              h(
                "button",
                {
                  class: "btn btn-primary",
                  type: "button",
                  onClick: () => void openEnableTwoFactorModal(),
                },
                iconSvg("shield", 15),
                "Enable 2FA",
              ),
            ),
          ),
        );
      } else {
        twoFactorHost.replaceChildren(
          h(
            "div",
            { class: "twofa-status-block" },
            h(
              "div",
              { class: "row wrap gap-sm" },
              badge("Enabled", "ok"),
              status.required ? badge("Required by policy", "info") : null,
              status.confirmedAt
                ? h("span", { class: "small muted" }, `Activated ${formatDateTime(status.confirmedAt)}`)
                : null,
            ),
            h(
              "dl",
              { class: "kv compact" },
              h("dt", {}, "Method"),
              h("dd", {}, "Authenticator app (TOTP)"),
              h("dt", {}, "Recovery codes"),
              h(
                "dd",
                {},
                status.recoveryCodesRemaining > 0
                  ? `${status.recoveryCodesRemaining} unused code${status.recoveryCodesRemaining === 1 ? "" : "s"} remaining`
                  : badge("None left — regenerate now", "warn"),
              ),
            ),
            h(
              "div",
              { class: "row wrap form-actions" },
              h(
                "button",
                { class: "btn btn-sm", type: "button", onClick: () => openRegenerateCodesModal() },
                iconSvg("refresh", 14),
                "Regenerate recovery codes",
              ),
              status.required
                ? h(
                    "span",
                    { class: "small muted" },
                    "Required by server policy — contact an administrator to reset.",
                  )
                : h(
                    "button",
                    { class: "btn btn-sm btn-danger", type: "button", onClick: () => openDisableTwoFactorModal() },
                    "Disable 2FA",
                  ),
            ),
          ),
        );
      }
    } catch (error) {
      if (quiet) return;
      twoFactorHost.replaceChildren(
        h(
          "div",
          { class: "error-state inline-state" },
          h("div", { class: "error-title" }, "Could not load 2FA status"),
          h("div", { class: "error-detail" }, errorMessage(error)),
          h("button", { class: "btn btn-sm", type: "button", onClick: () => void loadTwoFactor() }, "Retry"),
        ),
      );
    }
  }

  // ---------------------------------------------------------------- sessions
  const sessionsCard = card({
    title: "Active sessions",
    subtitle: "Devices currently signed in to your account",
    actions: [
      h(
        "button",
        { class: "btn btn-sm btn-danger", type: "button", onClick: () => void revokeOtherSessions() },
        "Sign out others",
      ),
    ],
    children: [h("div", { class: "sessions-host" }, h("div", { class: "loading-block" }, h("span", { class: "spinner" })))],
  });
  sessionsCard.id = "sessions";
  const sessionsHost = sessionsCard.querySelector<HTMLElement>(".sessions-host");

  // --------------------------------------------------------- window consents
  // Apps (RAST AI) that open File Station, Mail, Resource Monitor or Activity
  // Logs windows as this account on the server: each pair allowed here.
  const consentsHost = h("div", { class: "consents-host" });
  const allowButton = h(
    "button",
    { class: "btn btn-sm btn-primary", type: "button", onClick: () => void openAllowWindowModal() },
    "Allow an app",
  );
  const consentsCard = card({
    title: "Apps that open windows as you",
    subtitle: "Each app opens only the windows you allow, for 12 hours at a time",
    actions: [allowButton],
    children: [consentsHost],
  });
  consentsCard.id = "window-consents";
  const consentsWrap = h("div", { class: "cp-span-2", hidden: true }, consentsCard);
  let consentView: WindowConsentView = { consents: [], callers: [], apps: [] };

  // ------------------------------------------------------------------ layout
  const grid = h(
    "div",
    { class: "cp-grid" },
    accountCard,
    displayCard,
    passwordCard,
    twoFactorCard,
    consentsWrap,
    h("div", { class: "cp-span-2" }, sessionsCard),
  );
  host.appendChild(grid);

  // -------------------------------------------------------------- behaviour
  async function loadSessions(quiet = false): Promise<void> {
    if (!sessionsHost) return;
    if (!quiet) sessionsHost.replaceChildren(h("div", { class: "loading-block" }, h("span", { class: "spinner" }), h("span", { class: "muted" }, "Loading sessions…")));
    try {
      const sessions = await ctx.api.get<SessionInfo[]>("/api/auth/sessions");
      sessionsHost.replaceChildren();
      if (sessions.length === 0) {
        sessionsHost.appendChild(h("div", { class: "table-empty" }, "No active sessions."));
        return;
      }
      const list = h("div", { class: "session-list", role: "list" });
      for (const session of sessions) {
        list.appendChild(sessionRow(session));
      }
      sessionsHost.appendChild(
        h(
          "div",
          {},
          h("div", { class: "small muted session-count" }, `${sessions.length} active session${sessions.length === 1 ? "" : "s"}`),
          list,
        ),
      );
    } catch (error) {
      if (quiet) return;
      sessionsHost.replaceChildren(
        h(
          "div",
          { class: "error-state inline-state" },
          h("div", { class: "error-title" }, "Could not load sessions"),
          h("div", { class: "error-detail" }, errorMessage(error)),
          h("button", { class: "btn btn-sm", type: "button", onClick: () => void loadSessions() }, "Retry"),
        ),
      );
    }
  }

  function sessionRow(session: SessionInfo): HTMLElement {
    const isCurrent = session.current === true;
    const revoke = h(
      "button",
      {
        class: "btn btn-sm btn-danger",
        type: "button",
        ariaLabel: "Revoke this session",
        onClick: () => void revokeSession(session),
      },
      "Revoke",
    );
    if (isCurrent) {
      revoke.disabled = true;
      revoke.title = "This is your current session. Use Sign out to end it.";
    }
    return h(
      "div",
      { class: "session-row", role: "listitem" },
      h("span", { class: "session-icon" }, iconSvg("monitor", 18)),
      h(
        "div",
        { class: "session-main" },
        h(
          "div",
          { class: "session-title" },
          describeUserAgent(session.userAgent),
          isCurrent ? badge("This device", "ok") : null,
        ),
        h(
          "div",
          { class: "session-meta small muted" },
          `${session.ip || "unknown IP"} · last active ${relativeTime(session.lastSeenAt)} · signed in ${formatDateTime(session.createdAt)}`,
        ),
      ),
      h("div", { class: "session-actions" }, revoke),
    );
  }

  async function revokeSession(session: SessionInfo): Promise<void> {
    const ok = await confirmDialog({
      title: "Revoke session",
      message: `Sign out the session from ${session.ip || "this device"}? The device will need to sign in again.`,
      confirmLabel: "Revoke session",
      danger: true,
      session: ctx.dialog("session-revoke", { sessionId: session.id }),
    });
    if (!ok) return;
    try {
      await ctx.api.del(`/api/auth/sessions/${encodeURIComponent(session.id)}`);
      ctx.toast.success("Session revoked");
      void loadSessions();
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
    }
  }

  async function revokeOtherSessions(): Promise<void> {
    const ok = await confirmDialog({
      within: ctx.root,
      title: "Sign out other sessions",
      message: "Sign out every session except this one? Other devices will need to sign in again.",
      confirmLabel: "Sign out others",
      danger: true,
    });
    if (!ok) return;
    try {
      await ctx.api.del("/api/auth/sessions");
      ctx.toast.success("Other sessions signed out");
      void loadSessions();
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
    }
  }

  function drawConsents(view: WindowConsentView): void {
    consentView = view;
    consentsWrap.hidden = view.callers.length === 0 && view.consents.length === 0;
    allowButton.hidden = view.callers.length === 0 || view.apps.length === 0;
    if (view.consents.length === 0) {
      consentsHost.replaceChildren(h("div", { class: "table-empty" }, "Apps you allow show here."));
      return;
    }
    consentsHost.replaceChildren(
      h("div", { class: "session-list", role: "list" }, ...view.consents.map(consentRow)),
    );
  }

  function consentRow(consent: WindowConsent): HTMLElement {
    return h(
      "div",
      { class: "session-row", role: "listitem" },
      h("span", { class: "session-icon" }, iconSvg("monitor", 18)),
      h(
        "div",
        { class: "session-main" },
        h("div", { class: "session-title" }, `${consent.callerName} → ${consent.appName}`),
        h("div", { class: "session-meta small muted" }, `Allowed ${formatDateTime(consent.createdAt)}`),
      ),
      h(
        "div",
        { class: "session-actions" },
        h(
          "button",
          {
            class: "btn btn-sm btn-danger",
            type: "button",
            ariaLabel: `Withdraw ${consent.callerName} → ${consent.appName}`,
            onClick: () => void withdrawConsent(consent),
          },
          "Withdraw",
        ),
      ),
    );
  }

  async function loadConsents(): Promise<void> {
    try {
      drawConsents(await ctx.api.get<WindowConsentView>("/api/auth/window-consents"));
    } catch {
      consentsWrap.hidden = true;
    }
  }

  async function withdrawConsent(consent: WindowConsent): Promise<void> {
    const ok = await confirmDialog({
      within: ctx.root,
      title: "Withdraw",
      message: `${consent.callerName} stops opening ${consent.appName} windows as you, and the ones open now close.`,
      confirmLabel: "Withdraw",
      danger: true,
    });
    if (!ok) return;
    try {
      drawConsents(
        await ctx.api.del<WindowConsentView>(
          `/api/auth/window-consents/${encodeURIComponent(consent.caller)}/${encodeURIComponent(consent.app)}`,
        ),
      );
      ctx.toast.success("Withdrawn");
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
    }
  }

  async function openAllowWindowModal(): Promise<void> {
    let twoFactorOn = false;
    try {
      twoFactorOn = (await ctx.api.get<TwoFactorStatus>("/api/auth/2fa")).enabled;
    } catch {
      /* the server says so when the code is needed */
    }
    const select = (options: { id: string; name: string }[]): HTMLSelectElement =>
      h("select", { class: "input" }, ...options.map((o) => h("option", { value: o.id }, o.name))) as HTMLSelectElement;
    const callerSelect = select(consentView.callers);
    const appSelect = select(consentView.apps);
    const pwInput = h("input", {
      class: "input",
      type: "password",
      autocomplete: "current-password",
      ariaLabel: "Current password",
    });
    const pwField = formField({ label: "Current password", control: pwInput, required: true });
    const codeInput = h("input", {
      class: "input mono auth-otp-input",
      type: "text",
      autocomplete: "one-time-code",
      placeholder: "123 456 or XXXX-XXXX",
      ariaLabel: "Authenticator or recovery code",
    });
    const codeField = formField({ label: "Authenticator or recovery code", control: codeInput, required: true });
    modal({
      within: ctx.root,
      title: "Allow an app",
      body: h(
        "div",
        { class: "twofa-modal-body" },
        formField({ label: "App", control: callerSelect }).el,
        formField({
          label: "May open windows of",
          control: appSelect,
          hint: "It acts in that app as you, on the server, for 12 hours per window.",
        }).el,
        pwField.el,
        twoFactorOn ? codeField.el : null,
      ),
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: "Allow",
          variant: "primary",
          keepOpen: true,
          onClick: async (close) => {
            pwField.setError(null);
            codeField.setError(null);
            if (!pwInput.value) {
              pwField.setError("Enter your current password");
              pwInput.focus();
              return;
            }
            const code = codeInput.value.trim();
            if (twoFactorOn && !code) {
              codeField.setError("Enter a 6-digit or recovery code");
              codeInput.focus();
              return;
            }
            try {
              drawConsents(
                await ctx.api.post<WindowConsentView>("/api/auth/window-consents", {
                  caller: callerSelect.value,
                  app: appSelect.value,
                  password: pwInput.value,
                  code,
                }),
              );
              close();
              ctx.toast.success("Allowed");
            } catch (error) {
              if (/password/i.test(apiErrorMessage(error)) || !twoFactorOn) {
                pwField.setError(apiErrorMessage(error));
                pwInput.focus();
              } else {
                codeField.setError(apiErrorMessage(error));
                codeInput.focus();
              }
            }
          },
        },
      ],
    });
    window.setTimeout(() => pwInput.focus(), 60);
  }

  async function reloadIdentity(): Promise<void> {
    try {
      const fresh = await ctx.api.get<MeResponse>("/api/auth/me");
      if (displayInput.value === user.displayName && document.activeElement !== displayInput) {
        displayInput.value = fresh.user.displayName;
      }
      Object.assign(user, fresh.user);
      drawAccount(user);
    } catch {
      /* tray already refreshed */
    }
  }

  async function reloadAll(): Promise<void> {
    await Promise.all([reloadIdentity(), loadTwoFactor(true), loadSessions(), loadConsents()]);
  }

  profileDialogs.get(tab)?.();
  profileDialogs.set(
    tab,
    ctx.onDialog("session-revoke", (params) => {
      const sessionId = ((params ?? {}) as { sessionId?: unknown }).sessionId;
      if (typeof sessionId !== "string") return;
      void ctx.api
        .get<SessionInfo[]>("/api/auth/sessions")
        .then((sessions) => {
          const found = sessions.find((candidate) => candidate.id === sessionId);
          if (found) void revokeSession(found);
        })
        .catch(() => undefined);
    }),
  );

  const realtime = getRealtime(ctx.events);
  const refreshSessions = debounceTask(() => {
    void loadSessions(true);
    void loadConsents();
  }, 300);
  const refreshAccount = debounceTask(() => {
    void reloadIdentity();
    void loadTwoFactor(true);
  }, 300);
  const mine = (data: { userId?: number } | null | undefined): boolean => !data?.userId || data.userId === user.id;
  const stops = [
    realtime.on<{ userId?: number }>("session.changed", (data) => {
      if (mine(data)) refreshSessions.run();
    }),
    realtime.on<{ userId?: number }>("user.changed", (data) => {
      if (mine(data)) refreshAccount.run();
    }),
    realtime.on("access.changed", () => refreshSessions.run()),
    realtime.on<{ userId?: number }>("file.quota", (data) => {
      if (mine(data)) refreshAccount.run();
    }),
    realtime.onResync(() => {
      refreshSessions.run();
      refreshAccount.run();
    }),
  ];
  // "Last active" times move without an event: look again each minute.
  const tick = window.setInterval(() => {
    if (!document.hidden && host.isConnected) refreshSessions.run();
  }, 60_000);
  stops.push(() => window.clearInterval(tick));

  await Promise.all([loadTwoFactor(), loadSessions(), loadConsents()]);
  scrollToSection(host, tab.section);
  return () => {
    profileDialogs.get(tab)?.();
    profileDialogs.delete(tab);
    refreshSessions.cancel();
    refreshAccount.cancel();
    for (const stop of stops) stop();
  };
}
