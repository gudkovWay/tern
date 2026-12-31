import { readFileSync } from 'node:fs';
import {
   DeviceConnectType, DeviceModel, DeviceStatus, evenHubEventFromJson, EventSourceType,
   OsEventTypeList as Event, StartUpPageCreateResult, validateEvenHubPageContainer,
   type EvenAppBridge, type RebuildPageContainer, type TextContainerUpgrade,
} from '@evenrealities/even_hub_sdk';
import { getTextWidth, measureTextWrap } from '@evenrealities/pretext';
import { expect, test } from 'bun:test';
import { battery, display, handleEvent, observe, toPageContainers, wear, type PollTimers } from '../src/even';
import {
   ACTIVE_POLL_MS, applyMirror, clampRow, IDLE_POLL_MS, LEFT_WIDTH, Lens, layout, MAX_ROWS,
   mirrorState, REVIEW_INSET, RIGHT_WIDTH, WIDTH, type Device, type MirrorElements, type Page,
} from '../src/lens';
import { HttpError, type Frame, type Gesture, type InputSource, type Link, type Status } from '../src/protocol';

const worn: Device = { sn: 'g2', wear: 'worn', battery: 84, kind: 'glasses' };
const dashFrame: Frame = {
   revision: 1,
   mode: 'dashboard',
   title: 'СВОДКА   Q:2  TG:1         ●···',
   lines: ['CLAUDE    72% 5h', 'CODEX     41% 7d'],
   rightLines: ['АГЕНТЫ    3 актив', 'СЕССИИ    6 · 24ms'],
   footer: 'Свайп: лимиты · Тап: обновить',
   page: 1,
   pages: 1,
};

// Only drain local promises; no host, radios, timers or network.
async function settle() {
   for (let i = 0; i < 12; i++) await Promise.resolve();
}

function fixture(initialFrame: Frame = dashFrame) {
   let time = 0;
   const writes: (Frame | null)[] = [];
   const requests: Status[] = [];
   const gestures: [number, Gesture, InputSource, number | null][] = [];
   const events: string[] = [];
   const reports: { status: Status; fresh: boolean; frame: Frame | null }[] = [];
   const page: Page = {
      async snapshot() { return worn; },
      async start() { events.push('start'); return true; },
      async show(value) { writes.push(value); return true; },
      exit() { events.push('dialog'); },
   };
   const link: Link = {
      async frame(status) { requests.push(status); return initialFrame; },
      async gesture(revision, gesture, source, index) { gestures.push([revision, gesture, source, index]); },
   };
   const lens = new Lens(
      page,
      () => events.push('expired'),
      (status, fresh, frame) => reports.push({ status, fresh, frame }),
      () => time,
   );
   async function tick() {
      time += 1000;
      lens.tick();
      await settle();
   }
   async function open() {
      lens.connect(link);
      await settle();
      await tick();
   }
   return { page, link, lens, writes, requests, gestures, events, reports, tick, open };
}

test('wear() accepts undefined isInCase/isCharging and extracts battery level', () => {
   const omitted = { sn: 'g2', connectType: DeviceConnectType.Connected, isWearing: true, batteryLevel: 84 } as DeviceStatus;
   expect(wear(omitted)).toBe('worn');
   expect(battery(omitted)).toBe(84);

   const inCase = { sn: 'g2', connectType: DeviceConnectType.Connected, isInCase: true, isWearing: true } as DeviceStatus;
   expect(wear(inCase)).toBe('case');
   expect(battery(inCase)).toBeNull();

   const charging = { sn: 'g2', connectType: DeviceConnectType.Connected, isCharging: true, isWearing: true } as DeviceStatus;
   expect(wear(charging)).toBe('charging');

   const off = { sn: 'g2', connectType: DeviceConnectType.Connected, isWearing: false } as DeviceStatus;
   expect(wear(off)).toBe('off');

   const unknown = { sn: 'g2', connectType: DeviceConnectType.Connected } as DeviceStatus;
   expect(wear(unknown)).toBe('unknown');

   const disconnected = new DeviceStatus({ sn: 'g2', connectType: DeviceConnectType.Disconnected, batteryLevel: 50 });
   expect(wear(disconnected)).toBe('disconnected');
});

test('battery() clamps and rounds floats and out-of-range values to integer 0..=100', () => {
   const mk = (batteryLevel?: number) =>
      ({ sn: 'g2', connectType: DeviceConnectType.Connected, batteryLevel }) as DeviceStatus;
   expect(battery(mk(84.6))).toBe(85);
   expect(battery(mk(84.4))).toBe(84);
   expect(battery(mk(-5.2))).toBe(0);
   const negZero = battery(mk(-0.1));
   expect(negZero).toBe(0);
   expect(Object.is(negZero, 0)).toBe(true);
   expect(battery(mk(105.7))).toBe(100);
   expect(battery(mk(100))).toBe(100);
   expect(battery(mk(0))).toBe(0);
   expect(battery(mk(Number.NaN))).toBeNull();
   expect(battery(mk(Number.POSITIVE_INFINITY))).toBeNull();
   expect(battery(mk(Number.NEGATIVE_INFINITY))).toBeNull();
   expect(battery(mk(undefined))).toBeNull();
});

