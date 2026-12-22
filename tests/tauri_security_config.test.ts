import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import path from "node:path";

const repoRoot = path.resolve(import.meta.dir, "..");
const tauriConfPath = path.join(repoRoot, "src-tauri", "tauri.conf.json");
const defaultCapabilityPath = path.join(repoRoot, "src-tauri", "capabilities", "default.json");
const desktopCapabilityPath = path.join(repoRoot, "src-tauri", "capabilities", "desktop.json");
const appRsPath = path.join(repoRoot, "src-tauri", "src", "app.rs");

function readJson<T>(filePath: string): T {
  return JSON.parse(readFileSync(filePath, "utf8")) as T;
}

function splitCspTokens(directiveValue: string | undefined): string[] {
  return (directiveValue ?? "")
    .split(/\s+/)
    .map((token) => token.trim())
    .filter(Boolean);
}

type TauriConfig = {
  app: {
    withGlobalTauri: boolean;
    security: {
      csp: Record<string, string>;
      devCsp: Record<string, string>;
      assetProtocol: {
        enable: boolean;
        scope: string[];
      };
    };
  };
};

type CapabilityPermission = string | { identifier: string; allow?: unknown[] };

type CapabilityConfig = {
  identifier: string;
  windows: string[];
  permissions: CapabilityPermission[];
};

function permissionIdentifier(entry: CapabilityPermission): string {
  return typeof entry === "string" ? entry : entry.identifier;
}

describe("tauri security configuration", () => {
  test("disables global window.__TAURI__ exposure", () => {
    const config = readJson<TauriConfig>(tauriConfPath);
    expect(config.app.withGlobalTauri).toBe(false);
  });

  test("locks down production CSP without broad schemes or inline scripts", () => {
    const config = readJson<TauriConfig>(tauriConfPath);
    const { csp } = config.app.security;

    const defaultSrc = splitCspTokens(csp["default-src"]);
    const scriptSrc = splitCspTokens(csp["script-src"]);
    const connectSrc = splitCspTokens(csp["connect-src"]);
    const imgSrc = splitCspTokens(csp["img-src"]);
    const styleSrc = splitCspTokens(csp["style-src"]);

    expect(scriptSrc).toEqual(["'self'"]);
    expect(defaultSrc).not.toContain("http:");
    expect(defaultSrc).not.toContain("https:");
    expect(defaultSrc).not.toContain("data:");
    expect(defaultSrc).not.toContain("blob:");
    expect(defaultSrc).not.toContain("asset:");
    expect(defaultSrc).not.toContain("'unsafe-inline'");

    expect(connectSrc).toEqual(["'self'", "ipc:", "http://ipc.localhost", "tauri:"]);

    expect(imgSrc).not.toContain("http:");
    expect(imgSrc).not.toContain("https:");
    expect(imgSrc).not.toContain("asset:");
    expect(imgSrc).not.toContain("http://asset.localhost");

    expect(styleSrc).toContain("'self'");
    expect(styleSrc).toContain("'unsafe-inline'");
    expect(styleSrc).not.toContain("http:");
    expect(styleSrc).not.toContain("https:");
  });

  test("restricts devCsp to Rsbuild HMR websocket in addition to production rules", () => {
    const config = readJson<TauriConfig>(tauriConfPath);
    const { devCsp } = config.app.security;

    const defaultSrc = splitCspTokens(devCsp["default-src"]);
    const scriptSrc = splitCspTokens(devCsp["script-src"]);
    const connectSrc = splitCspTokens(devCsp["connect-src"]);

    expect(scriptSrc).toEqual(["'self'"]);
    expect(defaultSrc).not.toContain("http:");
    expect(defaultSrc).not.toContain("https:");
    expect(defaultSrc).not.toContain("'unsafe-inline'");
    expect(connectSrc).toEqual([
      "'self'",
      "ipc:",
      "http://ipc.localhost",
      "ws://localhost:3000",
      "tauri:",
    ]);
  });

  test("disables assetProtocol and removes wildcard disk scope", () => {
    const config = readJson<TauriConfig>(tauriConfPath);
    const { assetProtocol } = config.app.security;

    expect(assetProtocol.enable).toBe(false);
    expect(assetProtocol.scope).not.toContain("**");
    expect(assetProtocol.scope).toEqual([]);
  });

  test("removes shell and filesystem write capabilities from default window permissions", () => {
    const defaultCap = readJson<CapabilityConfig>(defaultCapabilityPath);
    const desktopCap = readJson<CapabilityConfig>(desktopCapabilityPath);
    const defaultIds = defaultCap.permissions.map(permissionIdentifier);
    const desktopIds = desktopCap.permissions.map(permissionIdentifier);

    expect(defaultIds).not.toContain("shell:allow-open");
    expect(defaultIds).not.toContain("shell:allow-execute");
    expect(defaultIds).not.toContain("fs:default");
    expect(defaultIds).not.toContain("fs:allow-write-text-file");
    expect(defaultIds).not.toContain("fs:allow-download-write");

    expect(defaultIds).toContain("core:default");
    expect(defaultIds).toContain("dialog:default");
    expect(defaultIds).toContain("dialog:allow-open");
    expect(defaultIds).toContain("clipboard-manager:allow-read-text");
    expect(defaultIds).toContain("clipboard-manager:allow-write-text");

    expect(desktopIds).toContain("updater:default");
    expect(desktopIds).toContain("process:allow-restart");
  });

  test("does not register tauri_plugin_shell or the demo bun sidecar command in app.rs", () => {
    const appRs = readFileSync(appRsPath, "utf8");
    expect(appRs).not.toContain("tauri_plugin_shell::init()");
    expect(appRs).not.toContain("run_bun_hello_sidecar");
  });
});
