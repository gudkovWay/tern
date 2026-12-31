import { getTextWidth } from '@evenrealities/pretext';
import { renderHudFrame, type HudCanvas2D } from './canvas_hud';
import { HttpError, type Frame, type Gesture, type InputSource, type Link, type Mode, type Status, type Wear } from './protocol';

export type DeviceKind = 'glasses' | 'ring' | 'unknown';
export type Device = {
   sn: string;
   wear: Wear;
   battery: number | null;
   kind?: DeviceKind;
};

export type Page = {
   snapshot(): Promise<Device | null>;
   start(): Promise<boolean>;
   show(frame: Frame | null): Promise<boolean>;
   exit(): void;
};

export type Topology = 'blank' | 'dashboard' | 'pane' | 'pulse';

export type ContainerSpec = {
   id: number;
   name: string;
   x: number;
   y: number;
   w: number;
   h: number;
   textColor: number;
   capture: boolean;
   border: boolean;
   content: string;
};

export type PageLayout = {
   topology: Topology;
   review: boolean;
   containers: ContainerSpec[];
};

export type LensAction = 'up' | 'down' | 'select' | 'double' | 'hold_start' | 'hold_end' | 'menu';

const FRESH = 3000;
export const ACTIVE_POLL_MS = 1000;
export const IDLE_POLL_MS = 5000;
export const WIDTH = 560;
export const LEFT_WIDTH = 236;
export const RIGHT_WIDTH = 314;
export const REVIEW_INSET = 24; // 2 * (borderWidth:2 + paddingLength:10)
export const MAX_ROWS = 6;
const MAX_PULSE_ROWS = 3;

function sanitize(text: string): string {
   return text.replace(/[\p{Cc}\p{Zl}\p{Zp}]/gu, ' ');
}

// Clamp by pixel width using @evenrealities/pretext without splitting Unicode surrogate pairs.
export function clampRow(text: string, maxWidth: number, suffix = ''): string {
   const clean = sanitize(text);
   if (getTextWidth(clean + suffix) <= maxWidth) return clean + suffix;
   const chars = Array.from(clean);
   let lo = 0;
   let hi = chars.length;
   while (lo < hi) {
      const mid = Math.ceil((lo + hi) / 2);
      if (getTextWidth(chars.slice(0, mid).join('') + '…' + suffix) <= maxWidth) lo = mid;
      else hi = mid - 1;
   }
   const candidate = chars.slice(0, lo).join('') + '…' + suffix;
   if (getTextWidth(candidate) <= maxWidth) return candidate;
   const tail = Array.from('…' + suffix);
   let end = tail.length;
   while (end > 0 && getTextWidth(tail.slice(0, end).join('')) > maxWidth) end--;
   return tail.slice(0, end).join('');
}

function formatHeader(frame: Frame): string {
   const pageTag = `${frame.page}/${frame.pages}`;
   const showCounter = frame.pages > 1 && frame.page > 0 && frame.page <= frame.pages && !frame.title.includes(pageTag);
   return clampRow(frame.title, WIDTH, showCounter ? `  ${pageTag}` : '');
}

function formatLines(lines: readonly string[], maxRows: number, maxWidth: number): string {
   return lines.slice(0, maxRows).map(line => clampRow(line, maxWidth)).join('\n');
}

