import { expect, test } from 'bun:test';
import { releaseManifests } from '../src/pack';

test('Beta stages the installed plugin and the dashboard together without mutating preview', () => {
   const { manifest, card } = releaseManifests('https://relay.example:8443/path/');
   expect(manifest.package_id).toBe('so.stencil.tern.g2');
   expect(manifest.permissions.find(p => p.name === 'network')?.whitelist).toEqual([
      'http://127.0.0.1:47621', 'https://relay.example:8443',
   ]);
   expect(card.data.request.url).toBe('https://relay.example:8443/path/widget');
   expect(card.data.endpoint).toBe(card.data.request.url);
   expect(card.notify.endpoint).toBe('https://relay.example:8443/path/notify');
   expect(releaseManifests('https://other.example').manifest.permissions[0]?.whitelist).not.toContain('https://relay.example:8443');
});

test('no preview fallback or credentials in release URL', () => {
   for (const url of ['', 'http://relay.example', 'https://localhost', 'https://a:b@relay.example', 'https://relay.example/?secret=1']) {
      expect(() => releaseManifests(url)).toThrow('WIDGET_URL');
   }
});
