import {
   CreateStartUpPageContainer, DeviceConnectType, DeviceModel, EventSourceType, ImageContainerProperty,
   ImageRawDataUpdate, ImageRawDataUpdateResult, ListContainerProperty, ListItemContainerProperty,
   MenuContainerProperty, MenuItemProperty, OsEventTypeList as Event, RebuildPageContainer,
   StartUpPageCreateResult, TextContainerProperty, TextContainerUpgrade,
   type DeviceStatus, type EvenAppBridge, type EvenHubEvent,
} from '@evenrealities/even_hub_sdk';
import {
   encodeGrayscalePng, HUD_HEIGHT, HUD_WIDTH, packGray4, TILE_GRID,
} from './canvas_hud';
import {
   layout, resolveScreen, type Device, type DeviceKind, type Lens, type LensAction,
   type Page, type PageLayout, type Topology,
} from './lens';
import type { Frame, InputSource, Wear } from './protocol';
import { buildTerminalIconGray4, buildTerminalIconPng } from './terminal_icon';
import type { TraceRingBuffer } from './trace';

export function wear(status: DeviceStatus): Wear {
   if (status.connectType === DeviceConnectType.Disconnected || status.connectType === DeviceConnectType.ConnectionFailed) {
      return 'disconnected';
   }
   if (status.connectType !== DeviceConnectType.Connected) return 'unknown';
   if (status.isInCase === true) return 'case';
   if (status.isCharging === true) return 'charging';
   // Protocol 1: "off" is a connected device without positive wear telemetry.
   // Even controls display sleep; "unknown" is reserved for an unverified link.
   return status.isWearing === true ? 'worn' : 'off';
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
   const textObject = spec.containers.map(c => new TextContainerProperty({
      containerID: c.id,
      containerName: c.name,
      xPosition: c.x,
      yPosition: c.y,
      width: c.w,
      height: c.h,
      textColor: c.textColor,
      isEventCapture: c.capture ? 1 : 0,
      borderWidth: c.borderWidth,
      borderColor: c.borderColor,
      borderRadius: c.borderRadius,
      paddingLength: c.paddingLength,
      content: c.content,
   }));

   const listObject = spec.lists.map(l => {
      const names = l.items.map(i => i.label);
      return new ListContainerProperty({
         containerID: l.id,
         containerName: l.name,
         xPosition: l.x,
         yPosition: l.y,
         width: l.w,
         height: l.h,
         isEventCapture: l.capture ? 1 : 0,
         itemContainer: new ListItemContainerProperty({
            itemCount: names.length,
            itemWidth: l.itemWidth,
            isItemSelectBorderEn: l.selectBorder ? 1 : 0,
            itemName: names,
         }),
      });
   });

   const imageObject = spec.images.map(img => new ImageContainerProperty({
      containerID: img.id,
      containerName: img.name,
      xPosition: img.x,
      yPosition: img.y,
      width: img.w,
      height: img.h,
   }));

   const menuObject = new MenuContainerProperty({
      menuItems: spec.menuItems.map(m => new MenuItemProperty({
         itemID: m.id,
         itemName: m.name,
      })),
   });

   return {
      containerTotalNum: textObject.length + listObject.length + imageObject.length,
      textObject,
      ...(listObject.length > 0 ? { listObject } : {}),
      ...(imageObject.length > 0 ? { imageObject } : {}),
      menuObject,
   };
}

export const IMAGE_CAPTURE_ID = 5;

// Kept for reference/tests verifying legacy tile-grid SDK compliance; never used as primary lens path.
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

function isImageFormatError(result: ImageRawDataUpdateResult): boolean {
   return ImageRawDataUpdateResult.isImageToGray4Failed(result) ||
      ImageRawDataUpdateResult.isImageSizeInvalid(result) ||
      ImageRawDataUpdateResult.isImageException(result);
}

function listSignature(spec: PageLayout): string {
   if (spec.lists.length === 0) return '';
   return spec.lists
      .map(l => `${l.id}:${l.items.map(i => `${i.id}:${i.targetId ?? ''}=${i.label}`).join('|')}`)
      .join(';');
}

function menuSignature(spec: PageLayout): string {
   return spec.menuItems.map(m => `${m.id}:${m.name}`).join('|');
}

function imageSignature(spec: PageLayout): string {
   return spec.images.map(i => `${i.id}:${i.asset}`).join('|');
}

export type DisplayOptions = {
   trace?: TraceRingBuffer;
};