export function layout(frame: Frame | null): PageLayout {
   if (!frame || frame.mode === 'idle') {
      return {
         topology: 'blank',
         review: false,
         containers: [{
            id: 1, name: 'tern', x: 8, y: 126, w: WIDTH, h: 140,
            textColor: 4, capture: true, border: false, content: '',
         }],
      };
   }
   const header = formatHeader(frame);
   if (frame.mode === 'dashboard') {
      const left = formatLines(frame.lines, MAX_ROWS, LEFT_WIDTH);
      const right = formatLines(frame.rightLines ?? [], MAX_ROWS, RIGHT_WIDTH);
      const footer = clampRow(frame.footer ?? '', WIDTH);
      return {
         topology: 'dashboard',
         review: false,
         containers: [
            { id: 1, name: 'hdr', x: 8, y: 4, w: WIDTH, h: 34, textColor: 3, capture: false, border: false, content: header },
            { id: 2, name: 'left', x: 8, y: 42, w: LEFT_WIDTH, h: 204, textColor: 4, capture: true, border: false, content: left },
            { id: 3, name: 'right', x: 254, y: 42, w: RIGHT_WIDTH, h: 204, textColor: 4, capture: false, border: false, content: right },
            { id: 4, name: 'foot', x: 8, y: 250, w: WIDTH, h: 32, textColor: 2, capture: false, border: false, content: footer },
         ],
      };
   }
   if (frame.mode === 'pulse') {
      const body = formatLines(frame.lines, MAX_PULSE_ROWS, WIDTH);
      return {
         topology: 'pulse',
         review: false,
         containers: [
            { id: 1, name: 'hdr', x: 8, y: 126, w: WIDTH, h: 42, textColor: 4, capture: false, border: false, content: header },
            { id: 2, name: 'body', x: 8, y: 176, w: WIDTH, h: 100, textColor: 3, capture: true, border: false, content: body },
         ],
      };
   }
   // 'queue' | 'call' | 'telegram'
   const review = frame.review === true;
   const bodyWidth = review ? WIDTH - REVIEW_INSET : WIDTH;
   const body = formatLines(frame.lines, MAX_ROWS, bodyWidth);
   const footer = clampRow(frame.footer ?? '', WIDTH);
   return {
      topology: 'pane',
      review,
      containers: [
         { id: 1, name: 'hdr', x: 8, y: 4, w: WIDTH, h: 36, textColor: 3, capture: false, border: false, content: header },
         { id: 2, name: 'body', x: 8, y: 46, w: WIDTH, h: 196, textColor: 4, capture: true, border: review, content: body },
         { id: 3, name: 'foot', x: 8, y: 248, w: WIDTH, h: 34, textColor: 2, capture: false, border: false, content: footer },
      ],
   };
}

export type MirrorState = {
   active: boolean;
   mode: Mode;
   topology: Topology;
   review: boolean;
   dual: boolean;
   header: string;
   left: string;
   right: string;
   footer: string;
   showFooter: boolean;
};

export function mirrorState(frame: Frame | null): MirrorState {
   const spec = layout(frame);
   if (!frame || spec.topology === 'blank') {
      return {
         active: false,
         mode: 'idle',
         topology: 'blank',
         review: false,
         dual: false,
         header: '',
         left: '',
         right: '',
         footer: '',
         showFooter: false,
      };
   }
   const byName = new Map(spec.containers.map(c => [c.name, c.content]));
   const dual = spec.topology === 'dashboard';
   return {
      active: true,
      mode: frame.mode,
      topology: spec.topology,
      review: spec.review,
      dual,
      header: byName.get('hdr') ?? '',
      left: byName.get(dual ? 'left' : 'body') ?? '',
      right: dual ? (byName.get('right') ?? '') : '',
      footer: byName.get('foot') ?? '',
      showFooter: spec.topology !== 'pulse',
   };
}

export type CanvasMirrorElements = {
   screen: { dataset: Record<string, string | undefined> };
   canvas: {
      hidden: boolean | string;
      getContext(type: '2d'): HudCanvas2D | null;
   };
   empty: { hidden: boolean | string };
};

export function applyCanvasMirror(els: CanvasMirrorElements, frame: Frame | null): MirrorState {
   const state = mirrorState(frame);
   const isReview = state.review || frame?.hud?.kind === 'voice_review';
   els.screen.dataset.mode = state.mode;
   els.screen.dataset.topology = state.topology;
   els.screen.dataset.review = isReview ? 'true' : 'false';
   els.screen.dataset.hud = frame?.hud?.kind ?? '';
   els.empty.hidden = state.active;
   els.canvas.hidden = !state.active;
   const ctx = els.canvas.getContext('2d');
   if (ctx) renderHudFrame(ctx, state.active ? frame : null);
   return state;
}

