import { execFile } from 'node:child_process';
import { resolve } from 'node:path';
import { promisify } from 'node:util';
import tailwindcss from '@tailwindcss/vite';
import react from '@vitejs/plugin-react';
import { defineConfig, type Plugin } from 'vite';

const run = promisify(execFile);
const docsDir = import.meta.dirname;

/** Under `vite` dev, regenerate reference.json when a page changes, then reload open pages. */
function liveReference(): Plugin {
  return {
    name: 'udb-live-reference',
    apply: 'serve',
    configureServer(server) {
      const content = resolve(docsDir, 'content');
      server.watcher.add(content);
      let running = false;
      let dirty = false;
      const changed = async (file: string) => {
        if (!file.startsWith(content)) return;
        dirty = true;
        if (running) return;
        running = true;
        while (dirty) {
          dirty = false;
          try {
            await run(process.versions.bun ? process.execPath : 'bun', ['scripts/generate.ts'], {
              cwd: docsDir,
            });
            server.ws.send({ type: 'full-reload' });
          } catch (error) {
            server.config.logger.error(`Documentation refresh failed: ${error}`);
          }
        }
        running = false;
      };
      server.watcher.on('change', changed).on('add', changed);
    },
  };
}

export default defineConfig({
  // A project site is served below /<repository>/; DOCS_BASE selects that path.
  base: process.env.DOCS_BASE ?? '/',
  plugins: [react(), tailwindcss(), liveReference()],
  publicDir: '.source',
  build: { target: 'esnext' },
  // The logo lives in the repository-level assets folder.
  server: { fs: { allow: ['../..'] } },
});
