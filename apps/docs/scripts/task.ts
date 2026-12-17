import { resolve } from 'node:path';

const docsDir = resolve(import.meta.dirname, '..');
function run(...cmd: string[]) {
  const result = Bun.spawnSync(cmd, {
    cwd: docsDir,
    stdin: 'inherit',
    stdout: 'inherit',
    stderr: 'inherit',
  });
  if (result.exitCode !== 0) process.exit(result.exitCode ?? 1);
}
const bun = process.execPath;
const task = process.argv[2];
if (!['dev', 'generate', 'check', 'build'].includes(task)) throw new Error('Unknown docs task');
// Every task renders the pages first: a broken link or an unlisted page stops it here.
run(bun, 'scripts/generate.ts');
if (task === 'dev') run(bun, '--bun', 'vite', ...process.argv.slice(3));
if (task === 'check') run(bun, 'run', 'tsc', '-p', 'tsconfig.json');
if (task === 'check' || task === 'build') {
  run(bun, '--bun', 'vite', 'build');
  run(bun, 'scripts/static-routes.ts');
}
