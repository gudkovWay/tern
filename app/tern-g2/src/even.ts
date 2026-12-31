import {
   CreateStartUpPageContainer, DeviceConnectType, DeviceModel, EventSourceType, ImageContainerProperty,
   ImageRawDataUpdate, ImageRawDataUpdateResult, OsEventTypeList as Event, RebuildPageContainer,
   StartUpPageCreateResult, TextContainerProperty, TextContainerUpgrade,
   type DeviceStatus, type EvenAppBridge, type EvenHubEvent,
} from '@evenrealities/even_hub_sdk';
import {
   createBrowserHudTileRenderer, HUD_HEIGHT, HUD_WIDTH, TILE_GRID,
   type EncodedTile, type HudTileRenderer,
} from './canvas_hud';
import {
   ACTIVE_POLL_MS, layout, type Device, type DeviceKind, type Lens, type Page, type PageLayout, type Topology,
} from './lens';
import type { Frame, InputSource, Wear } from './protocol';

export function wear(status: DeviceStatus): Wear {
   if (status.connectType === DeviceConnectType.Disconnected || status.connectType === DeviceConnectType.ConnectionFailed) {
      return 'disconnected';
   }
   if (status.connectType !== DeviceConnectType.Connected) return 'unknown';
   if (status.isInCase === true) return 'case';
   if (status.isCharging === true) return 'charging';
   if (status.isWearing === false) return 'off';
   return status.isWearing === true ? 'worn' : 'unknown';
}

export function battery(status: DeviceStatus): number | null {
   return typeof status.batteryLevel === 'number' && Number.isFinite(status.batteryLevel)
      ? Math.max(0, Math.min(100, Math.round(status.batteryLevel)))
      : null;
}

function device(status: DeviceStatus, kind: DeviceKind = 'unknown'): Device {
   return { sn: status.sn, wear: wear(status), battery: battery(status), kind };
}

export function mapSource(source?: EventSourceType): InputSource {
   switch (source) {
      case EventSourceType.TOUCH_EVENT_FROM_GLASSES_R: return 'glasses_r';
      case EventSourceType.TOUCH_EVENT_FROM_GLASSES_L: return 'glasses_l';
      case EventSourceType.TOUCH_EVENT_FROM_RING: return 'ring';
      default: return 'unknown';
   }
}

export function toPageContainers(spec: PageLayout) {
   return {
      containerTotalNum: spec.containers.length,
      textObject: spec.containers.map(c => new TextContainerProperty({
         containerID: c.id,
         containerName: c.name,
         xPosition: c.x,
         yPosition: c.y,
         width: c.w,
         height: c.h,
         textColor: c.textColor,
         isEventCapture: c.capture ? 1 : 0,
         borderWidth: c.border ? 2 : 0,
         borderColor: 3,
         borderRadius: 8,
         paddingLength: c.border ? 10 : 0,
         content: c.content,
      })),
   };
}

export const IMAGE_CAPTURE_ID = 5;

export function toImagePageContainers() {
   return {
      containerTotalNum: TILE_GRID.length + 1,
      imageObject: TILE_GRID.map(tile => new ImageContainerProperty({
         containerID: tile.id,
         containerName: tile.name,
         xPosition: tile.x,
         yPosition: tile.y,
         width: tile.w,
         height: tile.h,
         zOrderIndex: tile.zOrder,
      })),
      textObject: [new TextContainerProperty({
         containerID: IMAGE_CAPTURE_ID,
         containerName: 'capture',
         xPosition: 0,
         yPosition: 0,
         width: HUD_WIDTH,
         height: HUD_HEIGHT,
         isEventCapture: 1,
         content: '',
         zOrderIndex: 1,
      })],
   };
}

type ImageFormat = 'png' | 'gray4';

function isImageFormatError(result: ImageRawDataUpdateResult): boolean {
   return ImageRawDataUpdateResult.isImageToGray4Failed(result) ||
      ImageRawDataUpdateResult.isImageSizeInvalid(result) ||
      ImageRawDataUpdateResult.isImageException(result);
}

