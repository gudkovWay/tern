import { getTextWidth } from '@evenrealities/pretext';
import { HttpError, type Frame, type Gesture, type Link, type Status, type Wear } from './protocol';

export type Device = { sn: string; wear: Wear };
export type Page = {
   snapshot(): Promise<Device | null>;
   start(): Promise<boolean>;
   show(frame: Frame | null): Promise<boolean>;
   exit(): void;
};
const FRESH = 3000;

// Limit Unicode code points, not UTF-16 units. Embedded line breaks must not add HUD rows.
export const WIDTH = 560;

function row(text: string, suffix = '') {
   const chars = Array.from(text.replace(/[\p{Cc}\p{Zl}\p{Zp}]/gu, ' '));
   const limit = 36 - suffix.length;
   if (chars.length <= limit && getTextWidth(chars.join('') + suffix) <= WIDTH) return chars.join('') + suffix;
   // 36 wide Cyrillic capitals can exceed the physical width even at the character limit.
   let end = Math.min(chars.length - 1, limit - 1);
   while (end > 0 && getTextWidth(chars.slice(0, end).join('') + '…' + suffix) > WIDTH) end--;
   return chars.slice(0, end).join('') + '…' + suffix;
}

export function layout(frame: Frame | null) {
   if (!frame || frame.mode === 'idle') return { full: false, content: '' };
   const full = frame.mode === 'list' || frame.mode === 'read';
   const counter = frame.pages > 1 && frame.page > 0 && frame.page <= frame.pages ? `  ${frame.page}/${frame.pages}` : '';
   const title = row(frame.title, counter);
   if (frame.mode === 'read') {
      // Tern binds each logical page to four rows of at most 36 code
      // points. Reuse the spare baseline between rows for wide Cyrillic
      // or CJK instead of silently ellipsizing the middle of the answer.
      const content = [title, ...frame.lines.slice(0, 4).map(line => {
         const clean = line.replace(/[\p{Cc}\p{Zl}\p{Zp}]/gu, ' ');
         if (getTextWidth(clean) <= WIDTH) return `\n${clean}`;
         const chars = Array.from(clean);
         let cut = Math.ceil(chars.length / 2);
         while (cut > 1 && getTextWidth(chars.slice(0, cut).join('')) > WIDTH) cut--;
         while (cut < chars.length && getTextWidth(chars.slice(cut).join('')) > WIDTH &&
            getTextWidth(chars.slice(0, cut + 1).join('')) <= WIDTH) cut++;
         return `${chars.slice(0, cut).join('')}\n${chars.slice(cut).join('')}`;
      })];
      return { full, content: content.join('\n') };
   }
   const rows = [title, ...frame.lines.slice(0, 4).map(line => row(line))];
   const content = full ? rows.join('\n\n') : '\n'.repeat(5 - rows.length) + rows.join('\n');
   return { full, content };
}

export class Lens {
   private sn = '';
   private sample = 0;
   private wear: Wear = 'unknown';
   private sampledAt = -Infinity;
   private confirmedAt = -Infinity;
   private started = false;
   private attempted = false;
   private link: Link | null = null;
   private epoch = 0;
   private request = 0;
   private highest = -1;
   private shown: Frame | null = null;
   private writing = false;
   private clearing = false;
   private acting = false;

   constructor(
      private page: Page,
      private expired: () => void,
      private report: (status: Status, fresh: boolean) => void,
      private now = Date.now,
   ) {}

   connect(link: Link) {
      this.link = link;
      this.highest = -1;
      this.tick();
   }

   private status(): Status {
      const ready = this.started && this.wear === 'worn' && !this.clearing && this.now() - this.sampledAt < FRESH;
      return { wear: this.wear, ready, seen: ready ? this.shown?.revision ?? 0 : 0 };
   }

   private update() {
      this.report(this.status(), this.now() - this.confirmedAt < FRESH);
   }

   // SDK writes are serial. A privacy clear outranks any pending redraw and is retried on failure.
   private invalidate() {
      this.epoch++;
      this.confirmedAt = -Infinity;
      if (this.shown || this.writing) this.clearing = true;
      this.shown = null;
      this.clear();
      this.update();
   }