/**
 * Astra v3 §5 Hybrid Native-First display driver:
 * - Immediate native containers (Text + List + Image placeholder + Menu 1..7)
 * - `textContainerUpgrade` for same-topology text updates (zero flicker)
 * - `rebuildPageContainer` ONLY on topology/list/review/menu change
 * - Non-blocking asynchronous upload of small 24x24 `terminal.png` cancelled on
 *   `pageGeneration` change and preempted by wear-off clear or G2 PTT BLE mutex.
 */
export function display(bridge: EvenAppBridge, _options?: DisplayOptions | null): Page {
   let activeTopology: Topology = 'blank';
   let activeReview = false;
   let activeListSig = '';
   let activeMenuSig = '';
   let activeImageSig = '';
   let rendered = new Map<number, string>();
   let pageGeneration = 0;
   let audioActive = false;
   let iconFormat: 'png' | 'gray4' = 'png';
   let inFlightBle: Promise<void> = Promise.resolve();

   function trackBle<T>(op: () => Promise<T>): Promise<T> {
      const p = op();
      inFlightBle = inFlightBle.then(() => p.then(() => undefined, () => undefined));
      return p;
   }

   async function uploadIcon(id: number, name: string, generation: number): Promise<void> {
      if (generation !== pageGeneration || audioActive || typeof bridge.updateImageRawData !== 'function') {
         return;
      }
      const sendBytes = async (bytes: Uint8Array): Promise<ImageRawDataUpdateResult> => {
         try {
            const raw = await trackBle(() => bridge.updateImageRawData(new ImageRawDataUpdate({
               containerID: id,
               containerName: name,
               imageData: bytes,
            })));
            return ImageRawDataUpdateResult.normalize(raw);
         } catch {
            return ImageRawDataUpdateResult.sendFailed;
         }
      };

      const primaryBytes = iconFormat === 'png'
         ? buildTerminalIconPng(encodeGrayscalePng)
         : buildTerminalIconGray4(packGray4);
      const res = await sendBytes(primaryBytes);
      if (ImageRawDataUpdateResult.isSuccess(res)) return;
      if (generation !== pageGeneration || audioActive) return;

      if (isImageFormatError(res)) {
         const alt = iconFormat === 'png' ? 'gray4' : 'png';
         const altBytes = alt === 'png'
            ? buildTerminalIconPng(encodeGrayscalePng)
            : buildTerminalIconGray4(packGray4);
         const altRes = await sendBytes(altBytes);
         if (ImageRawDataUpdateResult.isSuccess(altRes)) {
            iconFormat = alt;
         }
      }
   }

   function scheduleIconUpload(spec: PageLayout, generation: number) {
      if (spec.images.length === 0 || audioActive || typeof bridge.updateImageRawData !== 'function') {
         return;
      }
      // Schedule asynchronously AFTER native startup/rebuild returns so user input is NEVER blocked.
      queueMicrotask(() => {
         if (generation !== pageGeneration || audioActive) return;
         for (const img of spec.images) {
            void uploadIcon(img.id, img.name, generation);
         }
      });
   }

   function commitState(spec: PageLayout) {
      activeTopology = spec.topology;
      activeReview = spec.review;
      activeListSig = listSignature(spec);
      activeMenuSig = menuSignature(spec);
      activeImageSig = imageSignature(spec);
      rendered = new Map(spec.containers.map(c => [c.id, c.content]));
   }

   return {
      async waitForIdle() {
         await inFlightBle;
      },
      setAudioActive(active: boolean) {
         audioActive = active;
      },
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
      async start(initialFrame: Frame | null = null) {
         const initial = layout(initialFrame);
         const startup = new CreateStartUpPageContainer(toPageContainers(initial));
         const gen = ++pageGeneration;
         const ok = await trackBle(() => bridge.createStartUpPageContainer(startup)) === StartUpPageCreateResult.success;
         if (ok) {
            commitState(initial);
            scheduleIconUpload(initial, gen);
         }
         return ok;
      },
      async show(frame: Frame | null) {
         const next = layout(frame);
         const nextListSig = listSignature(next);
         const nextMenuSig = menuSignature(next);
         const nextImageSig = imageSignature(next);

         // Wear-off / idle blank ALWAYS preempts pending icon uploads and BLE audio suppression.
         if (next.topology === 'blank') {
            pageGeneration++;
            const page = new RebuildPageContainer(toPageContainers(next));
            const ok = await trackBle(() => bridge.rebuildPageContainer(page)).catch(() => false);
            if (!ok) return false;
            commitState(next);
            return true;
         }

         const sameStructure = next.topology === activeTopology &&
            next.review === activeReview &&
            nextListSig === activeListSig &&
            nextMenuSig === activeMenuSig &&
            nextImageSig === activeImageSig;

         if (sameStructure) {
            for (const c of next.containers) {
               if (rendered.get(c.id) === c.content) continue;
               const sendUpgrade = () => trackBle(() => bridge.textContainerUpgrade(new TextContainerUpgrade({
                  containerID: c.id,
                  containerName: c.name,
                  content: c.content,
               }))).catch(() => false);
               const ok = (await sendUpgrade()) || (await sendUpgrade());
               if (!ok) {
                  rendered.delete(c.id);
                  return false;
               }
               rendered.set(c.id, c.content);
            }
            return true;
         }

         // During active G2 PTT mic capture, suppress heavy non-blank page rebuilds to keep BLE clean.
         if (audioActive) {
            return 'deferred' as const;
         }

         const gen = ++pageGeneration;
         const page = new RebuildPageContainer(toPageContainers(next));
         const ok = await trackBle(() => bridge.rebuildPageContainer(page)).catch(() => false);
         if (!ok) return false;
         commitState(next);
         scheduleIconUpload(next, gen);
         return true;
      },
      exit() {
         pageGeneration++;
         void bridge.shutDownPageContainer(1).catch(() => false);
      },
   };
}

