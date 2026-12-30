import {
   CreateStartUpPageContainer, DeviceConnectType, DeviceModel, OsEventTypeList as Event,
   RebuildPageContainer, StartUpPageCreateResult, TextContainerProperty, TextContainerUpgrade,
   type DeviceStatus, type EvenAppBridge, type EvenHubEvent,
} from '@evenrealities/even_hub_sdk';
import { layout, WIDTH, type Device, type Lens, type Page } from './lens';
import type { Wear } from './protocol';

function wear(status: DeviceStatus): Wear {
   if (status.connectType === DeviceConnectType.Disconnected || status.connectType === DeviceConnectType.ConnectionFailed) return 'disconnected';
   if (status.connectType !== DeviceConnectType.Connected) return 'unknown';
   if (status.isInCase) return 'case';
   if (status.isCharging) return 'charging';
   if (status.isWearing === false) return 'off';
   return status.isWearing && status.isInCase === false && status.isCharging === false ? 'worn' : 'unknown';
}

function device(status: DeviceStatus): Device {
   return { sn: status.sn, wear: wear(status) };
}

const target = { containerID: 1, containerName: 'tern' };
function containers(full: boolean, content: string) {
   return {
      containerTotalNum: 1,
      textObject: [new TextContainerProperty({
         ...target, xPosition: 8, width: WIDTH, yPosition: full ? 12 : 140, height: full ? 264 : 140,
         paddingLength: 0, borderWidth: 0, isEventCapture: 1, content,
      })],
   };
}

// One text target keeps title + body atomic, including a swipe that changes both.
export function display(bridge: EvenAppBridge): Page {
   let full = false;
   return {
      async snapshot() {
         const info = await bridge.getDeviceInfo();
         return info?.model === DeviceModel.G2 && info.sn && info.status?.sn === info.sn ? device(info.status) : null;
      },
      async start() {
         const blank = new CreateStartUpPageContainer(containers(false, ''));
         return await bridge.createStartUpPageContainer(blank) === StartUpPageCreateResult.success;
      },
      async show(frame) {
         const next = layout(frame);
         if (frame && next.content && full === next.full) {
            return bridge.textContainerUpgrade(new TextContainerUpgrade({ ...target, content: next.content }));
         }
         const page = new RebuildPageContainer(containers(next.full, next.content));
         if (!(await bridge.rebuildPageContainer(page))) return false;
         full = next.full;
         return true;
      },
      exit() {
         void bridge.shutDownPageContainer(1).catch(() => false);
      },
   };
}

export function handleEvent(event: EvenHubEvent, lens: Lens, foreground: (active: boolean) => void) {
   if (event.sysEvent) {
      // Protobuf may omit zero only inside an existing tap envelope.
      switch (event.sysEvent.eventType ?? Event.CLICK_EVENT) {
         case Event.FOREGROUND_EXIT_EVENT:
         case Event.SYSTEM_EXIT_EVENT:
         case Event.ABNORMAL_EXIT_EVENT: return foreground(false);
         case Event.FOREGROUND_ENTER_EVENT: return foreground(true);
         case Event.CLICK_EVENT: return void lens.input('select');
         case Event.DOUBLE_CLICK_EVENT: return void lens.input('double');
      }
   }
   const text = event.textEvent;
   if (!text || (text.containerID != null && text.containerID !== target.containerID) ||
      (text.containerName && text.containerName !== target.containerName)) return;
   if (text.eventType === Event.SCROLL_TOP_EVENT) void lens.input('up');
   if (text.eventType === Event.SCROLL_BOTTOM_EVENT) void lens.input('down');
}

export function observe(
   bridge: Pick<EvenAppBridge, 'onEvenHubEvent' | 'onDeviceStatusChanged'>, lens: Lens,
   phone: EventTarget = document, page: EventTarget = window,
) {
   let foreground = true;
   let hidden = false;
   // A hidden phone screen is not an exit from the glasses. Continue
   // validating fresh wear/frame data for as long as Android runs us.
   // Only the SDK lifecycle or an actual page departure ends projection.
   const visibility = () => lens.visible(foreground && !hidden);
   bridge.onEvenHubEvent(event => handleEvent(event, lens, active => {
      foreground = active;
      visibility();
   }));
   bridge.onDeviceStatusChanged(status => lens.changed(device(status)));
   phone.addEventListener('visibilitychange', () => lens.tick());
   page.addEventListener('pagehide', () => { hidden = true; visibility(); });
   page.addEventListener('pageshow', () => { hidden = false; visibility(); });
   visibility();
   return setInterval(() => lens.tick(), 1000);
}
