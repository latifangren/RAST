import test from "node:test";
import assert from "node:assert/strict";
import { safeShortcutUrl, shortcutDefinition, shortcutStatus } from "../src/core/app-shortcuts";
import { allApps, appsForPermissions, findApp, isAppAllowed, setShortcutApps } from "../src/apps/registry";

test("shortcut URL permits LAN WebUIs, preserves port and path, rejects scripts and credentials", () => {
  assert.equal(safeShortcutUrl("http://192.0.2.1:5244"), "http://192.0.2.1:5244/");
  assert.equal(safeShortcutUrl("https://[::1]:8443/ui?q=1#tab"), "https://[::1]:8443/ui?q=1#tab");
  for (const input of ["javascript:alert(1)", "data:text/html,x", "file:///etc/passwd", "//host:8000", "http://u:p@host", "http://u@host", "http://host:0", "http://host/\nx", "http://host/a b", ""]) {
    assert.equal(safeShortcutUrl(input), null, input);
  }
});

test("shortcut is an admin-only external link, not an iframe or managed app", () => {
  for (const name of ["alist", "big-bear-dockhand"]) {
    const app = shortcutDefinition({ id: name, name, url: "http://192.0.2.1:5244", iconUrl: "", containerRef: "absent", createdAt: 1 });
    assert.equal(app.id, `shortcut:${name}`);
    assert.equal(app.externalUrl, "http://192.0.2.1:5244/");
    assert.equal(app.adminOnly, true);
    assert.equal(app.mount({} as never), undefined);
    assert.equal(app.packageVersion, undefined);
  }
});

test("registered shortcuts are resolved and visible to admins; unregister clears desktop launch targets", () => {
  const app = shortcutDefinition({ id: "registered", name: "Alist", iconUrl: "", url: "http://192.0.2.1:5244", containerRef: "", createdAt: 1 });
  try {
    setShortcutApps([app]);
    assert.equal(findApp(app.id), app);
    assert.equal(allApps().filter((item) => item.id === app.id).length, 1);
    assert.equal(isAppAllowed(app.id, null, true), true);
    assert.equal(isAppAllowed(app.id, null, false), false);
    assert.ok(appsForPermissions(null, true).includes(app));
    assert.ok(!appsForPermissions(null, false).includes(app));
    assert.equal(findApp(app.id)?.externalUrl, "http://192.0.2.1:5244/");
  } finally {
    setShortcutApps([]);
  }
  assert.equal(findApp(app.id), undefined);
  assert.equal(isAppAllowed(app.id, null, true), false);
});

test("container reference is only a display hint and never a verification gate", () => {
  assert.equal(shortcutStatus("absent", null), "unknown");
  assert.equal(shortcutStatus("absent", []), "not found");
  const inventory = [{ id: "full-id", name: "/alist", state: "running" }];
  assert.equal(shortcutStatus("alist", inventory), "running");
  assert.equal(shortcutStatus("full-id", inventory), "running");
  assert.equal(shortcutStatus("full", inventory), "not found");
  assert.equal(shortcutStatus("", inventory), "unknown");
});