export type MirrorElements = {
   screen: { dataset: Record<string, string | undefined> };
   hdr: { hidden: boolean | string; textContent: string | null };
   body: { hidden: boolean | string };
   left: { textContent: string | null };
   right: { hidden: boolean | string; textContent: string | null };
   foot: { hidden: boolean | string; textContent: string | null };
   empty: { hidden: boolean | string };
};

export function applyMirror(els: MirrorElements, frame: Frame | null): MirrorState {
   const state = mirrorState(frame);
   els.screen.dataset.mode = state.mode;
   els.screen.dataset.topology = state.topology;
   els.screen.dataset.review = state.review ? 'true' : 'false';
   els.empty.hidden = state.active;
   els.hdr.hidden = !state.active;
   els.body.hidden = !state.active;
   els.foot.hidden = !state.showFooter;
   if (!state.active) {
      els.hdr.textContent = '';
      els.left.textContent = '';
      els.right.hidden = true;
      els.right.textContent = '';
      els.foot.textContent = '';
      return state;
   }
   els.hdr.textContent = state.header;
   els.left.textContent = state.left;
   els.right.hidden = !state.dual;
   els.right.textContent = state.right;
   els.foot.textContent = state.footer;
   return state;
}

export class Lens {
   private glassesSn = '';
   private ringSn = '';
   private sample = 0;
   private wear: Wear = 'unknown';
   private battery: number | null = null;
   private ring = false;
   private sampledAt = -Infinity;
   private confirmedAt = -Infinity;
   private started = false;
   private attempted = false;
   private link: Link | null = null;
   private epoch = 0;
   private request = 0;
   private highest = -1;
   private shown: Frame | null = null;
   private pendingFrame: Frame | null = null;
   private writing = false;
   private clearing = false;
   private acting = false;
   private pendingRelease: { source: InputSource; index: number | null } | null = null;
   private pollListener: ((ms: number) => void) | null = null;
   private lastPollMs = IDLE_POLL_MS;

   constructor(
      private page: Page,
      private expired: () => void,
      private report: (status: Status, fresh: boolean, frame: Frame | null) => void,
      private now = Date.now,
   ) {}

   pollIntervalMs(): number {
      if (this.wear === 'worn' || this.shown !== null || this.clearing) return ACTIVE_POLL_MS;
      if (this.link !== null && this.sampledAt === -Infinity) return ACTIVE_POLL_MS;
      return IDLE_POLL_MS;
   }

   onPollIntervalChange(listener: ((ms: number) => void) | null) {
      this.pollListener = listener;
      this.lastPollMs = this.pollIntervalMs();
   }

   private syncPollInterval() {
      const next = this.pollIntervalMs();
      if (next !== this.lastPollMs) {
         this.lastPollMs = next;
         this.pollListener?.(next);
      }
   }

   connect(link: Link) {
      this.link = link;
      this.highest = -1;
      this.pendingFrame = null;
      this.syncPollInterval();
      this.tick();
   }

   disconnect() {
      this.link = null;
      this.highest = -1;
      this.pendingFrame = null;
      this.sampledAt = -Infinity;
      this.invalidate();
   }

   noteRing(sn?: string) {
      if (sn) this.ringSn = sn;
      if (!this.ring) {
         this.ring = true;
         this.update();
      }
   }

   private status(): Status {
      const ready = this.started && this.wear === 'worn' && !this.clearing && this.now() - this.sampledAt < FRESH;
      return {
         wear: this.wear,
         ready,
         seen: ready ? this.shown?.revision ?? 0 : 0,
         battery: this.battery,
         ring: this.ring,
      };
   }

   private update() {
      this.syncPollInterval();
      this.report(this.status(), this.now() - this.confirmedAt < FRESH, this.shown);
   }