export function display(bridge: EvenAppBridge, tileRenderer?: HudTileRenderer | null): Page {
   let activeTopology: Topology | 'image' = 'blank';
   let activeReview = false;
   let rendered = new Map<number, string>();
   let tileHashes = new Map<number, number>();
   const tileByteCache = new Map<string, Uint8Array>();
   const MAX_TILE_CACHE = 32;
   let imageFormat: ImageFormat | null = null;
   let imageFallback = false;
   let surface: HudTileRenderer | null | undefined = tileRenderer;

   function resolveSurface(): HudTileRenderer | null {
      if (surface === undefined) surface = createBrowserHudTileRenderer();
      return surface;
   }

   async function encodeTileBytes(tile: EncodedTile, format: ImageFormat): Promise<Uint8Array> {
      const key = `${format}:${tile.hash}`;
      const cached = tileByteCache.get(key);
      if (cached) {
         // Refresh LRU recency
         tileByteCache.delete(key);
         tileByteCache.set(key, cached);
         return cached;
      }
      const bytes = format === 'png' ? await tile.encodePng() : tile.encodeGray4();
      if (tileByteCache.size >= MAX_TILE_CACHE) {
         const oldest = tileByteCache.keys().next().value;
         if (oldest !== undefined) tileByteCache.delete(oldest);
      }
      tileByteCache.set(key, bytes);
      return bytes;
   }

   async function sendTile(tile: EncodedTile, format: ImageFormat, preEncoded?: Uint8Array): Promise<ImageRawDataUpdateResult> {
      try {
         const bytes = preEncoded ?? await encodeTileBytes(tile, format);
         const raw = await bridge.updateImageRawData(new ImageRawDataUpdate({
            containerID: tile.id,
            containerName: tile.name,
            imageData: bytes,
         }));
         return ImageRawDataUpdateResult.normalize(raw);
      } catch {
         return ImageRawDataUpdateResult.sendFailed;
      }
   }

   async function showText(frame: Frame | null): Promise<boolean> {
      const next = layout(frame);
      if (next.topology !== 'blank' && next.topology === activeTopology && next.review === activeReview) {
         for (const c of next.containers) {
            if (rendered.get(c.id) === c.content) continue;
            const sendUpgrade = () => bridge.textContainerUpgrade(new TextContainerUpgrade({
               containerID: c.id,
               containerName: c.name,
               content: c.content,
            })).catch(() => false);
            const ok = (await sendUpgrade()) || (await sendUpgrade());
            if (!ok) {
               rendered.delete(c.id);
               return false;
            }
            rendered.set(c.id, c.content);
         }
         return true;
      }
      const page = new RebuildPageContainer(toPageContainers(next));
      if (!(await bridge.rebuildPageContainer(page))) return false;
      activeTopology = next.topology;
      activeReview = next.review;
      rendered = new Map(next.containers.map(c => [c.id, c.content]));
      tileHashes.clear();
      return true;
   }

   async function showImage(frame: Frame): Promise<boolean> {
      const activeSurface = resolveSurface();
      if (!activeSurface) return showText(frame);

      let tiles: EncodedTile[];
      try {
         tiles = activeSurface.render(frame);
      } catch {
         imageFallback = true;
         return showText(frame);
      }

      if (activeTopology !== 'image') {
         const page = new RebuildPageContainer(toImagePageContainers());
         const ok = await bridge.rebuildPageContainer(page).catch(() => false);
         if (!ok) {
            imageFallback = true;
            return showText(frame);
         }
         activeTopology = 'image';
         activeReview = false;
         rendered.clear();
         tileHashes.clear();
      }

      const dirty = tiles.filter(tile => tileHashes.get(tile.id) !== tile.hash);
      if (dirty.length === 0) return true;

      // Pre-encode all dirty tiles in parallel (and warm LRU cache) before sequential BLE dispatch.
      const preEncoded = new Map<number, Uint8Array>();
      if (imageFormat !== null) {
         const fmt = imageFormat;
         const encodedList = await Promise.all(
            dirty.map(async tile => [tile.id, await encodeTileBytes(tile, fmt)] as const),
         );
         for (const [id, bytes] of encodedList) preEncoded.set(id, bytes);
      }

      for (const tile of dirty) {
         if (imageFormat === null) {
            const pngResult = await sendTile(tile, 'png');
            if (ImageRawDataUpdateResult.isSuccess(pngResult)) {
               imageFormat = 'png';
               tileHashes.set(tile.id, tile.hash);
               continue;
            }
            const grayResult = await sendTile(tile, 'gray4');
            if (ImageRawDataUpdateResult.isSuccess(grayResult)) {
               imageFormat = 'gray4';
               tileHashes.set(tile.id, tile.hash);
               continue;
            }
            imageFallback = true;
            tileHashes.clear();
            return showText(frame);
         }

         const res = await sendTile(tile, imageFormat, preEncoded.get(tile.id));
         if (ImageRawDataUpdateResult.isSuccess(res)) {
            tileHashes.set(tile.id, tile.hash);
            continue;
         }

         if (isImageFormatError(res)) {
            const alt: ImageFormat = imageFormat === 'png' ? 'gray4' : 'png';
            const altRes = await sendTile(tile, alt);
            if (ImageRawDataUpdateResult.isSuccess(altRes)) {
               imageFormat = alt;
               tileHashes.set(tile.id, tile.hash);
               continue;
            }
            imageFallback = true;
            tileHashes.clear();
            return showText(frame);
         }

         const retry = await sendTile(tile, imageFormat, preEncoded.get(tile.id));
         if (ImageRawDataUpdateResult.isSuccess(retry)) {
            tileHashes.set(tile.id, tile.hash);
            continue;
         }
         tileHashes.delete(tile.id);
         return false;
      }

      return true;
   }

   return {
      async snapshot() {
         const info = await bridge.getDeviceInfo();
         if (!info || !info.sn) return null;
         if (info.model === DeviceModel.Ring1) {
            return info.status?.sn === info.sn
               ? device(info.status, 'ring')
               : { sn: info.sn, wear: 'unknown', battery: null, kind: 'ring' };
         }
         return info.model === DeviceModel.G2 && info.status?.sn === info.sn
            ? device(info.status, 'glasses')
            : null;
      },
      async start() {
         // Start directly in 4-tile image topology when supported to avoid an extra
         // ~1s startup rebuildPageContainer cycle before the first HUD frame.
         if (!imageFallback && typeof bridge.updateImageRawData === 'function' && resolveSurface()) {
            const imgStart = new CreateStartUpPageContainer(toImagePageContainers());
            const imgOk = await bridge.createStartUpPageContainer(imgStart) === StartUpPageCreateResult.success;
            if (imgOk) {
               activeTopology = 'image';
               activeReview = false;
               rendered.clear();
               tileHashes.clear();
               return true;
            }
         }
         const initial = layout(null);
         const blank = new CreateStartUpPageContainer(toPageContainers(initial));
         const ok = await bridge.createStartUpPageContainer(blank) === StartUpPageCreateResult.success;
         if (ok) {
            activeTopology = initial.topology;
            activeReview = initial.review;
            rendered = new Map(initial.containers.map(c => [c.id, c.content]));
            tileHashes.clear();
         }
         return ok;
      },
      async show(frame) {
         if (!frame || frame.mode === 'idle') {
            tileHashes.clear();
            return showText(frame);
         }
         if (frame.hud && !imageFallback && typeof bridge.updateImageRawData === 'function') {
            return showImage(frame);
         }
         return showText(frame);
      },
      exit() {
         void bridge.shutDownPageContainer(1).catch(() => false);
      },
   };
}