test('no content or gestures until startup is acknowledged; startup refusal is not retried', async () => {
   const f = fixture();
   f.page.start = async () => { f.events.push('refused'); return false; };
   await f.open();
   await f.tick();
   await f.lens.input('select');
   expect(f.requests.every(r => !r.ready && r.seen === 0)).toBe(true);
   expect(f.events).toEqual(['refused']);
   expect(f.gestures).toEqual([]);
   expect(f.writes).toEqual([]);
});

test('R1 ring DeviceStatus before initial getDeviceInfo() never cancels snapshot or corrupts G2 wear', async () => {
   const f = fixture();
   const initial = Promise.withResolvers<Device>();
   f.page.snapshot = () => initial.promise;
   f.lens.connect(f.link);
   await settle();
   // An R1 status callback arrives before G2 serial is known: must not cancel initial snapshot!
   f.lens.changed({ sn: 'r1-99', wear: 'off', battery: 91 });
   initial.resolve(worn);
   await settle();
   expect(f.events).toEqual(['start']);
   f.page.snapshot = async () => worn;
   await f.tick();
   expect(f.writes).toEqual([dashFrame]);
   expect(f.requests.at(-1)).toEqual({ wear: 'worn', ready: true, seen: 0, battery: 84, ring: false });
});

test('case never starts the display; a G2 callback defeats a late worn snapshot and another serial is ignored', async () => {
   const f = fixture();
   f.page.snapshot = async () => ({ ...worn, wear: 'case' });
   await f.open();
   const old = Promise.withResolvers<Device>();
   f.page.snapshot = () => old.promise;
   await f.tick();
   f.lens.changed({ ...worn, wear: 'off' });
   f.lens.changed({ sn: 'ring', wear: 'worn', battery: 95 });
   old.resolve(worn);
   await settle();
   expect(f.events).toEqual([]);
   expect(f.writes).toEqual([]);
});

test('hiding the phone does not exit a live glasses page; leaving the plugin clears it', async () => {
   const f = fixture();
   const phone = Object.assign(new EventTarget(), { hidden: false });
   const page = new EventTarget();
   const stop = observe({
      onEvenHubEvent() { return () => {}; },
      onDeviceStatusChanged() { return () => {}; },
   }, f.lens, phone, page);
   try {
      await f.open();
      phone.hidden = true;
      phone.dispatchEvent(new globalThis.Event('visibilitychange'));
      await settle();
      expect(f.requests.at(-1)?.wear).toBe('worn');
      expect(f.writes).toEqual([dashFrame]);
      page.dispatchEvent(new globalThis.Event('pagehide'));
      await settle();
      expect(f.writes.at(-1)).toBeNull();
      expect(f.requests.at(-1)?.wear).toBe('background');
   } finally {
      stop();
   }
});

test('negative device event clears immediately, invalidates an outstanding frame and disables taps', async () => {
   const f = fixture();
   await f.open();
   expect(f.requests[0]).toEqual({ wear: 'unknown', ready: false, seen: 0, battery: null, ring: false });
   expect(f.writes).toEqual([dashFrame]);
   const late = Promise.withResolvers<Frame>();
   f.link.frame = () => late.promise;
   await f.tick();
   f.lens.changed({ ...worn, wear: 'disconnected', battery: null });
   late.resolve({ ...dashFrame, revision: 2 });
   await settle();
   await f.lens.input('select');
   expect(f.writes).toEqual([dashFrame, null]);
   expect(f.gestures).toEqual([]);
   expect(f.reports.at(-1)?.status.battery).toBeNull();
});

test('a stalled SDK write cannot acknowledge the frame or overtake a background clear', async () => {
   const f = fixture();
   const pending = Promise.withResolvers<boolean>();
   f.page.show = async value => { f.writes.push(value); return value ? pending.promise : true; };
   await f.open();
   await f.tick();
   expect(f.requests.at(-1)?.seen).toBe(0);
   f.lens.visible(false);
   await f.tick();
   await f.tick();
   expect(f.requests.filter(r => r.wear === 'background')).toEqual([
      { wear: 'background', ready: false, seen: 0, battery: 84, ring: false },
   ]);
   expect(f.writes).toEqual([dashFrame]);
   pending.resolve(true);
   await settle();
   expect(f.writes).toEqual([dashFrame, null]);
   f.lens.visible(true);
   await settle();
   expect(f.requests.at(-1)).toEqual({ wear: 'unknown', ready: false, seen: 0, battery: 84, ring: false });
   await f.tick();
   expect(f.writes).toEqual([dashFrame, null, dashFrame]);
});

test('rejected display update never advances seen; retry only from a fresh frame', async () => {
   const f = fixture();
   f.page.show = async value => { f.writes.push(value); return !value || f.writes.length > 1; };
   await f.open();
   await f.tick();
   expect(f.requests.at(-1)?.seen).toBe(0);
   expect(f.writes).toEqual([dashFrame, null, dashFrame]);
   await f.tick();
   expect(f.requests.at(-1)?.seen).toBe(1);
});