export type LifecycleCallbacks = {
   overlay(open: boolean): void;
   background(bg: boolean): void;
};

export type EventDedupState = {
   lastEnvelope: 'list' | 'sys' | 'text' | 'menu' | null;
   lastAction: LensAction | null;
   lastTs: number;
};

export function createEventDedupState(): EventDedupState {
   return { lastEnvelope: null, lastAction: null, lastTs: -Infinity };
}

export type HandleEventOptions = {
   trace?: TraceRingBuffer;
   dedup?: EventDedupState;
   now?: () => number;
};

const CROSS_ENVELOPE_DEDUP_MS = 50;

function hasServiceSysPayload(event: EvenHubEvent): string | null {
   const sys = event.sysEvent;
   if (!sys) return null;
   const raw = event.jsonData ?? {};
   if (sys.imuData !== undefined && sys.imuData !== null) return 'imu_payload';
   if (raw.imuData !== undefined && raw.imuData !== null) return 'imu_payload';
   if (raw.IMU_Data !== undefined && raw.IMU_Data !== null) return 'imu_payload';
   if (sys.eventType === Event.IMU_DATA_REPORT) return 'imu_report';
   // Only filter systemExitReasonCode / service keys when eventType is omitted so
   // explicit SYSTEM_EXIT_EVENT / ABNORMAL_EXIT_EVENT still trigger teardown!
   if (sys.eventType === undefined) {
      if (sys.systemExitReasonCode !== undefined ||
         raw.systemExitReasonCode !== undefined ||
         raw.SystemExitReasonCode !== undefined) {
         return 'system_exit_reason_payload';
      }
      if (raw.heartbeat !== undefined || raw.servicePayload !== undefined || raw.batteryLevel !== undefined) {
         return 'service_payload';
      }
   }
   return null;
}

function isValidMenuId(id: unknown): id is number {
   return typeof id === 'number' && Number.isSafeInteger(id) && id >= 1 && id <= 7;
}

