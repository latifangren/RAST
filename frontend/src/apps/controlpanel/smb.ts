// Control Panel → Samba (SMB): admin-only management of RAST-managed SMB
// shares (`/etc/samba/smb.rast.conf`) and Samba user passwords via the
// privileged storage helper. Never edits `/etc/samba/smb.casa.conf`.

import { badge, card } from "../../core/components";
import { h } from "../../core/dom";
import { formField } from "../../core/forms";
import { confirmDialog, errorMessage, modal } from "../../core/ui";
import {
  notifyError,
  pageIntro,
  sectionErrorState,
  type TabRenderContext,
} from "./common";

interface SmbStatusDto {
  available: boolean;
  serviceActive: boolean;
  includeMode: string;
  rastConfExists: boolean;
  casaConfExists: boolean;
  testparmOk: boolean;
  testparmError?: string | null;
}

interface SmbStatusResponse {
  helperAvailable: boolean;
  helperError?: string;
  status: SmbStatusDto;
}

interface SmbShareDto {
  id: string;
  shareName: string;
  hostRootId: string;
  rootLabel: string;
  rootStatus: string;
  relativePath: string;
  resolvedPath: string;
  comment: string;
  readOnly: boolean;
  guestOk: boolean;
  browseable: boolean;
  validUsers: string[];
  enabled: boolean;
  createdAt: number;
  updatedAt: number;
}

interface SmbAccountDto {
  username: string;
  note: string;
  enabled: boolean;
  updatedAt: number;
}

interface HostRootDto {
  id: string;
  label: string;
  kind: string;
  path: string;
  mode: string;
  status: string;
}

