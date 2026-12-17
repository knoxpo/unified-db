#!/usr/bin/env node
// Launch the native udb command from the platform package npm installed alongside this one.

const { spawnSync } = require('node:child_process');
const { dirname, join } = require('node:path');

const libc = () => {
  if (process.platform !== 'linux') return '';
  const report = process.report?.getReport?.();
  return report?.header?.glibcVersionRuntime ? '-gnu' : '-musl';
};
const platform = `${process.platform}-${process.arch}${libc()}`;
const name = `@knoxpo/udb-${platform}`;
const exe = process.platform === 'win32' ? '.exe' : '';

let directory;
try {
  directory = dirname(require.resolve(`${name}/package.json`));
} catch {
  console.error(
    `udb: no prebuilt binary for ${platform}. Install ${name}, or use the archives at https://github.com/knoxpo/unified-db/releases`,
  );
  process.exit(1);
}
const result = spawnSync(join(directory, `udb${exe}`), process.argv.slice(2), { stdio: 'inherit' });
if (result.error) {
  console.error(`udb: ${result.error.message}`);
  process.exit(1);
}
process.exit(result.status ?? (result.signal ? 1 : 0));