   private clear() {
      if (!this.clearing || this.writing) return;
      this.writing = true;
      void this.page.show(null).catch(() => false).then(ok => {
         this.writing = false;
         this.clearing = !ok;
         this.update();
      });
   }

   visible(active: boolean) {
      if (active === (this.wear !== 'background')) return;
      this.sample++;
      this.wear = active ? 'unknown' : 'background';
      this.invalidate();
      if (active) this.tick();
      else void this.poll(); // One final negative acknowledgement, never a background timer.
   }

   changed(device: Device) {
      if (this.wear === 'background' || (this.sn && device.sn && device.sn !== this.sn)) return;
      this.sample++; // A callback wins over every older getDeviceInfo, including the initial one.
      this.observe(this.sn && device.sn === this.sn ? device.wear : 'unknown');
   }

   private observe(wear: Wear) {
      const lost = this.wear === 'worn' && (wear !== 'worn' || this.now() - this.sampledAt >= FRESH);
      this.wear = wear;
      this.sampledAt = this.now();
      if (lost) this.invalidate();
      if (wear === 'worn' && !this.attempted && this.link) {
         this.attempted = true;
         void this.page.start().catch(() => false).then(ok => {
            this.started = ok;
            this.update();
         });
      }
      this.update();
   }

   private checkFreshness() {
      if (this.wear === 'worn' && this.now() - this.sampledAt >= FRESH) this.observe('unknown');
      else if (this.confirmedAt !== -Infinity && this.now() - this.confirmedAt >= FRESH) this.invalidate();
   }

   tick() {
      if (this.wear === 'background') return;
      this.clear();
      if (!this.link) return;
      this.checkFreshness();
      const id = ++this.sample;
      const before = this.now();
      void this.page.snapshot().catch(() => null).then(device => {
         if (id !== this.sample || this.now() - before >= FRESH) return;
         if (this.sn && this.sn !== device?.sn) this.invalidate();
         this.sn = device?.sn ?? '';
         this.observe(device?.wear ?? 'unknown');
      });
      void this.poll();
   }

   private denied(link: Link, error: unknown) {
      if (link !== this.link || !(error instanceof HttpError) || error.status !== 401) return;
      this.link = null;
      this.invalidate();
      this.expired();
   }

   private async poll() {
      const link = this.link;
      if (!link) return;
      const id = ++this.request;
      const epoch = this.epoch;
      const status = this.status();
      const before = this.now();
      let frame: Frame;
      try {
         frame = await link.frame(status);
      } catch (error) {
         this.denied(link, error);
         return;
      }
      this.checkFreshness();
      if (id !== this.request || epoch !== this.epoch || !status.ready || !this.status().ready ||
         this.now() - before >= FRESH || frame.revision < this.highest) return;
      this.highest = frame.revision;
      this.confirmedAt = before;
      if (this.writing || this.shown?.revision === frame.revision) return;
      this.writing = true;
      const ok = await this.page.show(frame).catch(() => false);
      this.writing = false;
      this.checkFreshness();
      if (!ok || epoch !== this.epoch || !this.status().ready || frame.revision !== this.highest) {
         this.clearing = true;
         this.invalidate();
         return;
      }
      this.shown = frame;
      this.update();
   }

   async input(action: 'up' | 'down' | 'select' | 'double') {
      this.checkFreshness();
      const link = this.link;
      const current = this.shown;
      const subpage = current?.mode === 'read' || current?.mode === 'list';
      const gesture: Gesture = action === 'double' ? (subpage ? 'back' : 'exit') : action;
      if (gesture === 'exit' && this.wear !== 'background') this.page.exit();
      if (!link || !current || this.writing || this.acting || !this.status().ready) return;
      this.acting = true;
      try {
         await link.gesture(current.revision, gesture);
      } catch (error) {
         this.denied(link, error);
         if (link === this.link && error instanceof HttpError && error.status === 409 && this.wear !== 'background') {
            this.invalidate();
            this.tick();
         }
      } finally {
         this.acting = false;
      }
   }
}
