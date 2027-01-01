import { spawnSync } from 'node:child_process';
import { chmodSync, copyFileSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import app from '../app.json';
import pkg from '../package.json';
import widget from '../public/widget/manifest.json';

export function releaseManifests(base: string) {
   const url = URL.parse(base);
   if (!url || url.protocol !== 'https:' || url.username || url.password || url.search || url.hash ||
       ['localhost', '127.0.0.1', '[::1]'].includes(url.hostname)) {
      throw new Error('WIDGET_URL must be the private HTTPS relay base');
   }
   const manifest = structuredClone(app);
   const network = manifest.permissions.find(p => p.name === 'network');
   if (manifest.package_id !== 'so.stencil.tern.g2' || !network?.whitelist?.includes('http://127.0.0.1:47621') ||
       !manifest.permissions.some(p => p.name === 'g2-microphone') || !/^\d+\.\d+\.\d+$/.test(manifest.version)) {
      throw new Error('Invalid Tern release identity or permissions');
   }
   network.whitelist = [...new Set([...network.whitelist, url.origin])];
   const card = structuredClone(widget);
   const endpoint = url.origin + url.pathname.replace(/\/+$/, '');
   card.data.endpoint = card.data.request.url = `${endpoint}/widget`;
   card.notify.endpoint = `${endpoint}/notify`;
   return { manifest, card };
}

if (import.meta.main) {
   process.umask(0o077);
   const { manifest, card } = releaseManifests(process.env.WIDGET_URL ?? '');
   const out = resolve(process.env.EHPK_OUT ?? `tern-g2-beta-${app.version}.ehpk`);
   const stage = mkdtempSync(join(tmpdir(), 'tern-g2-'));
   try {
      const dist = join(stage, 'dist');
      mkdirSync(join(dist, 'widget'), { recursive: true });
      for (const file of ['index.html', 'main.js', 'settings.css', 'widget/layout.json']) {
         copyFileSync(join('dist', file), join(dist, file));
      }
      writeFileSync(join(stage, 'app.json'), JSON.stringify(manifest));
      writeFileSync(join(dist, 'widget/manifest.json'), JSON.stringify(card));
      const result = spawnSync('evenhub', ['pack', join(stage, 'app.json'), dist, '--sdk-ver',
         pkg.dependencies['@evenrealities/even_hub_sdk'], '-o', out], { stdio: 'pipe' });
      if (result.status !== 0) throw new Error(`Even Hub pack failed (${result.status})`);
      chmodSync(out, 0o600);
      console.log(out);
   } finally {
      rmSync(stage, { recursive: true, force: true });
   }
}