   // SDK writes are serial. A privacy clear outranks any pending redraw and is retried on failure.
   private invalidate() {
      this.epoch++;
      this.confirmedAt = -Infinity;
      this.pendingFrame = null;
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
      if (active) this.sampledAt = -Infinity;
      this.invalidate();
      if (active) this.tick();
      else void this.poll(); // One final negative acknowledgement, never a background timer.
   }

   changed(device: Device) {
      if (device.kind === 'ring') {
         if (device.sn) this.ringSn = device.sn;
         const nextRing = device.wear !== 'disconnected';
         if (this.ring !== nextRing) {
            this.ring = nextRing;
            this.update();
         }
         return;
      }
      if (this.ringSn && device.sn && device.sn === this.ringSn) {
         const nextRing = device.wear !== 'disconnected';
         if (this.ring !== nextRing) {
            this.ring = nextRing;
            this.update();
         }
         return;
      }
      // Never overwrite G2 wear or cancel an in-flight getDeviceInfo() until glassesSn is known and matches.
      if (this.wear === 'background' || !this.glassesSn || !device.sn || device.sn !== this.glassesSn) return;
      this.sample++; // A verified G2 callback wins over every older getDeviceInfo.
      this.battery = device.wear === 'disconnected' ? null : (device.battery ?? this.battery);
      this.observe(device.wear);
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
         if (device?.kind === 'ring') {
            if (device.sn) this.ringSn = device.sn;
            this.ring = device.wear !== 'disconnected';
            if (this.glassesSn) this.invalidate();
            this.glassesSn = '';
            this.battery = null;
            this.observe('unknown');
            return;
         }
         if (this.glassesSn && this.glassesSn !== device?.sn) this.invalidate();
         this.glassesSn = device?.sn ?? '';
         this.battery = !device || device.wear === 'disconnected' ? null : device.battery;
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
      if (this.shown?.revision === frame.revision) return;
      if (this.writing) {
         // Coalesce newer frames while an image/text write is in flight so we never
         // wipe the glasses screen mid-draw; present() will send only dirty tiles next.
         if (!this.pendingFrame || frame.revision > this.pendingFrame.revision) {
            this.pendingFrame = frame;
         }
         return;
      }
      await this.present(frame, epoch);
   }

   private async present(frame: Frame, epoch: number) {
      this.writing = true;
      const ok = await this.page.show(frame).catch(() => false);
      this.writing = false;
      this.checkFreshness();
      if (!ok || epoch !== this.epoch || !this.status().ready) {
         this.clearing = true;
         this.invalidate();
         return;
      }
      this.shown = frame;
      this.update();
      const next = this.pendingFrame;
      this.pendingFrame = null;
      if (next && next.revision > frame.revision && epoch === this.epoch && this.status().ready) {
         void this.present(next, epoch);
      }
   }

   async input(action: LensAction, source: InputSource = 'unknown', index: number | null = null) {
      if (source === 'ring') this.noteRing();
      this.checkFreshness();
      const link = this.link;
      const current = this.shown;
      const atRoot = !current || current.mode === 'dashboard' || current.mode === 'idle';
      const gesture: Gesture = action === 'double' ? (atRoot ? 'exit' : 'back') : action;
      if (gesture === 'exit' && this.wear !== 'background') this.page.exit();
      if (!link || !current || this.writing || !this.status().ready) return;
      if (this.acting) {
         if (action === 'hold_end') this.pendingRelease = { source, index };
         return;
      }
      this.acting = true;
      try {
         await link.gesture(current.revision, gesture, source, index);
         // Immediately fetch the updated frame instead of waiting for the next 1s ACTIVE_POLL_MS tick.
         if (link === this.link && this.wear !== 'background' && gesture !== 'exit') {
            void this.poll();
         }
      } catch (error) {
         this.denied(link, error);
         if (link === this.link && error instanceof HttpError && error.status === 409 && this.wear !== 'background') {
            this.tick();
         }
      } finally {
         this.acting = false;
         const release = this.pendingRelease;
         this.pendingRelease = null;
         if (release) void this.input('hold_end', release.source, release.index);
      }
   }
}