test('late network response, replay and duplicate cannot roll back the acknowledged revision', async () => {
   const f = fixture();
   await f.open();
   const delayed = Promise.withResolvers<Frame>();
   f.link.frame = () => delayed.promise;
   await f.tick();
   const newer = { ...dashFrame, revision: 3 };
   f.link.frame = async () => newer;
   await f.tick();
   delayed.resolve({ ...dashFrame, revision: 2 });
   await f.tick();
   f.link.frame = async () => dashFrame;
   await f.tick();
   await f.lens.input('up');
   expect(f.writes).toEqual([dashFrame, newer]);
   expect(f.gestures).toEqual([[3, 'up', 'unknown', null]]);
});

for (const source of ['device', 'companion']) {
   test(`${source} silence for three periods blanks the lens and blocks gestures`, async () => {
      const f = fixture();
      await f.open();
      if (source === 'device') f.page.snapshot = () => new Promise(() => {});
      else f.link.frame = async () => { throw new Error('offline'); };
      await f.tick();
      await f.tick();
      expect(f.writes).toEqual([dashFrame]);
      await f.tick();
      await f.lens.input('down');
      expect(f.writes).toEqual([dashFrame, null]);
      expect(f.gestures).toEqual([]);
   });
}

test('double tap exits on dashboard/idle and sends back on queue/call/telegram/pulse', async () => {
   const f = fixture();
   await f.open();
   // Root dashboard: double tap opens system exit dialog
   await f.lens.input('double', 'glasses_r');
   expect(f.gestures.at(-1)).toEqual([1, 'exit', 'glasses_r', null]);
   expect(f.events).toEqual(['start', 'dialog']);

   let rev = 2;
   for (const mode of ['queue', 'call', 'telegram', 'pulse'] as const) {
      f.link.frame = async () => ({ ...dashFrame, revision: rev, mode });
      await f.tick();
      await f.lens.input('double', 'ring');
      expect(f.gestures.at(-1)).toEqual([rev, 'back', 'ring', null]);
      rev++;
   }
   // Must never have opened exit dialog on any non-root mode
   expect(f.events).toEqual(['start', 'dialog']);

   // Idle: double tap opens exit dialog again
   f.link.frame = async () => ({ ...dashFrame, revision: rev, mode: 'idle' });
   await f.tick();
   await f.lens.input('double', 'glasses_l');
   expect(f.gestures.at(-1)).toEqual([rev, 'exit', 'glasses_l', null]);
   expect(f.events).toEqual(['start', 'dialog', 'dialog']);
});

test('SDK routes R1 ring, temple sources, LONG_PRESS, text/list/menu events without phantom clicks', async () => {
   const f = fixture();
   await f.open();
   async function send(type: string, jsonData: Record<string, unknown>) {
      handleEvent(evenHubEventFromJson({ type, jsonData }), f.lens, active => f.lens.visible(active));
      await settle();
   }

   // Ignored: text CLICK_EVENT and header containerID 1
   await send('textEvent', { containerID: 2, eventType: Event.CLICK_EVENT });
   await send('textEvent', { containerID: 1, eventType: Event.SCROLL_TOP_EVENT });
   expect(f.gestures).toEqual([]);

   // Capture containerID 2 scrolls
   await send('textEvent', { containerID: 2, eventType: Event.SCROLL_TOP_EVENT });
   await send('textEvent', { containerID: 2, eventType: Event.SCROLL_BOTTOM_EVENT });

   // System events with sources (including omitted zero CLICK_EVENT and R1 ring LONG_PRESS)
   await send('sysEvent', { eventSource: EventSourceType.TOUCH_EVENT_FROM_GLASSES_R });
   await send('sysEvent', { eventType: Event.LONG_PRESS_EVENT, eventSource: EventSourceType.TOUCH_EVENT_FROM_RING });
   await send('sysEvent', { eventType: Event.LONG_PRESS_RELEASE_EVENT, eventSource: EventSourceType.TOUCH_EVENT_FROM_RING });
   await send('sysEvent', { eventType: Event.CLICK_EVENT, eventSource: EventSourceType.TOUCH_EVENT_FROM_GLASSES_L });

   // List & Menu events with index
   await send('listEvent', { containerID: 2, eventType: Event.CLICK_EVENT, currentSelectItemIndex: 1 });
   await send('listEvent', { containerID: 2, eventType: Event.SCROLL_BOTTOM_EVENT, currentSelectItemIndex: 2 });
   await send('menuItemClickEvent', { itemID: 5 });

   expect(f.gestures).toEqual([
      [1, 'up', 'unknown', null],
      [1, 'down', 'unknown', null],
      [1, 'select', 'glasses_r', null],
      [1, 'hold_start', 'ring', null],
      [1, 'hold_end', 'ring', null],
      [1, 'select', 'glasses_l', null],
      [1, 'select', 'unknown', 1],
      [1, 'down', 'unknown', 2],
      [1, 'menu', 'unknown', 5],
   ]);

   // Ring detection persisted into next /frame status
   await f.tick();
   expect(f.requests.at(-1)?.ring).toBe(true);

   // System exit clears lens
   await send('sysEvent', { eventType: Event.SYSTEM_EXIT_EVENT });
   expect(f.writes.at(-1)).toBeNull();
   expect(f.requests.at(-1)).toEqual({ wear: 'background', ready: false, seen: 0, battery: 84, ring: true });
});

