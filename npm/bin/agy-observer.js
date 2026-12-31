#!/usr/bin/env node
'use strict';

const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const crypto = require('node:crypto');
const { spawnSync } = require('node:child_process');

const REPO = 'Vishal-770/agy-observer';
const pkg = require('../package.json');

function resolveAsset() {
  const key = `${process.platform}:${process.arch}`;
  if (key === 'linux:x64') return 'agy-observer-linux-x86_64';
  if (key === 'darwin:arm64') return 'agy-observer-macos-arm64';
  if (key === 'win32:x64') return 'agy-observer-windows-x86_64.exe';
  console.error(`agy-observer: unsupported platform ${process.platform}/${process.arch}`);
  process.exit(1);
}

function getCacheDir() {
  if (process.platform === 'win32') {
    return path.join(process.env.LOCALAPPDATA || path.join(os.homedir(), 'AppData', 'Local'), 'agy-observer', 'npm-cache', pkg.version);
  }
  const base = process.env.XDG_CACHE_HOME || path.join(os.homedir(), '.cache');
  return path.join(base, 'agy-observer', 'npm-cache', pkg.version);
}

async function downloadVerified(asset, destPath) {
  const baseUrl = `https://github.com/${REPO}/releases/download/v${pkg.version}`;
  const [binRes, sumRes] = await Promise.all([
    fetch(`${baseUrl}/${asset}`, { redirect: 'follow' }),
    fetch(`${baseUrl}/SHA256SUMS.txt`, { redirect: 'follow' }),
  ]);
  if (!binRes.ok) throw new Error(`failed to download ${asset} (HTTP ${binRes.status})`);
  if (!sumRes.ok) throw new Error(`failed to download SHA256SUMS.txt (HTTP ${sumRes.status})`);

  const sumsText = await sumRes.text();
  const sumLine = sumsText
    .split(/\r?\n/)
    .find((line) => line.trim().endsWith(` ${asset}`) || line.trim().endsWith(` *${asset}`));
  if (!sumLine) throw new Error(`checksum for ${asset} not found in SHA256SUMS.txt`);
  const expected = sumLine.trim().split(/\s+/)[0].toLowerCase();

  const buf = Buffer.from(await binRes.arrayBuffer());
  const actual = crypto.createHash('sha256').update(buf).digest('hex').toLowerCase();
  if (actual !== expected) {
    throw new Error(`SHA-256 mismatch for ${asset} (expected ${expected}, got ${actual})`);
  }

  fs.mkdirSync(path.dirname(destPath), { recursive: true });
  const tmpPath = `${destPath}.${process.pid}.tmp`;
  fs.writeFileSync(tmpPath, buf, { mode: 0o755 });
  fs.renameSync(tmpPath, destPath);
}

async function main() {
  const asset = resolveAsset();
  const cacheDir = getCacheDir();
  const binName = process.platform === 'win32' ? 'agy-observer.exe' : 'agy-observer';
  const binPath = path.join(cacheDir, binName);

  if (!fs.existsSync(binPath)) {
    console.error(`Downloading agy-observer v${pkg.version} (${asset})...`);
    await downloadVerified(asset, binPath);
  }

  const res = spawnSync(binPath, process.argv.slice(2), { stdio: 'inherit' });
  if (res.error) throw res.error;
  process.exit(res.status == null ? 1 : res.status);
}

main().catch((err) => {
  console.error(`agy-observer: ${err.message || err}`);
  process.exit(1);
});