const CAPTURE_IDS = new Set([2, IMAGE_CAPTURE_ID]);
const CAPTURE_NAMES = new Set(['body', 'left', 'capture']);

export function handleEvent(event: EvenHubEvent, lens: Lens, foreground: (active: boolean) => void) {
   if (event.sysEvent) {
      const source = mapSource(event.sysEvent.eventSource);
      if (source === 'ring') lens.noteRing();
      // Protobuf may omit zero only inside an existing tap envelope.
      switch (event.sysEvent.eventType ?? Event.CLICK_EVENT) {
         case Event.FOREGROUND_EXIT_EVENT:
         case Event.SYSTEM_EXIT_EVENT:
         case Event.ABNORMAL_EXIT_EVENT: return foreground(false);
         case Event.FOREGROUND_ENTER_EVENT: return foreground(true);
         case Event.CLICK_EVENT: return void lens.input('select', source, null);
         case Event.DOUBLE_CLICK_EVENT: return void lens.input('double', source, null);
         case Event.LONG_PRESS_EVENT: return void lens.input('hold_start', source, null);
         case Event.LONG_PRESS_RELEASE_EVENT: return void lens.input('hold_end', source, null);
      }
      return;
   }
   if (event.menuItemClickEvent) {
      const index = typeof event.menuItemClickEvent.itemID === 'number'
         ? event.menuItemClickEvent.itemID
         : null;
      return void lens.input('menu', 'unknown', index);
   }
   if (event.listEvent) {
      const list = event.listEvent;
      const index = typeof list.currentSelectItemIndex === 'number'
         ? list.currentSelectItemIndex
         : null;
      switch (list.eventType ?? Event.CLICK_EVENT) {
         case Event.CLICK_EVENT: return void lens.input('select', 'unknown', index);
         case Event.DOUBLE_CLICK_EVENT: return void lens.input('double', 'unknown', index);
         case Event.SCROLL_TOP_EVENT: return void lens.input('up', 'unknown', index);
         case Event.SCROLL_BOTTOM_EVENT: return void lens.input('down', 'unknown', index);
      }
      return;
   }
   const text = event.textEvent;
   if (!text || (text.containerID != null && !CAPTURE_IDS.has(text.containerID)) ||
      (text.containerName && !CAPTURE_NAMES.has(text.containerName))) return;
   if (text.eventType === Event.SCROLL_TOP_EVENT) void lens.input('up', 'unknown', null);
   if (text.eventType === Event.SCROLL_BOTTOM_EVENT) void lens.input('down', 'unknown', null);
}