test('hold_end queued while hold_start POST is in-flight is never dropped', async () => {
   const f = fixture();
   await f.open();
   const inFlight = Promise.withResolvers<void>();
   let calls = 0;
   f.link.gesture = async (revision, gesture, source, index) => {
      f.gestures.push([revision, gesture, source, index]);
      if (++calls === 1) await inFlight.promise;
   };
   const startPromise = f.lens.input('hold_start', 'ring');
   await f.lens.input('hold_end', 'ring');
   expect(f.gestures).toEqual([[1, 'hold_start', 'ring', null]]);
   inFlight.resolve();
   await startPromise;
   await settle();
   expect(f.gestures).toEqual([
      [1, 'hold_start', 'ring', null],
      [1, 'hold_end', 'ring', null],
   ]);
});

test('409 refreshes without blanking or replay; 401 revokes link and stops polling; disconnect clears lens', async () => {
   const f = fixture();
   await f.open();
   const nextFrame: Frame = { ...dashFrame, revision: 2, title: 'СВОДКА · ОБНОВЛЕНО' };
   f.link.frame = async status => { f.requests.push(status); return nextFrame; };
   f.link.gesture = async (revision, gesture, source, index) => {
      f.gestures.push([revision, gesture, source, index]);
      throw new HttpError(409);
   };
   await f.lens.input('select');
   await settle();
   expect(f.requests).toHaveLength(3);
   expect(f.gestures).toEqual([[1, 'select', 'unknown', null]]);
   // Must transition directly to newest frame without calling show(null)
   expect(f.writes).toEqual([dashFrame, nextFrame]);
   expect(f.writes).not.toContain(null);

   f.link.frame = async status => { f.requests.push(status); throw new HttpError(401); };
   await f.tick();
   await f.tick();
   expect(f.requests).toHaveLength(4);
   expect(f.events).toEqual(['start', 'expired']);
   expect(f.writes.at(-1)).toBeNull();

   const f2 = fixture();
   await f2.open();
   expect(f2.writes).toEqual([dashFrame]);
   f2.lens.disconnect();
   await settle();
   expect(f2.writes).toEqual([dashFrame, null]);
   const before = f2.requests.length;
   await f2.tick();
   expect(f2.requests).toHaveLength(before);
});

test('adaptive idle backoff polls at 1000ms when worn/active, backs off to 5000ms when idle, and wakes immediately on onDeviceStatusChanged', async () => {
   const f = fixture();
   let statusHandler: ((status: DeviceStatus) => void) | null = null;
   const scheduled: { id: number; ms: number; fn: () => void; cancelled: boolean }[] = [];
   let nextId = 1;
   const timers: PollTimers = {
      setTimeout(fn, ms) {
         const entry = { id: nextId++, ms, fn, cancelled: false };
         scheduled.push(entry);
         return entry.id as unknown as ReturnType<typeof setTimeout>;
      },
      clearTimeout(id) {
         const entry = scheduled.find(e => e.id === (id as unknown as number));
         if (entry) entry.cancelled = true;
      },
   };
   const activeEntry = () => scheduled.findLast(e => !e.cancelled);

   const stop = observe({
      onEvenHubEvent() { return () => {}; },
      onDeviceStatusChanged(cb) { statusHandler = cb; return () => {}; },
   }, f.lens, new EventTarget(), new EventTarget(), timers);

   try {
      // Unpaired/unknown starts backed off at 5000ms
      expect(f.lens.pollIntervalMs()).toBe(IDLE_POLL_MS);
      expect(activeEntry()?.ms).toBe(IDLE_POLL_MS);

      // Connecting & wearing switches to 1000ms active polling
      await f.open();
      expect(f.lens.pollIntervalMs()).toBe(ACTIVE_POLL_MS);
      expect(activeEntry()?.ms).toBe(ACTIVE_POLL_MS);

      // Every non-worn state backs off to 5000ms once cleared
      for (const idleWear of ['off', 'case', 'charging', 'disconnected', 'unknown'] as const) {
         f.page.snapshot = async () => ({ ...worn, wear: idleWear });
         await f.tick();
         expect(f.lens.pollIntervalMs()).toBe(IDLE_POLL_MS);
         expect(activeEntry()?.ms).toBe(IDLE_POLL_MS);
      }

      // Putting glasses back on triggers instant wakeup via onDeviceStatusChanged without waiting 5000ms
      f.page.snapshot = async () => worn;
      const requestsBeforeWake = f.requests.length;
      statusHandler!({ sn: 'g2', connectType: DeviceConnectType.Connected, isWearing: true, batteryLevel: 82 } as DeviceStatus);
      await settle();
      expect(f.lens.pollIntervalMs()).toBe(ACTIVE_POLL_MS);
      expect(activeEntry()?.ms).toBe(ACTIVE_POLL_MS);
      expect(f.requests.length).toBeGreaterThan(requestsBeforeWake);
      expect(f.requests.at(-1)?.wear).toBe('worn');
      expect(f.writes.at(-1)).toEqual(dashFrame);
   } finally {
      stop();
   }
   expect(activeEntry()).toBeUndefined();
});

