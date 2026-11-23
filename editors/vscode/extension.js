"use strict";
// Thin client. All language features come from `unified-db schema lsp`.
const fs = require("fs");
const path = require("path");
const vscode = require("vscode");
const { LanguageClient } = require("vscode-languageclient/node");

// OWNER MUST SET to enable downloads: GitHub "owner/repo" whose latest release
// carries the per-platform assets named in README.md. Empty = never download.
const RELEASE_REPO = "";

const EXE = process.platform === "win32" ? "unified-db.exe" : "unified-db";

let client;

function isFile(p) {
  try {
    return fs.statSync(p).isFile();
  } catch {
    return false;
  }
}

function findOnPath() {
  for (const dir of (process.env.PATH || "").split(path.delimiter)) {
    if (dir && isFile(path.join(dir, EXE))) return path.join(dir, EXE);
  }
  return undefined;
}

// ponytail: the downloaded binary is cached forever and trusted on HTTPS alone.
// Add a version check and a checksum when releases exist.
async function download(context) {
  const asset = `unified-db-${process.platform}-${process.arch}${process.platform === "win32" ? ".exe" : ""}`;
  const dir = context.globalStorageUri.fsPath;
  const dest = path.join(dir, asset);
  if (isFile(dest)) return dest;
  const url = `https://github.com/${RELEASE_REPO}/releases/latest/download/${asset}`;
  const choice = await vscode.window.showInformationMessage(
    `unified-db was not found. Download it from ${url}?`,
    "Download",
  );
  if (choice !== "Download") return undefined;
  const response = await fetch(url);
  if (!response.ok) throw new Error(`${url}: HTTP ${response.status}`);
  await fs.promises.mkdir(dir, { recursive: true });
  const partial = `${dest}.part`;
  await fs.promises.writeFile(partial, Buffer.from(await response.arrayBuffer()), { mode: 0o755 });
  await fs.promises.rename(partial, dest);
  return dest;
}

async function resolveServer(context) {
  const configured = vscode.workspace.getConfiguration("unifiedDb").get("serverPath", "").trim();
  if (configured) {
    if (isFile(configured)) return configured;
    throw new Error(`unifiedDb.serverPath is "${configured}", which is not a file.`);
  }
  const found = findOnPath() || (RELEASE_REPO ? await download(context) : undefined);
  if (found) return found;
  throw new Error(
    "The unified-db executable was not found. Install unified-db so it is on PATH, or set unifiedDb.serverPath.",
  );
}

async function activate(context) {
  try {
    const command = await resolveServer(context);
    client = new LanguageClient(
      "unifiedDb",
      "Unified DB Schema",
      { command, args: ["schema", "lsp"] }, // stdio is the default transport
      { documentSelector: [{ language: "udb" }] },
    );
    await client.start();
  } catch (error) {
    client = undefined;
    vscode.window.showErrorMessage(`Unified DB: ${error.message}`);
  }
}

function deactivate() {
  return client?.stop();
}

module.exports = { activate, deactivate };