export type PollTimers = {
   setTimeout(fn: () => void, ms: number): ReturnType<typeof setTimeout>;
   clearTimeout(id: ReturnType<typeof setTimeout>): void;
};

export function observe(
   bridge: Pick<EvenAppBridge, 'onEvenHubEvent' | 'onDeviceStatusChanged'>, lens: Lens,
   phone: EventTarget = document, page: EventTarget = window,
   timers: PollTimers = {
      setTimeout: (fn, ms) => globalThis.setTimeout(fn, ms),
      clearTimeout: id => globalThis.clearTimeout(id),
   },
) {
   let foreground = true;
   let hidden = false;
   let stopped = false;
   let timer: ReturnType<typeof setTimeout> | null = null;
   let scheduledMs = 0;

   const cancelTimer = () => {
      if (timer !== null) {
         timers.clearTimeout(timer);
         timer = null;
         scheduledMs = 0;
      }
   };

   const schedule = (force = false) => {
      if (stopped) return;
      if (!foreground || hidden) {
         cancelTimer();
         return;
      }
      const nextMs = lens.pollIntervalMs();
      if (!force && timer !== null && scheduledMs === nextMs) return;
      cancelTimer();
      scheduledMs = nextMs;
      timer = timers.setTimeout(() => {
         timer = null;
         scheduledMs = 0;
         if (stopped) return;
         lens.tick();
         schedule();
      }, nextMs);
   };

   // A hidden phone screen is not an exit from the glasses. Continue
   // validating fresh wear/frame data for as long as Android runs us.
   // Only the SDK lifecycle or an actual page departure ends projection.
   const visibility = () => {
      lens.visible(foreground && !hidden);
      schedule();
   };
   lens.onPollIntervalChange(() => schedule());
   const offEvent = bridge.onEvenHubEvent(event => handleEvent(event, lens, active => {
      foreground = active;
      visibility();
   }));
   const offStatus = bridge.onDeviceStatusChanged(status => {
      const dev = device(status);
      const wasIdle = lens.pollIntervalMs() > ACTIVE_POLL_MS;
      lens.changed(dev);
      if (dev.wear === 'worn' && wasIdle && foreground && !hidden) {
         lens.tick();
         schedule(true);
      } else {
         schedule();
      }
   });
   const onVisibility = () => {
      lens.tick();
      schedule();
   };
   const onPageHide = () => { hidden = true; visibility(); };
   const onPageShow = () => { hidden = false; visibility(); };
   phone.addEventListener('visibilitychange', onVisibility);
   page.addEventListener('pagehide', onPageHide);
   page.addEventListener('pageshow', onPageShow);
   visibility();
   return () => {
      stopped = true;
      cancelTimer();
      lens.onPollIntervalChange(null);
      offEvent?.();
      offStatus?.();
      phone.removeEventListener('visibilitychange', onVisibility);
      page.removeEventListener('pagehide', onPageHide);
      page.removeEventListener('pageshow', onPageShow);
   };
}