test('display().show() retries a single failed textContainerUpgrade once before failing', async () => {
   let upgradeCalls = 0;
   let results: boolean[] = [false, true];
   const rebuilds: RebuildPageContainer[] = [];
   const bridge = {
      async getDeviceInfo() { return null; },
      async createStartUpPageContainer() { return StartUpPageCreateResult.success; },
      async rebuildPageContainer(page: RebuildPageContainer) { rebuilds.push(page); return true; },
      async textContainerUpgrade() {
         upgradeCalls++;
         return results.shift() ?? false;
      },
      async shutDownPageContainer() { return true; },
   } as unknown as EvenAppBridge;

   const page = display(bridge);
   expect(await page.start()).toBe(true);
   expect(await page.show(dashFrame)).toBe(true);
   expect(rebuilds).toHaveLength(1);

   // Transient failure on first attempt succeeds on retry without rebuilding
   expect(await page.show({ ...dashFrame, revision: 2, rightLines: ['АГЕНТЫ    4 актив'] })).toBe(true);
   expect(upgradeCalls).toBe(2);
   expect(rebuilds).toHaveLength(1);

   // Persistent failure (both attempts fail) returns false after retrying once
   results = [false, false];
   upgradeCalls = 0;
   expect(await page.show({ ...dashFrame, revision: 3, rightLines: ['АГЕНТЫ    5 актив'] })).toBe(false);
   expect(upgradeCalls).toBe(2);
   expect(rebuilds).toHaveLength(1);
});

test('Ring1 snapshot sets ring flag without claiming G2 wear', async () => {
   const f = fixture();
   f.page.snapshot = async () => ({ sn: 'r1-7', wear: 'off', battery: 90, kind: 'ring' });
   await f.open();
   expect(f.requests.at(-1)).toEqual({ wear: 'unknown', ready: false, seen: 0, battery: null, ring: true });
   expect(f.events).toEqual([]);
   expect(f.writes).toEqual([]);
});

test('display() detects Ring1 snapshot, validates SDK containers, and uses zero-flicker upgrades within topology', async () => {
   const rebuilds: RebuildPageContainer[] = [];
   const upgrades: TextContainerUpgrade[] = [];
   let deviceInfo: unknown = {
      model: DeviceModel.Ring1,
      sn: 'r1-42',
      status: new DeviceStatus({ sn: 'r1-42', connectType: DeviceConnectType.Connected, batteryLevel: 90 }),
   };
   const bridge = {
      async getDeviceInfo() { return deviceInfo; },
      async createStartUpPageContainer() { return StartUpPageCreateResult.success; },
      async rebuildPageContainer(page: RebuildPageContainer) { rebuilds.push(page); return true; },
      async textContainerUpgrade(up: TextContainerUpgrade) { upgrades.push(up); return true; },
      async shutDownPageContainer() { return true; },
   } as unknown as EvenAppBridge;

   const page = display(bridge);
   expect(await page.snapshot()).toEqual({ sn: 'r1-42', wear: 'off', battery: 90, kind: 'ring' });

   deviceInfo = {
      model: DeviceModel.G2,
      sn: 'g2-01',
      status: { sn: 'g2-01', connectType: DeviceConnectType.Connected, isWearing: true, batteryLevel: 77 },
   };
   expect(await page.snapshot()).toEqual({ sn: 'g2-01', wear: 'worn', battery: 77, kind: 'glasses' });

   expect(await page.start()).toBe(true);
   // Dashboard -> rebuilds 4 containers
   expect(await page.show(dashFrame)).toBe(true);
   expect(rebuilds).toHaveLength(1);
   expect(rebuilds[0]!.containerTotalNum).toBe(4);
   expect(validateEvenHubPageContainer(rebuilds[0]!).valid).toBe(true);

   // Same dashboard topology, only right column changed -> zero-flicker textContainerUpgrade on container 3 only
   expect(await page.show({ ...dashFrame, revision: 2, rightLines: ['АГЕНТЫ    4 актив'] })).toBe(true);
   expect(rebuilds).toHaveLength(1);
   expect(upgrades).toHaveLength(1);
   expect(upgrades[0]!.containerID).toBe(3);

   // Switch to queue (3 containers) -> rebuild
   const queueFrame: Frame = {
      revision: 3, mode: 'queue', title: 'ОЧЕРЕДЬ · 2', lines: ['› A1 astra'], footer: 'Тап: открыть', page: 1, pages: 1,
   };
   expect(await page.show(queueFrame)).toBe(true);
   expect(rebuilds).toHaveLength(2);
   expect(rebuilds[1]!.containerTotalNum).toBe(3);
   expect(rebuilds[1]!.textObject![1]!.borderWidth).toBe(0);
   expect(validateEvenHubPageContainer(rebuilds[1]!).valid).toBe(true);

   // Same 'pane' topology switching queue -> call (no review border change) -> textContainerUpgrade only
   const callFrame: Frame = {
      revision: 4, mode: 'call', title: 'CARLY · 00:12', lines: ['Слушаю…'], footer: 'Тап: перебить', page: 1, pages: 1,
   };
   expect(await page.show(callFrame)).toBe(true);
   expect(rebuilds).toHaveLength(2);
   expect(upgrades.length).toBeGreaterThan(1);

   // Review border toggle -> rebuild with borderWidth: 2, borderColor: 3, borderRadius: 8, paddingLength: 10
   expect(await page.show({ ...queueFrame, revision: 5, review: true })).toBe(true);
   expect(rebuilds).toHaveLength(3);
   const bodyProp = rebuilds[2]!.textObject![1]!;
   expect(bodyProp.borderWidth).toBe(2);
   expect(bodyProp.borderColor).toBe(3);
   expect(bodyProp.borderRadius).toBe(8);
   expect(bodyProp.paddingLength).toBe(10);

   // Pulse -> 2 lower-half containers
   expect(await page.show({ revision: 6, mode: 'pulse', title: '● ЗАПИСЬ', lines: ['А2 · Телефон'], page: 1, pages: 1 })).toBe(true);
   expect(rebuilds).toHaveLength(4);
   expect(rebuilds[3]!.containerTotalNum).toBe(2);
   expect(rebuilds[3]!.textObject![0]!.yPosition).toBe(126);
   expect(rebuilds[3]!.textObject![1]!.yPosition).toBe(176);
   expect(validateEvenHubPageContainer(rebuilds[3]!).valid).toBe(true);

   // Idle / null -> blank single container
   expect(await page.show(null)).toBe(true);
   expect(rebuilds).toHaveLength(5);
   expect(rebuilds[4]!.containerTotalNum).toBe(1);
   expect(rebuilds[4]!.textObject![0]!.content).toBe('');
});