export function handleEvent(
   event: EvenHubEvent,
   lens: Lens,
   lifecycle: LifecycleCallbacks | ((active: boolean) => void),
   options: HandleEventOptions = {},
) {
   const cb: LifecycleCallbacks = typeof lifecycle === 'function'
      ? {
         overlay: open => lens.overlay(open),
         background: bg => lifecycle(!bg),
      }
      : lifecycle;
   const trace = options.trace;
   const dedup = options.dedup;
   const now = options.now ?? (() =>
      typeof performance !== 'undefined' && typeof performance.now === 'function'
         ? performance.now()
         : Date.now());

   const recordRaw = (
      rawEnvelope: 'sys' | 'text' | 'list' | 'menu' | 'audio',
      eventType: string | number | null,
      source: InputSource | 'system',
      cid: number | null,
      dropReason: string | null,
   ) => {
      trace?.record({
         rawEnvelope,
         eventType,
         source,
         cid,
         stateFlags: lens.stateFlags(),
         screen: lens.activeScreen(),
         dropReason,
         resultStatus: dropReason ? 'dropped' : 'routed',
      });
   };

   // 0. Audio PCM stream (M3.1 G2 PTT)
   if (event.audioEvent) {
      lens.handleAudioEvent(event.audioEvent);
      return;
   }

   // 1. Contextual OS menu selection (IDs 1..7; 0 is reserved/invalid)
   if (event.menuItemClickEvent) {
      const id = event.menuItemClickEvent.itemID;
      if (!isValidMenuId(id)) {
         recordRaw('menu', typeof id === 'number' ? id : null, 'unknown', null, 'invalid_menu_id');
         return;
      }
      recordRaw('menu', id, 'unknown', null, null);
      if (dedup) {
         dedup.lastEnvelope = 'menu';
         dedup.lastAction = 'menu';
         dedup.lastTs = now();
      }
      void lens.input('menu', 'unknown', id);
      return;
   }

   // 2. Native ListContainer event (highest interaction priority; recovers omitted 0 for both eventType and currentSelectItemIndex)
   if (event.listEvent) {
      const list = event.listEvent;
      // Step 2 & 3: prefer explicit eventType, else recover protobuf omitted 0 (CLICK_EVENT),
      // and recover protobuf omitted 0 on currentSelectItemIndex!
      const eventType = list.eventType ?? Event.CLICK_EVENT;
      const index = typeof list.currentSelectItemIndex === 'number' && Number.isSafeInteger(list.currentSelectItemIndex)
         ? Math.max(0, list.currentSelectItemIndex)
         : 0;
      const cid = list.containerID ?? null;
      let action: LensAction | null = null;
      switch (eventType) {
         case Event.CLICK_EVENT: action = 'select'; break;
         case Event.DOUBLE_CLICK_EVENT: action = 'double'; break;
         case Event.SCROLL_TOP_EVENT: action = 'up'; break;
         case Event.SCROLL_BOTTOM_EVENT: action = 'down'; break;
      }
      if (!action) {
         recordRaw('list', eventType, 'unknown', cid, 'unsupported_list_event');
         return;
      }
      recordRaw('list', eventType, 'unknown', cid, null);
      if (dedup) {
         dedup.lastEnvelope = 'list';
         dedup.lastAction = action;
         dedup.lastTs = now();
      }
      void lens.input(action, 'unknown', index);
      return;
   }

   // 3. System event — strict 3-step protobuf default-zero guard
   if (event.sysEvent) {
      const sys = event.sysEvent;
      const source = mapSource(sys.eventSource);
      if (source === 'ring') lens.noteRing();

      // Step 1: Filter IMU, systemExitReasonCode (without explicit exit type), and service payloads FIRST!
      const serviceDrop = hasServiceSysPayload(event);
      if (serviceDrop !== null) {
         recordRaw('sys', sys.eventType ?? null, source, null, serviceDrop);
         return;
      }

      // Step 2 & 3: Prefer explicit eventType; only then recover omitted protobuf 0 as CLICK_EVENT.
      const eventType = sys.eventType ?? Event.CLICK_EVENT;
      switch (eventType) {
         // Official Even Contextual Menu polarity:
         // FOREGROUND_ENTER_EVENT => OS overlay opened (DO NOT clear page or stop poll)
         // FOREGROUND_EXIT_EVENT  => OS overlay closed (refresh active frame immediately)
         case Event.FOREGROUND_ENTER_EVENT:
            recordRaw('sys', eventType, source, null, null);
            cb.overlay(true);
            return;
         case Event.FOREGROUND_EXIT_EVENT:
            recordRaw('sys', eventType, source, null, null);
            cb.overlay(false);
            return;
         // Only SYSTEM_EXIT_EVENT / ABNORMAL_EXIT_EVENT set appBackground = true & tear down!
         case Event.SYSTEM_EXIT_EVENT:
         case Event.ABNORMAL_EXIT_EVENT:
            recordRaw('sys', eventType, source, null, null);
            cb.background(true);
            return;
         case Event.IMU_DATA_REPORT:
            recordRaw('sys', eventType, source, null, 'imu_report');
            return;
      }

      let action: LensAction | null = null;
      switch (eventType) {
         case Event.CLICK_EVENT: action = 'select'; break;
         case Event.DOUBLE_CLICK_EVENT: action = 'double'; break;
         case Event.LONG_PRESS_EVENT: action = 'hold_start'; break;
         case Event.LONG_PRESS_RELEASE_EVENT: action = 'hold_end'; break;
         case Event.SCROLL_TOP_EVENT: action = 'up'; break;
         case Event.SCROLL_BOTTOM_EVENT: action = 'down'; break;
      }
      if (!action) {
         recordRaw('sys', eventType, source, null, 'unsupported_sys_event');
         return;
      }

      // Deduplicate firmware echo where ListContainer tap emits both listEvent and a generic sysEvent.
      const ts = now();
      if (dedup && dedup.lastEnvelope === 'list' && dedup.lastAction === action &&
         source === 'unknown' && ts - dedup.lastTs >= 0 && ts - dedup.lastTs < CROSS_ENVELOPE_DEDUP_MS) {
         recordRaw('sys', eventType, source, null, 'dedup_list_sys');
         return;
      }
      if (dedup) {
         dedup.lastEnvelope = 'sys';
         dedup.lastAction = action;
         dedup.lastTs = ts;
      }
      recordRaw('sys', eventType, source, null, null);
      void lens.input(action, source, null);
      return;
   }

   // 4. Text container event (capture allowlist dynamically includes blank id=1 name='tern')
   const text = event.textEvent;
   if (!text) return;
   const cid = text.containerID ?? null;
   const cname = text.containerName ?? null;
   const allowBlank = cid === 1 && cname === 'tern';
   const allowImageCap = cid === IMAGE_CAPTURE_ID && (!cname || cname === 'capture');
   if (!allowBlank && !allowImageCap && !lens.isCaptureContainer(cid, cname)) {
      recordRaw('text', text.eventType ?? null, 'unknown', cid, 'non_capture_container');
      return;
   }
   if (text.eventType === Event.SCROLL_TOP_EVENT) {
      recordRaw('text', text.eventType, 'unknown', cid, null);
      void lens.input('up', 'unknown', null);
   } else if (text.eventType === Event.SCROLL_BOTTOM_EVENT) {
      recordRaw('text', text.eventType, 'unknown', cid, null);
      void lens.input('down', 'unknown', null);
   } else {
      // Per official Even Device APIs, text taps arrive via sysEvent; ignore text CLICK_EVENT to prevent double-fire.
      recordRaw('text', text.eventType ?? null, 'unknown', cid, 'text_non_scroll_ignored');
   }
}