export async function renderSmbTab(tab: TabRenderContext): Promise<() => void> {
  const { ctx, host, actions } = tab;
  host.replaceChildren();
  actions.replaceChildren();

  let disposed = false;
  let loadToken = 0;

  const content = h("div", { class: "col" });
  host.append(
    pageIntro(
      null,
      "Export approved Host Files folders over Samba (SMB) with least-privilege settings. Configuration is validated with testparm and written only to /etc/samba/smb.rast.conf.",
    ),
    content,
  );

  let latestAccounts: SmbAccountDto[] = [];
  let latestEligibleUsers: string[] = [];
  let latestRoots: HostRootDto[] = [];
  let latestHelperAvailable = false;

  const refreshBtn = h(
    "button",
    { class: "btn btn-sm", type: "button", onClick: () => void load() },
    "Refresh",
  );
  const applyBtn = h(
    "button",
    {
      class: "btn btn-sm",
      type: "button",
      onClick: async () => {
        try {
          await ctx.api.post("/api/admin/smb/apply", {});
          ctx.toast.success("Applied RAST SMB share configuration.");
          await load();
        } catch (err) {
          notifyError(ctx, err);
        }
      },
    },
    "Apply to Samba",
  ) as HTMLButtonElement;
  const addShareBtn = h(
    "button",
    {
      class: "btn btn-sm btn-primary",
      type: "button",
      onClick: () => openShareModal(null),
    },
    "+ Add SMB Share",
  );
  const addAccountBtn = h(
    "button",
    {
      class: "btn btn-sm",
      type: "button",
      onClick: () => openAccountModal(),
    },
    "Set SMB Password…",
  );

  actions.append(addShareBtn, addAccountBtn, applyBtn, refreshBtn);

  function openShareModal(existing: SmbShareDto | null): void {
    const registeredRoots = latestRoots.filter((r) => r.kind === "registered");
    if (!existing && registeredRoots.length === 0) {
      ctx.toast.info(
        "Register at least one Host Files root in Storage/Files before creating an SMB share.",
      );
      return;
    }

    const nameInput = h("input", {
      class: "input",
      type: "text",
      value: existing?.shareName ?? "",
      placeholder: "Media",
      disabled: !!existing,
    }) as HTMLInputElement;

    const rootSelect = h(
      "select",
      { class: "input", disabled: !!existing },
      ...registeredRoots.map((r) =>
        h(
          "option",
          {
            value: r.id,
            selected: existing ? existing.hostRootId === r.id : false,
          },
          `${r.label} (${r.path} · ${r.mode})`,
        ),
      ),
    ) as HTMLSelectElement;

    const relInput = h("input", {
      class: "input",
      type: "text",
      value: existing?.relativePath ?? "/",
      placeholder: "/ or /Movies",
      disabled: !!existing,
    }) as HTMLInputElement;

    const commentInput = h("input", {
      class: "input",
      type: "text",
      value: existing?.comment ?? "",
      placeholder: "Home media folder",
    }) as HTMLInputElement;

    const readOnlyCheck = h("input", {
      type: "checkbox",
      checked: existing ? existing.readOnly : true,
    }) as HTMLInputElement;
    const guestOkCheck = h("input", {
      type: "checkbox",
      checked: existing ? existing.guestOk : false,
    }) as HTMLInputElement;
    const browseableCheck = h("input", {
      type: "checkbox",
      checked: existing ? existing.browseable : true,
    }) as HTMLInputElement;
    const enabledCheck = h("input", {
      type: "checkbox",
      checked: existing ? existing.enabled : true,
    }) as HTMLInputElement;

    const initialUsers = existing
      ? existing.validUsers.join(", ")
      : latestAccounts.filter((a) => a.enabled).map((a) => a.username).join(", ");
    const usersInput = h("input", {
      class: "input",
      type: "text",
      value: initialUsers,
      placeholder: "ubuntu",
    }) as HTMLInputElement;

    const formErr = h("div", { class: "banner banner-error", hidden: true });
    const body = h(
      "div",
      { class: "col" },
      formField({ label: "Share name", control: nameInput, required: true }).el,
      !existing ? formField({ label: "Host root", control: rootSelect }).el : null,
      !existing ? formField({ label: "Subfolder inside root", control: relInput }).el : null,
      formField({ label: "Comment (optional)", control: commentInput }).el,
      formField({ label: "Allowed Samba users (comma-separated)", control: usersInput }).el,
      h(
        "label",
        { class: "row gap-2" },
        readOnlyCheck,
        h("span", {}, "Read-only (recommended default)"),
      ),
      h(
        "label",
        { class: "row gap-2" },
        guestOkCheck,
        h("span", {}, "Allow guest access (not recommended unless needed)"),
      ),
      h(
        "label",
        { class: "row gap-2" },
        browseableCheck,
        h("span", {}, "Visible when browsing network shares"),
      ),
      h(
        "label",
        { class: "row gap-2" },
        enabledCheck,
        h("span", {}, "Enabled in smb.rast.conf"),
      ),
      formErr,
    );

    modal({
      title: existing ? `Edit SMB share "${existing.shareName}"` : "New SMB share",
      body,
      within: ctx.root,
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: existing ? "Save share" : "Create share",
          variant: "primary",
          keepOpen: true,
          onClick: async (close) => {
            formErr.hidden = true;
            const validUsers = usersInput.value
              .split(",")
              .map((u) => u.trim())
              .filter(Boolean);
            try {
              if (existing) {
                const res = await ctx.api.patch<{ applied: boolean; applyWarning?: string | null }>(
                  `/api/admin/smb/shares/${encodeURIComponent(existing.id)}`,
                  {
                    comment: commentInput.value.trim(),
                    readOnly: readOnlyCheck.checked,
                    guestOk: guestOkCheck.checked,
                    browseable: browseableCheck.checked,
                    validUsers,
                    enabled: enabledCheck.checked,
                  },
                );
                close();
                if (res.applied) {
                  ctx.toast.success(`Updated SMB share ${existing.shareName}.`);
                } else {
                  ctx.toast.error(
                    `Database updated, but Samba was not. ${existing.shareName} may still use its previous settings. ${res.applyWarning ?? "Storage helper is unavailable."}`,
                  );
                }
              } else {
                const res = await ctx.api.post<{ applied: boolean; applyWarning?: string | null }>(
                  "/api/admin/smb/shares",
                  {
                    shareName: nameInput.value.trim(),
                    hostRootId: rootSelect.value,
                    relativePath: relInput.value.trim() || "/",
                    comment: commentInput.value.trim(),
                    readOnly: readOnlyCheck.checked,
                    guestOk: guestOkCheck.checked,
                    browseable: browseableCheck.checked,
                    validUsers,
                    enabled: enabledCheck.checked,
                  },
                );
                close();
                if (res.applied) {
                  ctx.toast.success(`Created SMB share ${nameInput.value.trim()}.`);
                } else {
                  ctx.toast.error(
                    `Share saved in RAST, but Samba was not updated. It is not active yet. ${res.applyWarning ?? "Storage helper is unavailable."}`,
                  );
                }
              }
              await load();
            } catch (err) {
              formErr.textContent = errorMessage(err);
              formErr.hidden = false;
              throw err;
            }
          },
        },
      ],
    });
  }

  function openAccountModal(): void {
    const userOptions = Array.from(
      new Set([...latestEligibleUsers, ...latestAccounts.map((a) => a.username)]),
    ).sort();
    const userSelect =
      userOptions.length > 0
        ? (h(
            "select",
            { class: "input" },
            ...userOptions.map((u) => h("option", { value: u }, u)),
          ) as HTMLSelectElement)
        : (h("input", {
            class: "input",
            type: "text",
            placeholder: "ubuntu",
          }) as HTMLInputElement);
    const pwInput = h("input", {
      class: "input",
      type: "password",
      autocomplete: "new-password",
    }) as HTMLInputElement;
    const pwConfirmInput = h("input", {
      class: "input",
      type: "password",
      autocomplete: "new-password",
    }) as HTMLInputElement;
    const noteInput = h("input", {
      class: "input",
      type: "text",
      placeholder: "Laptop SMB access",
    }) as HTMLInputElement;
    const formErr = h("div", { class: "banner banner-error", hidden: true });

    modal({
      title: "Configure Samba account password",
      body: h(
        "div",
        { class: "col" },
        h(
          "p",
          { class: "small muted" },
          "Passwords are sent straight to smbpasswd via the privileged storage helper and are never stored in RAST's database.",
        ),
        formField({ label: "Local Unix username (uid >= 1000)", control: userSelect, required: true }).el,
        formField({ label: "Samba password", control: pwInput, required: true }).el,
        formField({ label: "Confirm password", control: pwConfirmInput, required: true }).el,
        formField({ label: "Note (optional)", control: noteInput }).el,
        formErr,
      ),
      within: ctx.root,
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: "Set Samba password",
          variant: "primary",
          keepOpen: true,
          onClick: async (close) => {
            formErr.hidden = true;
            if (!pwInput.value) {
              formErr.textContent = "Password is required.";
              formErr.hidden = false;
              throw new Error("Password is required");
            }
            if (pwInput.value !== pwConfirmInput.value) {
              formErr.textContent = "Passwords do not match.";
              formErr.hidden = false;
              throw new Error("Passwords do not match");
            }
            try {
              await ctx.api.post("/api/admin/smb/accounts", {
                username: userSelect.value.trim(),
                password: pwInput.value,
                note: noteInput.value.trim(),
              });
              close();
              ctx.toast.success(`Updated Samba password for ${userSelect.value.trim()}.`);
              await load();
            } catch (err) {
              formErr.textContent = errorMessage(err);
              formErr.hidden = false;
              throw err;
            }
          },
        },
      ],
    });
  }

  async function load(): Promise<void> {
    const token = ++loadToken;
    content.replaceChildren(h("div", { class: "muted" }, "Loading Samba status and shares…"));
    try {
      const [statusRes, sharesRes, accountsRes, roots] = await Promise.all([
        ctx.api.get<SmbStatusResponse>("/api/admin/smb/status"),
        ctx.api.get<{ shares: SmbShareDto[] }>("/api/admin/smb/shares"),
        ctx.api.get<{ accounts: SmbAccountDto[]; eligibleUnixUsers: string[] }>(
          "/api/admin/smb/accounts",
        ),
        ctx.api.get<HostRootDto[]>("/api/admin/files/roots"),
      ]);
      if (disposed || token !== loadToken) return;

      latestAccounts = accountsRes.accounts;
      latestEligibleUsers = accountsRes.eligibleUnixUsers;
      latestRoots = roots;
      latestHelperAvailable = statusRes.helperAvailable;
      applyBtn.disabled = !latestHelperAvailable;

      const s = statusRes.status;
      const includeNote =
        s.includeMode === "casaos"
          ? "smb.conf currently includes CasaOS's smb.casa.conf only. RAST writes /etc/samba/smb.rast.conf safely without touching CasaOS shares."
          : s.includeMode === "both"
            ? "smb.conf includes both smb.casa.conf and smb.rast.conf."
            : s.includeMode === "rast"
              ? "smb.conf includes RAST's smb.rast.conf."
              : "smb.conf does not include smb.rast.conf yet.";

      const statusCard = card({
        title: "Samba Daemon & Config Safety",
        children: [
          h(
            "div",
            { class: "col" },
            h(
              "div",
              { class: "row gap-2", style: "flex-wrap:wrap" },
              badge(
                statusRes.helperAvailable ? "Storage helper: on" : "Storage helper: off",
                statusRes.helperAvailable ? "ok" : "warn",
              ),
              badge(
                s.serviceActive ? "smbd: active" : "smbd: inactive",
                s.serviceActive ? "ok" : "neutral",
              ),
              badge(
                `include mode: ${s.includeMode}`,
                s.includeMode === "rast" || s.includeMode === "both" ? "ok" : "neutral",
              ),
              badge(
                s.testparmOk ? "testparm: ok" : "testparm: check",
                s.testparmOk ? "ok" : "warn",
              ),
            ),
            h("p", { class: "small muted" }, includeNote),
            s.testparmError
              ? h("div", { class: "small muted" }, `testparm detail: ${s.testparmError}`)
              : null,
          ),
        ],
      });

      const sharesBody =
        sharesRes.shares.length === 0
          ? h(
              "p",
              { class: "muted" },
              "No RAST-managed SMB shares configured yet. Add a share to stage /etc/samba/smb.rast.conf.",
            )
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
                  h("th", {}, "Folder"),
                  h("th", {}, "Access"),
                  h("th", {}, "Users"),
                  h("th", {}, "Actions"),
                ),
              ),
              h(
                "tbody",
                {},
                ...sharesRes.shares.map((share) =>
                  h(
                    "tr",
                    {},
                    h(
                      "td",
                      {},
                      h("strong", {}, `[${share.shareName}]`),
                      share.comment
                        ? h("div", { class: "small muted" }, share.comment)
                        : null,
                    ),
                    h(
                      "td",
                      {},
                      h("code", {}, share.resolvedPath),
                      h(
                        "div",
                        { class: "small muted" },
                        `Root: ${share.rootLabel} (${share.rootStatus})`,
                      ),
                    ),
                    h(
                      "td",
                      {},
                      h(
                        "div",
                        { class: "row gap-1", style: "flex-wrap:wrap" },
                        badge(share.enabled ? "enabled" : "disabled", share.enabled ? "ok" : "neutral"),
                        badge(share.readOnly ? "read-only" : "read/write", share.readOnly ? "neutral" : "warn"),
                        share.guestOk ? badge("guest ok", "warn") : null,
                      ),
                    ),
                    h(
                      "td",
                      {},
                      share.validUsers.length > 0
                        ? share.validUsers.join(", ")
                        : share.guestOk
                          ? "(guest)"
                          : "—",
                    ),
                    h(
                      "td",
                      {},
                      h(
                        "div",
                        { class: "row gap-1" },
                        h(
                          "button",
                          {
                            class: "btn btn-sm",
                            type: "button",
                            onClick: () => openShareModal(share),
                          },
                          "Edit",
                        ),
                        h(
                          "button",
                          {
                            class: "btn btn-sm btn-danger",
                            type: "button",
                            onClick: async () => {
                              const ok = await confirmDialog({
                                title: `Remove SMB share "${share.shareName}"?`,
                                message: `Removes [${share.shareName}] from /etc/samba/smb.rast.conf. Host files in ${share.resolvedPath} are never deleted.`,
                                confirmLabel: "Remove share",
                                danger: true,
                                within: ctx.root,
                              });
                              if (!ok) return;
                              try {
                                const res = await ctx.api.del<{
                                  applied: boolean;
                                  applyWarning?: string | null;
                                }>(`/api/admin/smb/shares/${encodeURIComponent(share.id)}`);
                                if (res.applied) {
                                  ctx.toast.success(`Removed SMB share ${share.shareName}.`);
                                } else {
                                  ctx.toast.error(
                                    `Share removed from RAST, but Samba was not updated. ${share.shareName} may still be active with its previous settings. ${res.applyWarning ?? "Storage helper is unavailable."}`,
                                  );
                                }
                                await load();
                              } catch (err) {
                                notifyError(ctx, err);
                              }
                            },
                          },
                          "Remove",
                        ),
                      ),
                    ),
                  ),
                ),
              ),
            );

      const accountsBody =
        accountsRes.accounts.length === 0
          ? h(
              "p",
              { class: "muted" },
              "No Samba accounts configured through RAST yet. Click \"Set SMB Password…\" to enable an account.",
            )
          : h(
              "table",
              { class: "table" },
              h(
                "thead",
                {},
                h(
                  "tr",
                  {},
                  h("th", {}, "Username"),
                  h("th", {}, "Status"),
                  h("th", {}, "Note"),
                  h("th", {}, "Actions"),
                ),
              ),
              h(
                "tbody",
                {},
                ...accountsRes.accounts.map((acct) =>
                  h(
                    "tr",
                    {},
                    h("td", {}, h("code", {}, acct.username)),
                    h(
                      "td",
                      {},
                      badge(acct.enabled ? "enabled" : "disabled", acct.enabled ? "ok" : "neutral"),
                    ),
                    h("td", {}, acct.note || "—"),
                    h(
                      "td",
                      {},
                      acct.enabled
                        ? h(
                            "button",
                            {
                              class: "btn btn-sm btn-danger",
                              type: "button",
                              disabled: !latestHelperAvailable,
                              onClick: async () => {
                                const ok = await confirmDialog({
                                  title: `Disable Samba login for ${acct.username}?`,
                                  message: `Runs smbpasswd -d ${acct.username}. Local Linux login is unaffected.`,
                                  confirmLabel: "Disable",
                                  danger: true,
                                  within: ctx.root,
                                });
                                if (!ok) return;
                                try {
                                  await ctx.api.post(
                                    `/api/admin/smb/accounts/${encodeURIComponent(acct.username)}/disable`,
                                    {},
                                  );
                                  ctx.toast.info(`Disabled SMB account ${acct.username}.`);
                                  await load();
                                } catch (err) {
                                  notifyError(ctx, err);
                                }
                              },
                            },
                            "Disable",
                          )
                        : h("span", { class: "small muted" }, "Use Set SMB Password to re-enable"),
                    ),
                  ),
                ),
              ),
            );

      content.replaceChildren(
        statusCard,
        card({ title: "RAST-Managed SMB Shares", children: [sharesBody] }),
        card({ title: "Samba User Accounts", children: [accountsBody] }),
      );
    } catch (err) {
      if (disposed || token !== loadToken) return;
      content.replaceChildren(sectionErrorState(errorMessage(err), () => void load()));
    }
  }

  await load();
  return () => {
    disposed = true;
  };
}