test('multi-container layout clamps wide Cyrillic, surrogate pairs, and pagination to Variant A pixel widths', () => {
   const dash = layout({
      revision: 1,
      mode: 'dashboard',
      title: 'Ж'.repeat(48),
      lines: [
         'Ш'.repeat(30),
         'i'.repeat(28) + '𐍈ещё',
         'строка\nс переносом',
         'WEEK 64% · CLD 72%',
         'USDT 88.1₽',
         'OMP 2 · AGY 3 · 1W',
         '7я строка отсекается',
      ],
      rightLines: [
         '● AGY tern-g2 · ЖДЁТ',
         'Алекс (3) · 2м',
         'Дизайн команда (1) · 14м',
         'АГЕНТЫ ' + 'Ж'.repeat(25),
         'Мама (1) · 1ч',
         'OZON: Курьер 4м',
         'лишняя 7я строка',
      ],
      footer: 'Ф'.repeat(60),
      page: 2,
      pages: 9,
   });
   expect(dash.topology).toBe('dashboard');
   expect(dash.containers).toHaveLength(4);
   expect(validateEvenHubPageContainer(toPageContainers(dash)).valid).toBe(true);
   const [hdr, left, right, foot] = dash.containers;
   // Exact Variant A Split Mirror geometry inside 576x288
   expect(hdr).toMatchObject({ id: 1, name: 'hdr', x: 8, y: 4, w: WIDTH, h: 34, textColor: 3, capture: false });
   expect(left).toMatchObject({ id: 2, name: 'left', x: 8, y: 42, w: LEFT_WIDTH, h: 204, textColor: 4, capture: true });
   expect(right).toMatchObject({ id: 3, name: 'right', x: 254, y: 42, w: RIGHT_WIDTH, h: 204, textColor: 4, capture: false });
   expect(foot).toMatchObject({ id: 4, name: 'foot', x: 8, y: 250, w: WIDTH, h: 32, textColor: 2, capture: false });
   expect(LEFT_WIDTH).toBe(236);
   expect(RIGHT_WIDTH).toBe(314);

   expect(hdr!.content).toMatch(/^Ж+…  2\/9$/);
   expect(getTextWidth(hdr!.content)).toBeLessThanOrEqual(WIDTH);
   const leftRows = left!.content.split('\n');
   const rightRows = right!.content.split('\n');
   expect(leftRows).toHaveLength(MAX_ROWS);
   expect(rightRows).toHaveLength(MAX_ROWS);
   for (const line of leftRows) {
      expect(getTextWidth(line)).toBeLessThanOrEqual(LEFT_WIDTH);
   }
   expect(leftRows[2]).toBe('строка с переносом');
   for (const line of rightRows) {
      expect(getTextWidth(line)).toBeLessThanOrEqual(RIGHT_WIDTH);
   }
   // Russian chat names + unread badge + relative age never clip in 314px right column
   expect(rightRows[1]).toBe('Алекс (3) · 2м');
   expect(rightRows[2]).toBe('Дизайн команда (1) · 14м');
   expect(rightRows[5]).toBe('OZON: Курьер 4м');
   expect(clampRow('Алекс (3) · 2м', RIGHT_WIDTH)).toBe('Алекс (3) · 2м');
   expect(getTextWidth(foot!.content)).toBeLessThanOrEqual(WIDTH);
   expect(measureTextWrap(left!.content, LEFT_WIDTH).height).toBeLessThanOrEqual(204);
   expect(measureTextWrap(right!.content, RIGHT_WIDTH).height).toBeLessThanOrEqual(204);

   // Review body clamps inside 560 - 14 = 546px inset width and never duplicates page tag
   const reviewPane = layout({
      revision: 2,
      mode: 'telegram',
      title: 'ОТВЕТ › Алекс  1/2',
      lines: ['Ж'.repeat(40), 'Вторая строка голосового ответа для подтверждения'],
      review: true,
      footer: '«Устраивает» / 2×: Отпр · 1×: Черновик',
      page: 1,
      pages: 2,
   });
   expect(reviewPane.topology).toBe('pane');
   expect(reviewPane.review).toBe(true);
   expect(reviewPane.containers[0]!.content).toBe('ОТВЕТ › Алекс  1/2');
   for (const line of reviewPane.containers[1]!.content.split('\n')) {
      expect(getTextWidth(line)).toBeLessThanOrEqual(WIDTH - REVIEW_INSET);
   }
   expect(toPageContainers(reviewPane).textObject[1]!.borderWidth).toBe(2);
   expect(toPageContainers(reviewPane).textObject[1]!.paddingLength).toBe(10);
   expect(validateEvenHubPageContainer(toPageContainers(reviewPane)).valid).toBe(true);
});