export type PollTimers = {
   setTimeout(fn: () => void, ms: number): ReturnType<typeof setTimeout>;
   clearTimeout(id: ReturnType<typeof setTimeout>): void;
};

export type ObserveBridge = Pick<EvenAppBridge, 'onEvenHubEvent' | 'onDeviceStatusChanged'> &
   Partial<Pick<EvenAppBridge, 'onLaunchSource'>>;

export function observe(
   bridge: ObserveBridge,
   lens: Lens,
   phone: EventTarget = document,
   page: EventTarget = window,
   timers: PollTimers = {
      setTimeout: (fn, ms) => globalThis.setTimeout(fn, ms),
      clearTimeout: id => globalThis.clearTimeout(id),
   },
   trace?: TraceRingBuffer,
) {
   let appBackground = false;
   let hidden = false;
   let stopped = false;
   let timer: ReturnType<typeof setTimeout> | null = null;
   let scheduledMs = 0;
   const dedup = createEventDedupState();

   const cancelTimer = () => {
      if (timer !== null) {
         timers.clearTimeout(timer);
         timer = null;
         scheduledMs = 0;
      }
   };

   const schedule = (force = false) => {
      if (stopped) return;
      // Only appBackground or pagehide stops polling — osOverlayOpen NEVER stops polling!
      if (appBackground || hidden) {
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

   const visibility = () => {
      lens.visible(!appBackground && !hidden);
      schedule();
   };

   lens.onPollIntervalChange(() => schedule());

   const offLaunch = bridge.onLaunchSource?.(source => {
      lens.setLaunchSource(source);
   });

   const offEvent = bridge.onEvenHubEvent(event => handleEvent(
      event,
      lens,
      {
         overlay: open => {
            lens.overlay(open);
            schedule(!open);
         },
         background: bg => {
            appBackground = bg;
            visibility();
         },
      },
      { ...(trace ? { trace } : {}), dedup },
   ));

   const offStatus = bridge.onDeviceStatusChanged(status => {
      // A callback is already a new sample. Re-reading getDeviceInfo here
      // could replace it with the cached pre-wake status before BLE startup.
      lens.changed(device(status));
      schedule();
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
      offLaunch?.();
      offEvent?.();
      offStatus?.();
      phone.removeEventListener('visibilitychange', onVisibility);
      page.removeEventListener('pagehide', onPageHide);
      page.removeEventListener('pageshow', onPageShow);
   };
}

export { resolveScreen };