test('live lens mirror renders Variant A Split Mirror, bordered voice review, pulse, and idle cleanly', () => {
   const mkEls = (): MirrorElements => ({
      screen: { dataset: {} },
      hdr: { hidden: true, textContent: '' },
      body: { hidden: true },
      left: { textContent: '' },
      right: { hidden: true, textContent: '' },
      foot: { hidden: true, textContent: '' },
      empty: { hidden: false },
   });
   const els = mkEls();

   // Variant A dashboard
   const splitFrame: Frame = {
      revision: 10,
      mode: 'dashboard',
      title: 'TERN · HUD',
      lines: ['ЧТ 31 ДЕК · 85%', '19:14', 'WEEK 64%', 'USDT 88.1₽', 'OMP 2 · AGY 3', 'OK <50ms'],
      rightLines: ['● AGY tern-g2 · ЖДЁТ', 'Алекс (3) · 2м', 'Дизайн (1) · 14м', 'Мама (1) · 1ч', 'OZON: Курьер 4м'],
      footer: 'Свайп: список · Удерж: ответ',
      page: 1,
      pages: 1,
   };
   const splitState = applyMirror(els, splitFrame);
   expect(splitState.active).toBe(true);
   expect(splitState.dual).toBe(true);
   expect(els.screen.dataset.mode).toBe('dashboard');
   expect(els.screen.dataset.topology).toBe('dashboard');
   expect(els.screen.dataset.review).toBe('false');
   expect(els.empty.hidden).toBe(true);
   expect(els.hdr.hidden).toBe(false);
   expect(els.body.hidden).toBe(false);
   expect(els.right.hidden).toBe(false);
   expect(els.foot.hidden).toBe(false);
   expect(els.left.textContent).toContain('USDT 88.1₽');
   expect(els.right.textContent).toContain('Алекс (3) · 2м');
   expect(els.right.textContent).toContain('OZON: Курьер 4м');

   // Bordered voice review state on telegram pane
   const reviewFrame: Frame = {
      revision: 11,
      mode: 'telegram',
      title: 'ОТВЕТ › Алекс',
      lines: ['Буду через 10 минут, захвати кофе'],
      footer: '«Устраивает» / 2×: Отпр · 1×: Черновик',
      review: true,
      page: 1,
      pages: 1,
   };
   applyMirror(els, reviewFrame);
   expect(els.screen.dataset.mode).toBe('telegram');
   expect(els.screen.dataset.topology).toBe('pane');
   expect(els.screen.dataset.review).toBe('true');
   expect(els.right.hidden).toBe(true);
   expect(els.right.textContent).toBe('');
   expect(els.left.textContent).toBe('Буду через 10 минут, захвати кофе');
   expect(els.foot.hidden).toBe(false);

   // Pulse hides footer
   applyMirror(els, { revision: 12, mode: 'pulse', title: '● ЗАПИСЬ', lines: ['Говорите…'], page: 1, pages: 1 });
   expect(els.screen.dataset.mode).toBe('pulse');
   expect(els.screen.dataset.review).toBe('false');
   expect(els.foot.hidden).toBe(true);

   // Idle / null blanks mirror text for privacy
   expect(mirrorState(null).active).toBe(false);
   applyMirror(els, null);
   expect(els.screen.dataset.mode).toBe('idle');
   expect(els.screen.dataset.topology).toBe('blank');
   expect(els.screen.dataset.review).toBe('false');
   expect(els.empty.hidden).toBe(false);
   expect(els.hdr.textContent).toBe('');
   expect(els.left.textContent).toBe('');
   expect(els.right.textContent).toBe('');
   expect(els.foot.textContent).toBe('');
});

test('Even Hub Home Widget layout.json and manifest.json satisfy Astra v3 geometry & 20..100px PNG limits', () => {
   const layoutJson = JSON.parse(readFileSync(new URL('../public/widget/layout.json', import.meta.url), 'utf8'));
   const manifestJson = JSON.parse(readFileSync(new URL('../public/widget/manifest.json', import.meta.url), 'utf8'));

   expect(manifestJson.layout).toBe('layout.json');
   expect(manifestJson.data.endpoint).toBe('http://127.0.0.1:47621/widget');
   expect(manifestJson.data.request.url).toBe('http://127.0.0.1:47621/widget');
   expect(manifestJson.data.request.body.binding.from).toBe('config.binding');
   expect(typeof manifestJson.defaultData.config.binding).toBe('string');
   expect(manifestJson.defaultData.config.binding.length).toBeGreaterThan(0);

   // Card: 3 text + 4 image = 7 containers inside 352x288
   expect(layoutJson.card.containerTotalNum).toBe(7);
   expect(layoutJson.card.textObject).toHaveLength(3);
   expect(layoutJson.card.imageObject).toHaveLength(4);
   for (const box of [...layoutJson.card.textObject, ...layoutJson.card.imageObject]) {
      expect(box.xPosition + box.width).toBeLessThanOrEqual(352);
      expect(box.yPosition + box.height).toBeLessThanOrEqual(288);
   }
   for (const img of layoutJson.card.imageObject) {
      expect(img.width).toBeGreaterThanOrEqual(20);
      expect(img.width).toBeLessThanOrEqual(100);
      expect(img.height).toBeGreaterThanOrEqual(20);
      expect(img.height).toBeLessThanOrEqual(100);
   }

   // Expanded: 8 text + 4 image = 12 containers inside 576x288
   expect(layoutJson.expanded.containerTotalNum).toBe(12);
   expect(layoutJson.expanded.textObject).toHaveLength(8);
   expect(layoutJson.expanded.imageObject).toHaveLength(4);
   for (const box of [...layoutJson.expanded.textObject, ...layoutJson.expanded.imageObject]) {
      expect(box.xPosition + box.width).toBeLessThanOrEqual(576);
      expect(box.yPosition + box.height).toBeLessThanOrEqual(288);
   }
   for (const img of layoutJson.expanded.imageObject) {
      expect(img.width).toBeGreaterThanOrEqual(20);
      expect(img.width).toBeLessThanOrEqual(100);
      expect(img.height).toBeGreaterThanOrEqual(20);
      expect(img.height).toBeLessThanOrEqual(100);
   }

   // Representative live Astra v3 Cyrillic strings fit without wrapping overflow
   const byName = (arr: Array<{ containerName: string; width: number; height: number }>, name: string) =>
      arr.find(c => c.containerName === name)!;
   expect(measureTextWrap('ЖДЁТ: 2 или 3 ряда?\nAGY · Виджет G2 · 4м', byName(layoutJson.card.textObject, 'focus').width).height)
      .toBeLessThanOrEqual(56);
   expect(measureTextWrap('Аня (2) · 10:16\nТы уже дома?', byName(layoutJson.card.textObject, 'notice').width).height)
      .toBeLessThanOrEqual(56);
   expect(measureTextWrap('CDX 37%\nAGY 4%', byName(layoutJson.card.textObject, 'quota').width).height)
      .toBeLessThanOrEqual(56);
   expect(measureTextWrap('Команда (3) · 10:14\nИра: сборка готова', byName(layoutJson.expanded.textObject, 'notice2').width).height)
      .toBeLessThanOrEqual(56);
});

test('newer frame revision arriving mid-write coalesces without blanking the lens', async () => {
   let currentFrame: Frame = { ...dashFrame, revision: 1 };
   const f = fixture(currentFrame);
   f.link.frame = async status => {
      f.requests.push(status);
      return currentFrame;
   };
   const firstWrite = Promise.withResolvers<boolean>();
   let calls = 0;
   f.page.show = async value => {
      f.writes.push(value);
      calls++;
      if (calls === 1) return firstWrite.promise;
      return true;
   };
   await f.open();
   expect(f.writes.map(w => w?.revision ?? null)).toEqual([1]);

   // While rev 1 is still in flight, rev 2 and rev 3 arrive -> coalesced, no blanking
   currentFrame = { ...dashFrame, revision: 2 };
   await f.tick();
   currentFrame = { ...dashFrame, revision: 3 };
   await f.tick();
   expect(f.writes.map(w => w?.revision ?? null)).toEqual([1]);

   // Once rev 1 finishes, Lens commits rev 1 and immediately dispatches ONLY rev 3 (never null!)
   firstWrite.resolve(true);
   await settle();
   expect(f.writes.map(w => w?.revision ?? null)).toEqual([1, 3]);
   expect(f.reports.at(-1)?.frame?.revision).toBe(3);
   expect(f.reports.at(-1)?.status.seen).toBe(3);
});
